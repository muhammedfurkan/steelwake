//! A disposable PostgreSQL server for tests: `initdb` in a temporary directory, a random localhost
//! TCP port (no Unix socket), trust authentication, `fsync` off. It is deleted when [`TestPostgres`] is dropped. It never
//! reads or writes anything outside its own temporary directory and never uses a configured URL.
//!
//! **Test machines only.** Trust authentication means any local user (or any process in a shared container or CI
//! runner) that finds the port can log in as the superuser; do not run it on a shared host.
//!
//! Needs the PostgreSQL server binaries (`initdb`, `pg_ctl`, `postgres`): on `PATH`, in
//! `STEELWAKE_PG_BIN_DIR`, or in a common install location. If they are missing, [`TestPostgres::start`]
//! returns an error naming what it looked for; tests must fail on it, not skip.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The PEM files a TLS-only throwaway server presents and trusts.
#[derive(Debug, Clone)]
pub struct TestPgTls {
    /// Server certificate chain (PEM).
    pub cert: PathBuf,
    /// Server private key (PEM). It is copied into the server's directory with the owner-only permissions
    /// PostgreSQL insists on.
    pub key: PathBuf,
    /// CA bundle used to verify client certificates (PEM); only read when `require_client_cert` is set.
    pub ca: PathBuf,
    /// Require every client to present a certificate that `ca` signed (mutual TLS).
    pub require_client_cert: bool,
}

/// A running throwaway PostgreSQL.
#[derive(Debug)]
pub struct TestPostgres {
    dir: tempfile::TempDir,
    bin: PathBuf,
    port: u16,
    /// The `-o` options the server was started with, reused by [`TestPostgres::restart`].
    options: String,
}

fn candidates() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::var_os("STEELWAKE_PG_BIN_DIR") {
        dirs.push(PathBuf::from(dir));
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    for base in ["/opt/homebrew/opt", "/usr/local/opt"] {
        if let Ok(entries) = std::fs::read_dir(base) {
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("postgresql")
                {
                    dirs.push(entry.path().join("bin"));
                }
            }
        }
    }
    for base in ["/usr/lib/postgresql", "/usr/pgsql"] {
        if let Ok(entries) = std::fs::read_dir(base) {
            for entry in entries.flatten() {
                dirs.push(entry.path().join("bin"));
            }
        }
    }
    dirs
}

fn find_bin_dir() -> Result<PathBuf, String> {
    let dirs = candidates();
    dirs.iter()
        .find(|d| d.join("initdb").is_file() && d.join("pg_ctl").is_file())
        .cloned()
        .ok_or_else(|| {
            format!(
                "PostgreSQL server binaries (initdb, pg_ctl) not found; set STEELWAKE_PG_BIN_DIR. Looked in {} directories.",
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

fn run(command: &mut Command, what: &str) -> Result<(), String> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{what}: {}", e.kind()))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{what} failed: {}",
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .take(5)
                .collect::<Vec<_>>()
                .join(" | ")
        ))
    }
}

impl TestPostgres {
    /// Initialises and starts a fresh server.
    ///
    /// # Errors
    /// If the binaries are missing or the server does not start.
    pub fn start() -> Result<Self, String> {
        Self::start_with(None)
    }

    /// Initialises and starts a fresh server that accepts **only TLS** connections (`hostssl`); a client that
    /// does not use TLS is refused by `pg_hba.conf`. Trust authentication still applies, so the client
    /// certificate (when required) is the only credential.
    ///
    /// # Errors
    /// As [`TestPostgres::start`], or if the key cannot be copied.
    pub fn start_tls(tls: &TestPgTls) -> Result<Self, String> {
        Self::start_with(Some(tls))
    }

    fn start_with(tls: Option<&TestPgTls>) -> Result<Self, String> {
        let bin = find_bin_dir()?;
        let dir = tempfile::Builder::new()
            .prefix("steelwake-pg-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let data = dir.path().join("data");
        run(
            Command::new(bin.join("initdb"))
                .args(["-D"])
                .arg(&data)
                .args([
                    "-U",
                    "steelwake_test",
                    "-A",
                    "trust",
                    "--no-sync",
                    "-E",
                    "UTF8",
                    "--locale=C",
                ]),
            "initdb",
        )?;
        let mut tls_options = String::new();
        if let Some(tls) = tls {
            // PostgreSQL refuses a private key that is readable by anyone but its owner, so the key is copied.
            let certs = dir.path().join("certs");
            std::fs::create_dir(&certs).map_err(|e| e.to_string())?;
            let copy = |from: &Path, name: &str| -> Result<PathBuf, String> {
                let to = certs.join(name);
                std::fs::copy(from, &to).map_err(|e| format!("copying {name}: {e}"))?;
                Ok(to)
            };
            let cert = copy(&tls.cert, "server.pem")?;
            let key = copy(&tls.key, "server.key")?;
            let ca = copy(&tls.ca, "ca.pem")?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))
                    .map_err(|e| e.to_string())?;
            }
            let rule = if tls.require_client_cert {
                "hostssl all all 127.0.0.1/32 trust clientcert=verify-ca\n"
            } else {
                "hostssl all all 127.0.0.1/32 trust\n"
            };
            // Only `hostssl` lines: a connection without TLS matches nothing and is rejected.
            std::fs::write(data.join("pg_hba.conf"), rule).map_err(|e| e.to_string())?;
            tls_options = format!(
                " -c ssl=on -c ssl_cert_file={} -c ssl_key_file={}",
                cert.display(),
                key.display()
            );
            if tls.require_client_cert {
                tls_options.push_str(&format!(" -c ssl_ca_file={}", ca.display()));
            }
        }
        let log = dir.path().join("server.log");
        // Another test may take the port between choosing it and binding it: retry with a new one.
        let mut port = free_port()?;
        let mut attempt = 0;
        let mut started_with;
        loop {
            // TCP on localhost only: a Unix socket path inside a long temporary directory can exceed the
            // operating system's limit (104 bytes on macOS), so the socket is disabled.
            let options = format!(
                "-p {port} -c listen_addresses=127.0.0.1 -c unix_socket_directories= -c fsync=off -c synchronous_commit=off -c full_page_writes=off -c max_connections=200{tls_options}"
            );
            started_with = options.clone();
            let started = run(
                Command::new(bin.join("pg_ctl"))
                    .arg("-D")
                    .arg(&data)
                    .arg("-l")
                    .arg(&log)
                    .args(["-w", "-t", "60", "-o", &options, "start"])
                    .env("LC_ALL", "C")
                    .env("LANG", "C"),
                "pg_ctl start",
            );
            let Err(error) = started else { break };
            let log_text = std::fs::read_to_string(&log).unwrap_or_default();
            attempt += 1;
            if attempt < 5 && log_text.contains("Address already in use") {
                port = free_port()?;
                continue;
            }
            let tail: Vec<&str> = log_text.lines().rev().take(6).collect();
            return Err(format!(
                "{error}; server log (newest first): {}",
                tail.join(" | ")
            ));
        }
        let server = Self {
            dir,
            bin,
            port,
            options: started_with,
        };
        server.wait_ready()?;
        Ok(server)
    }

    fn wait_ready(&self) -> Result<(), String> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(30) {
            if std::net::TcpStream::connect(("127.0.0.1", self.port)).is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err("the test PostgreSQL did not accept connections".to_owned())
    }

    /// The port on 127.0.0.1.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// A connection URL for `database` (the `postgres` maintenance database always exists).
    pub fn url(&self, database: &str) -> String {
        format!(
            "postgres://steelwake_test@127.0.0.1:{}/{database}",
            self.port
        )
    }

    /// Creates an empty database and returns its URL.
    ///
    /// # Errors
    /// If `psql` fails or the name is not a plain identifier.
    pub fn create_database(&self, name: &str) -> Result<String, String> {
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            return Err("database names are lowercase letters, digits and _".to_owned());
        }
        run(
            Command::new(self.bin.join("createdb")).args([
                "-h",
                "127.0.0.1",
                "-p",
                &self.port.to_string(),
                "-U",
                "steelwake_test",
                name,
            ]),
            "createdb",
        )?;
        Ok(self.url(name))
    }

    /// Stops the server **like a crash**: `pg_ctl stop -m immediate` aborts every backend without a shutdown checkpoint, so the
    /// next start performs crash recovery. Connections held by clients break.
    ///
    /// # Errors
    /// If `pg_ctl` fails.
    pub fn crash(&self) -> Result<(), String> {
        run(
            Command::new(self.bin.join("pg_ctl"))
                .arg("-D")
                .arg(self.dir.path().join("data"))
                .args(["-m", "immediate", "-w", "stop"])
                .env("LC_ALL", "C")
                .env("LANG", "C"),
            "pg_ctl stop -m immediate",
        )
    }

    /// Starts the server again on the same port and data directory (after [`TestPostgres::crash`]).
    ///
    /// # Errors
    /// If it does not come back.
    pub fn restart(&self) -> Result<(), String> {
        run(
            Command::new(self.bin.join("pg_ctl"))
                .arg("-D")
                .arg(self.dir.path().join("data"))
                .arg("-l")
                .arg(self.dir.path().join("server.log"))
                .args(["-w", "-t", "60", "-o", &self.options, "start"])
                .env("LC_ALL", "C")
                .env("LANG", "C"),
            "pg_ctl start",
        )?;
        self.wait_ready()
    }

    /// The temporary directory holding the server's data (deleted on drop).
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for TestPostgres {
    fn drop(&mut self) {
        let _ = Command::new(self.bin.join("pg_ctl"))
            .arg("-D")
            .arg(self.dir.path().join("data"))
            .args(["-m", "immediate", "-w", "stop"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}
