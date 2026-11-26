//! A throwaway SMTP sink for tests: `mailpit` bound to loopback with an in-memory database. It accepts every message and
//! **delivers nothing** to the outside (relaying is not configured), which is what makes it safe to test against.
//!
//! The binary is found through `STEELWAKE_MAILPIT`, then `PATH`. Tests that need it **fail** (they do not skip) when it is missing.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// TLS material for the sink's `STARTTLS`.
#[derive(Debug, Clone)]
pub struct SinkTls {
    /// PEM certificate chain.
    pub cert: PathBuf,
    /// PEM private key.
    pub key: PathBuf,
}

/// Options for [`MailSink::start_with`].
#[derive(Debug, Clone, Default)]
pub struct SinkOptions {
    /// Offer `STARTTLS` with this certificate.
    pub tls: Option<SinkTls>,
    /// Refuse clients that do not use `STARTTLS`.
    pub require_starttls: bool,
    /// Serve implicit TLS (SMTPS) on the SMTP port (`--smtp-require-tls`); needs [`SinkOptions::tls`].
    pub implicit_tls: bool,
    /// Accept `PLAIN`/`LOGIN` only with this `user:password` pair; absent: accept any (or no) credentials.
    pub credentials: Option<(String, String)>,
    /// Allow `PLAIN`/`LOGIN` authentication without TLS (the sink listens on loopback only).
    pub allow_insecure_auth: bool,
    /// Reject recipients that do not match this regular expression with a permanent error.
    pub allowed_recipients: Option<String>,
}

/// A running throwaway SMTP sink with an HTTP API for inspecting what it received.
#[derive(Debug)]
pub struct MailSink {
    dir: tempfile::TempDir,
    child: Option<Child>,
    smtp_port: u16,
    api_port: u16,
}

fn binary() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("STEELWAKE_MAILPIT") {
        return Ok(PathBuf::from(path));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join("mailpit");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err("mailpit was not found: put it on PATH or set STEELWAKE_MAILPIT".to_owned())
}

/// A free loopback port that this process has not handed out before. Binding port 0 and dropping the listener lets the
/// operating system give the same port to the next caller, so two servers started by parallel tests could race for one port
/// (seen as a rare "connection refused" once in about 16 runs); remembering what was handed out removes that race inside the
/// process.
fn free_port() -> Result<u16, String> {
    use std::sync::{Mutex, OnceLock};
    static HANDED_OUT: OnceLock<Mutex<Vec<u16>>> = OnceLock::new();
    let handed_out = HANDED_OUT.get_or_init(|| Mutex::new(Vec::new()));
    for _ in 0..64 {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let mut list = handed_out.lock().map_err(|_| "poisoned".to_owned())?;
        if !list.contains(&port) {
            list.push(port);
            return Ok(port);
        }
    }
    Err("no unused loopback port available".to_owned())
}

fn smtp_is_mailpit(port: u16) -> bool {
    use std::io::Read;
    let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buffer = [0u8; 256];
    let read = stream.read(&mut buffer).unwrap_or(0);
    String::from_utf8_lossy(&buffer[..read]).contains("Mailpit")
}

fn api_is_mailpit(port: u16) -> bool {
    use std::io::{Read, Write};
    let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let request = "GET /api/v1/info HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n";
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut text = String::new();
    let _ = stream.read_to_string(&mut text);
    text.contains("\"Version\"") && text.contains("\"Database\"")
}

impl MailSink {
    /// Starts a sink that accepts anything over plain SMTP.
    ///
    /// # Errors
    /// If `mailpit` is missing or does not come up.
    pub fn start() -> Result<Self, String> {
        Self::start_with(&SinkOptions {
            allow_insecure_auth: true,
            ..SinkOptions::default()
        })
    }

    /// Starts a sink with options.
    ///
    /// # Errors
    /// As [`MailSink::start`].
    pub fn start_with(options: &SinkOptions) -> Result<Self, String> {
        let binary = binary()?;
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        for attempt in 0..5 {
            let (smtp_port, api_port) = (free_port()?, free_port()?);
            let log_file =
                std::fs::File::create(dir.path().join("mailpit.log")).map_err(|e| e.to_string())?;
            let mut command = Command::new(&binary);
            command
                .args(["--smtp", &format!("127.0.0.1:{smtp_port}")])
                .args(["--listen", &format!("127.0.0.1:{api_port}")])
                .args([
                    "--database",
                    dir.path()
                        .join("mailpit.db")
                        .to_str()
                        .unwrap_or("mailpit.db"),
                ])
                .arg("--disable-version-check")
                .arg("--smtp-disable-rdns")
                .stdin(Stdio::null())
                // mailpit logs to standard output; both streams go to one file so a failed start (or a port that somebody else
                // took between choosing it and starting the server) can be seen and retried.
                .stdout(Stdio::from(
                    log_file.try_clone().map_err(|e| e.to_string())?,
                ))
                .stderr(Stdio::from(log_file));
            if let Some((user, password)) = &options.credentials {
                let file = dir.path().join("auth.txt");
                std::fs::write(&file, format!("{user}:{password}\n")).map_err(|e| e.to_string())?;
                command.arg("--smtp-auth-file").arg(file);
            } else {
                command.arg("--smtp-auth-accept-any");
            }
            if options.allow_insecure_auth {
                command.arg("--smtp-auth-allow-insecure");
            }
            if let Some(tls) = &options.tls {
                command
                    .arg("--smtp-tls-cert")
                    .arg(&tls.cert)
                    .arg("--smtp-tls-key")
                    .arg(&tls.key);
            }
            if options.implicit_tls {
                command.arg("--smtp-require-tls");
            }
            if options.require_starttls {
                command.arg("--smtp-require-starttls");
            }
            if let Some(pattern) = &options.allowed_recipients {
                command.args(["--smtp-allowed-recipients", pattern]);
            }
            let mut child = command
                .spawn()
                .map_err(|e| format!("mailpit: {}", e.kind()))?;
            let started = Instant::now();
            let ready = loop {
                let log =
                    std::fs::read_to_string(dir.path().join("mailpit.log")).unwrap_or_default();
                if log.contains("address already in use") {
                    break false;
                }
                // Ready only when mailpit itself says both listeners are up *and* what answers on the ports is mailpit: the
                // ports were free when they were chosen, but a listener of some other test could have taken one since.
                if log.contains("[smtpd] starting on") && log.contains("[http] starting on") {
                    std::thread::sleep(Duration::from_millis(250));
                    let log =
                        std::fs::read_to_string(dir.path().join("mailpit.log")).unwrap_or_default();
                    if child.try_wait().map_err(|e| e.to_string())?.is_none()
                        && !log.contains("address already in use")
                        && api_is_mailpit(api_port)
                        && (options.implicit_tls || smtp_is_mailpit(smtp_port))
                    {
                        break true;
                    }
                }
                if child.try_wait().map_err(|e| e.to_string())?.is_some()
                    || started.elapsed() > Duration::from_secs(15)
                {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            if ready {
                return Ok(Self {
                    dir,
                    child: Some(child),
                    smtp_port,
                    api_port,
                });
            }
            let _ = child.kill();
            let _ = child.wait();
            let log = std::fs::read_to_string(dir.path().join("mailpit.log")).unwrap_or_default();
            if attempt < 4 && log.to_ascii_lowercase().contains("address already in use") {
                continue;
            }
            let tail: Vec<&str> = log.lines().rev().take(5).collect();
            return Err(format!(
                "mailpit did not start; log (newest first): {}",
                tail.join(" | ")
            ));
        }
        Err("mailpit did not start".to_owned())
    }

    /// The SMTP port on `127.0.0.1`.
    pub fn smtp_port(&self) -> u16 {
        self.smtp_port
    }

    /// Base URL of the inspection API, e.g. `GET {api_url}/api/v1/messages`.
    pub fn api_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.api_port)
    }

    /// The directory holding the sink's files.
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// Kills the sink abruptly.
    pub fn crash(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for MailSink {
    fn drop(&mut self) {
        if std::thread::panicking() {
            // Diagnostic for a failing test: what the sink itself said.
            let log =
                std::fs::read_to_string(self.dir.path().join("mailpit.log")).unwrap_or_default();
            let tail: Vec<&str> = log.lines().rev().take(15).collect();
            let status = self
                .child
                .as_mut()
                .map(|child| child.try_wait().map(|s| s.map(|s| s.to_string())));
            eprintln!(
                "mailpit (smtp {}, api {}) process state {status:?}; log, newest first: {}",
                self.smtp_port,
                self.api_port,
                tail.join(" | ")
            );
        }
        self.crash();
    }
}
