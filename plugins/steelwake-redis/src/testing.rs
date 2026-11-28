//! A disposable Redis server for tests: `redis-server` on a random `127.0.0.1` port, no persistence,
//! its own temporary directory, killed when [`TestRedis`] is dropped. It never reads or writes anything
//! outside that directory and never uses a configured URL.
//!
//! **Test machines only.** It has no password: any local user (or any process in a shared container or CI runner)
//! that finds the port can read and write everything in it. Do not run it on a shared host.
//!
//! Needs the `redis-server` binary: in `STEELWAKE_REDIS_BIN`, on `PATH`, or in a common install location.
//! If it is missing, [`TestRedis::start`] returns an error naming what it looked for; tests must fail on it, not skip.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How a throwaway Redis serves TLS: the PEM files it presents and trusts. The plain port is then switched off.
#[derive(Debug, Clone)]
pub struct TestTls {
    /// Server certificate chain (PEM).
    pub cert: PathBuf,
    /// Server private key (PEM).
    pub key: PathBuf,
    /// CA bundle used to verify client certificates (PEM).
    pub ca: PathBuf,
    /// Require clients to present a certificate that `ca` signed (mutual TLS).
    pub require_client_cert: bool,
}

/// A running throwaway Redis that can be stopped and restarted on the same port (outage tests).
#[derive(Debug)]
pub struct TestRedis {
    dir: tempfile::TempDir,
    bin: PathBuf,
    port: u16,
    child: Option<Child>,
    tls: Option<TestTls>,
}

fn find_bin() -> Result<PathBuf, String> {
    if let Some(explicit) = std::env::var_os("STEELWAKE_REDIS_BIN") {
        let path = PathBuf::from(explicit);
        return if path.is_file() {
            Ok(path)
        } else {
            Err("STEELWAKE_REDIS_BIN does not point to a file".to_owned())
        };
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for fixed in [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/usr/local/opt/redis/bin",
        "/opt/homebrew/opt/redis/bin",
    ] {
        dirs.push(PathBuf::from(fixed));
    }
    dirs.iter()
        .map(|d| d.join("redis-server"))
        .find(|p| p.is_file())
        .ok_or_else(|| {
            format!(
                "redis-server not found; set STEELWAKE_REDIS_BIN. Looked in {} directories.",
                dirs.len()
            )
        })
}

fn free_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("no free port: {e}"))?;
    listener
        .local_addr()
        .map(|a| a.port())
        .map_err(|e| e.to_string())
}

/// `true` once the server answers `PING` with `+PONG`.
fn answers_ping(port: u16) -> bool {
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    if stream.write_all(b"PING\r\n").is_err() {
        return false;
    }
    let mut buf = [0u8; 16];
    matches!(stream.read(&mut buf), Ok(n) if buf[..n].starts_with(b"+PONG"))
}

impl TestRedis {
    /// Starts a fresh server.
    ///
    /// # Errors
    /// If the binary is missing or the server does not answer within 15 seconds.
    pub fn start() -> Result<Self, String> {
        Self::start_with(None)
    }

    /// Starts a fresh server that speaks **only** TLS (`rediss://`); there is no plain port.
    ///
    /// # Errors
    /// As [`TestRedis::start`], or if the binary was built without TLS support.
    pub fn start_tls(tls: TestTls) -> Result<Self, String> {
        Self::start_with(Some(tls))
    }

    fn start_with(tls: Option<TestTls>) -> Result<Self, String> {
        let bin = find_bin()?;
        let dir = tempfile::Builder::new()
            .prefix("steelwake-redis-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let mut server = Self {
            dir,
            bin,
            port: free_port()?,
            child: None,
            tls,
        };
        // Another test may take the port between choosing it and binding it: retry with a new one.
        let mut last = String::new();
        for _ in 0..5 {
            match server.spawn() {
                Ok(()) => return Ok(server),
                Err(error) => {
                    last = error;
                    server.port = free_port()?;
                }
            }
        }
        Err(last)
    }

    fn spawn(&mut self) -> Result<(), String> {
        let log =
            std::fs::File::create(self.dir.path().join("redis.log")).map_err(|e| e.to_string())?;
        let mut command = Command::new(&self.bin);
        match &self.tls {
            None => {
                command.args(["--port", &self.port.to_string()]);
            }
            Some(tls) => {
                command
                    .args(["--port", "0", "--tls-port", &self.port.to_string()])
                    .arg("--tls-cert-file")
                    .arg(&tls.cert)
                    .arg("--tls-key-file")
                    .arg(&tls.key)
                    .arg("--tls-ca-cert-file")
                    .arg(&tls.ca)
                    .args([
                        "--tls-auth-clients",
                        if tls.require_client_cert { "yes" } else { "no" },
                    ]);
            }
        }
        let child = command
            .args(["--bind", "127.0.0.1", "--protected-mode", "yes"])
            .args(["--save", "", "--appendonly", "no", "--daemonize", "no"])
            .arg("--dir")
            .arg(self.dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone().map_err(|e| e.to_string())?))
            .stderr(Stdio::from(log))
            .spawn()
            .map_err(|e| format!("could not start redis-server: {}", e.kind()))?;
        self.child = Some(child);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(15) {
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    self.child = None;
                    let log = std::fs::read_to_string(self.dir.path().join("redis.log"))
                        .unwrap_or_default();
                    let tail: Vec<&str> = log.lines().rev().take(4).collect();
                    return Err(format!(
                        "redis-server exited with {status}: {}",
                        tail.join(" | ")
                    ));
                }
            }
            // A TLS-only server cannot be pinged in plain text: it announces readiness in its log instead.
            let ready = if self.tls.is_some() {
                std::fs::read_to_string(self.dir.path().join("redis.log"))
                    .is_ok_and(|log| log.contains("Ready to accept connections tls"))
            } else {
                answers_ping(self.port)
            };
            if ready {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        self.stop();
        Err("the test Redis did not answer PING in time".to_owned())
    }

    /// The port on 127.0.0.1.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The server's own log (what it printed to stdout and stderr), for diagnosing a failed test.
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("redis.log")).unwrap_or_default()
    }

    /// `redis://127.0.0.1:<port>`, or `rediss://…` for a TLS server.
    pub fn url(&self) -> String {
        let scheme = if self.tls.is_some() {
            "rediss"
        } else {
            "redis"
        };
        format!("{scheme}://127.0.0.1:{}", self.port)
    }

    /// Whether the server process is currently running.
    pub fn is_running(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    /// Kills the server (an outage). Its data is lost. Safe to call when already stopped.
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Starts the server again on the same port with an empty dataset (the end of an outage).
    ///
    /// # Errors
    /// If it does not come back.
    pub fn restart(&mut self) -> Result<(), String> {
        self.stop();
        self.spawn()
    }
}

impl Drop for TestRedis {
    fn drop(&mut self) {
        self.stop();
    }
}
