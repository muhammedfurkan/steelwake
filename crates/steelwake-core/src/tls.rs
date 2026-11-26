//! TLS for the network server (feature `tls`): rustls with the `ring` provider, TLS 1.3 and 1.2, ALPN `h2` / `http/1.1`.
//!
//! Certificates are always verified: this module offers no way to switch verification off. A client-certificate
//! requirement (mutual TLS) can be added with [`TlsConfig::require_client_certificates`].

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::RootCertStore;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use tokio_rustls::TlsAcceptor;

use crate::codes;
use crate::error::{AppError, Result};

/// How the server terminates TLS.
pub struct TlsConfig {
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    http2: bool,
    client_roots: Option<RootCertStore>,
    handshake_timeout: Duration,
}

impl std::fmt::Debug for TlsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsConfig")
            .field("certificates", &self.certs.len())
            .field("private_key", &"[redacted]")
            .field("http2", &self.http2)
            .field("client_certificates_required", &self.client_roots.is_some())
            .field("handshake_timeout", &self.handshake_timeout)
            .finish()
    }
}

fn invalid(message: &'static str) -> AppError {
    AppError::from_code(&codes::INVALID_CONFIG, message)
}

impl TlsConfig {
    /// Builds a configuration from a PEM certificate chain (leaf first) and a PEM private key
    /// (PKCS#8, PKCS#1 or SEC1). HTTP/2 is offered by default.
    ///
    /// # Errors
    /// `SWK-E004` if the PEM cannot be parsed, no certificate is present, or the key does not match the
    /// leaf certificate. Key material is never included in the message.
    pub fn from_pem(cert_chain_pem: &[u8], private_key_pem: &[u8]) -> Result<Self> {
        let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_chain_pem)
            .collect::<std::result::Result<_, _>>()
            .map_err(|_| invalid("The TLS certificate chain is not valid PEM."))?;
        if certs.is_empty() {
            return Err(invalid(
                "The TLS certificate chain contains no certificate.",
            ));
        }
        let key = PrivateKeyDer::from_pem_slice(private_key_pem)
            .map_err(|_| invalid("The TLS private key is not valid PEM."))?;
        let config = Self {
            certs,
            key,
            http2: true,
            client_roots: None,
            handshake_timeout: Duration::from_secs(10),
        };
        config.acceptor()?; // fail now, not at the first connection
        Ok(config)
    }

    /// [`TlsConfig::from_pem`] reading two files.
    ///
    /// # Errors
    /// `SWK-E004` (the paths are not echoed).
    pub fn from_pem_files(
        cert_chain: impl AsRef<Path>,
        private_key: impl AsRef<Path>,
    ) -> Result<Self> {
        let read = |path: &Path| {
            std::fs::read(path)
                .map_err(|_| invalid("A TLS certificate or key file could not be read."))
        };
        Self::from_pem(&read(cert_chain.as_ref())?, &read(private_key.as_ref())?)
    }

    /// Offer (`true`, the default) or withhold HTTP/2 in ALPN.
    #[must_use]
    pub fn http2(mut self, enabled: bool) -> Self {
        self.http2 = enabled;
        self
    }

    /// Longest a TLS handshake may take (1 ms – 5 min; default 10 s).
    #[must_use]
    pub fn handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake_timeout = timeout.clamp(Duration::from_millis(1), Duration::from_secs(300));
        self
    }

    /// Requires every client to present a certificate issued by one of the CAs in `ca_pem` (mutual TLS).
    ///
    /// # Errors
    /// `SWK-E004` if `ca_pem` holds no usable CA certificate.
    pub fn require_client_certificates(mut self, ca_pem: &[u8]) -> Result<Self> {
        let mut roots = RootCertStore::empty();
        for cert in CertificateDer::pem_slice_iter(ca_pem) {
            let cert = cert.map_err(|_| invalid("The client CA bundle is not valid PEM."))?;
            roots
                .add(cert)
                .map_err(|_| invalid("A client CA certificate is not acceptable."))?;
        }
        if roots.is_empty() {
            return Err(invalid("The client CA bundle contains no certificate."));
        }
        self.client_roots = Some(roots);
        self.acceptor()?;
        Ok(self)
    }

    pub(crate) fn handshake_deadline(&self) -> Duration {
        self.handshake_timeout
    }

    pub(crate) fn acceptor(&self) -> Result<TlsAcceptor> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .map_err(|_| invalid("The TLS protocol versions are not supported."))?;
        let builder = match &self.client_roots {
            None => builder.with_no_client_auth(),
            Some(roots) => {
                let verifier =
                    WebPkiClientVerifier::builder_with_provider(Arc::new(roots.clone()), provider)
                        .build()
                        .map_err(|_| {
                            invalid("The client certificate verifier could not be built.")
                        })?;
                builder.with_client_cert_verifier(verifier)
            }
        };
        let mut config = builder
            .with_single_cert(self.certs.clone(), self.key.clone_key())
            .map_err(|_| invalid("The TLS private key does not match the certificate."))?;
        config.alpn_protocols = if self.http2 {
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        } else {
            vec![b"http/1.1".to_vec()]
        };
        Ok(TlsAcceptor::from(Arc::new(config)))
    }
}
