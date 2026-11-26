//! A throwaway S3-compatible server for tests: `rclone serve s3` over a temporary directory (a real service that verifies
//! `SigV4` signatures, including signed headers and presigned URLs). Not part of the public API surface for production.
//!
//! The binary is found through `STEELWAKE_RCLONE`, then `PATH`. Tests that need it **fail** (they do not skip) when it is missing.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Access key of the throwaway server (it protects nothing).
pub const ACCESS_KEY: &str = "steelwake-test-access";
/// Secret key of the throwaway server (it protects nothing).
pub const SECRET_KEY: &str = "steelwake-test-secret-0123456789abcdef";

/// TLS material for [`TestS3::start_tls`].
#[derive(Debug, Clone)]
pub struct TestS3Tls {
    /// PEM certificate chain.
    pub cert: PathBuf,
    /// PEM private key.
    pub key: PathBuf,
}

/// A running throwaway S3 server.
#[derive(Debug)]
pub struct TestS3 {
    dir: tempfile::TempDir,
    child: Option<Child>,
    port: u16,
    tls: bool,
    bucket: String,
    binary: PathBuf,
    tls_files: Option<TestS3Tls>,
}

fn binary() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("STEELWAKE_RCLONE") {
        return Ok(PathBuf::from(path));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join("rclone");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err("rclone was not found: put it on PATH or set STEELWAKE_RCLONE".to_owned())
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

fn answers_as_s3(port: u16) -> bool {
    use std::io::{Read, Write};
    let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    if stream
        .write_all(b"GET / HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut text = String::new();
    let _ = stream.read_to_string(&mut text);
    text.contains("Server: AmazonS3")
}

impl TestS3 {
    /// Starts a plain-HTTP server with an empty bucket named `bucket`.
    ///
    /// # Errors
    /// If `rclone` is missing or does not come up.
    pub fn start(bucket: &str) -> Result<Self, String> {
        Self::spawn(bucket, None)
    }

    /// Starts an HTTPS server.
    ///
    /// # Errors
    /// As [`TestS3::start`].
    pub fn start_tls(bucket: &str, tls: TestS3Tls) -> Result<Self, String> {
        Self::spawn(bucket, Some(tls))
    }

    fn spawn(bucket: &str, tls: Option<TestS3Tls>) -> Result<Self, String> {
        let binary = binary()?;
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        std::fs::create_dir_all(dir.path().join("data").join(bucket)).map_err(|e| e.to_string())?;
        let mut server = Self {
            dir,
            child: None,
            port: free_port()?,
            tls: tls.is_some(),
            bucket: bucket.to_owned(),
            binary,
            tls_files: tls,
        };
        server.launch()?;
        Ok(server)
    }

    fn launch(&mut self) -> Result<(), String> {
        for attempt in 0..5 {
            let mut command = Command::new(&self.binary);
            command
                .args(["serve", "s3"])
                .arg(self.dir.path().join("data"))
                .args(["--addr", &format!("127.0.0.1:{}", self.port)])
                .args(["--auth-key", &format!("{ACCESS_KEY},{SECRET_KEY}")])
                .args(["--vfs-cache-mode", "off"])
                .args(["--dir-cache-time", "1ms"])
                .env("RCLONE_CONFIG", self.dir.path().join("rclone.conf"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(
                    std::fs::File::create(self.dir.path().join("rclone.log"))
                        .map_err(|e| e.to_string())?,
                ));
            if let Some(tls) = &self.tls_files {
                command
                    .arg("--cert")
                    .arg(&tls.cert)
                    .arg("--key")
                    .arg(&tls.key);
            }
            let mut child = command
                .spawn()
                .map_err(|e| format!("rclone: {}", e.kind()))?;
            let started = Instant::now();
            let ready = loop {
                let log =
                    std::fs::read_to_string(self.dir.path().join("rclone.log")).unwrap_or_default();
                if log.contains("address already in use") {
                    break false;
                }
                // Ready only when rclone says it is serving *and* what answers on the port is rclone's S3 server: the port was
                // free when it was chosen, but a listener of some other test could have taken it since.
                if log.contains("Starting s3 server on") {
                    std::thread::sleep(Duration::from_millis(250));
                    let log = std::fs::read_to_string(self.dir.path().join("rclone.log"))
                        .unwrap_or_default();
                    if child.try_wait().map_err(|e| e.to_string())?.is_none()
                        && !log.contains("address already in use")
                        && (self.tls || answers_as_s3(self.port))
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
                self.child = Some(child);
                return Ok(());
            }
            let _ = child.kill();
            let _ = child.wait();
            let log =
                std::fs::read_to_string(self.dir.path().join("rclone.log")).unwrap_or_default();
            if attempt < 4 && log.contains("address already in use") {
                self.port = free_port()?;
                continue;
            }
            let tail: Vec<&str> = log.lines().rev().take(5).collect();
            return Err(format!(
                "rclone serve s3 did not start; log (newest first): {}",
                tail.join(" | ")
            ));
        }
        Err("rclone serve s3 did not start".to_owned())
    }

    /// `http://127.0.0.1:<port>` or `https://127.0.0.1:<port>`.
    pub fn endpoint(&self) -> String {
        format!(
            "{}://127.0.0.1:{}",
            if self.tls { "https" } else { "http" },
            self.port
        )
    }

    /// The port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The bucket created at start.
    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    /// The directory that backs the bucket (objects are plain files here), for tests that look at what was really stored.
    pub fn bucket_dir(&self) -> PathBuf {
        self.dir.path().join("data").join(&self.bucket)
    }

    /// The root of the backing directory (every bucket).
    pub fn data_dir(&self) -> &Path {
        self.dir.path()
    }

    /// Kills the server abruptly (`SIGKILL`), as a crash would.
    pub fn crash(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Starts the server again on the same port over the same data (after [`TestS3::crash`]).
    ///
    /// # Errors
    /// If it does not come back.
    pub fn restart(&mut self) -> Result<(), String> {
        self.crash();
        self.launch()
    }
}

impl Drop for TestS3 {
    fn drop(&mut self) {
        self.crash();
    }
}
