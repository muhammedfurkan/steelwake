//! An in-process `OpenID` Connect provider double: discovery, JWKS and a token endpoint that enforces PKCE, single-use codes,
//! redirect-URI equality and client authentication, so that the relying party is exercised against protocol behaviour and not
//! against mocks of its own functions. It is **not** a real provider.

#![allow(dead_code, unreachable_pub)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use ring::rand::SystemRandom;
use ring::signature::{
    ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair, RSA_PKCS1_SHA256, RsaKeyPair,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const REDIRECT_URI: &str = "https://app.example.test/callback";

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

pub enum TestKey {
    Ec { pair: EcdsaKeyPair, kid: String },
    Rsa { pair: RsaKeyPair, kid: String },
}

impl TestKey {
    pub fn ec(kid: &str) -> Arc<Self> {
        let rng = SystemRandom::new();
        let document =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, document.as_ref(), &rng)
                .unwrap();
        Arc::new(Self::Ec {
            pair,
            kid: kid.to_owned(),
        })
    }

    /// A 2048-bit RSA key generated with the `openssl` command line (ring cannot generate RSA keys).
    pub fn rsa(kid: &str) -> Arc<Self> {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rsa.der");
        let status = std::process::Command::new("openssl")
            .args([
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                "rsa_keygen_bits:2048",
            ])
            .args(["-outform", "DER", "-out"])
            .arg(&file)
            .stderr(std::process::Stdio::null())
            .status()
            .expect("openssl is required to generate an RSA test key");
        assert!(status.success(), "openssl genpkey failed");
        let der = std::fs::read(&file).unwrap();
        // OpenSSL 3.0 on Linux writes the traditional PKCS#1 form for `-outform DER`; newer builds and LibreSSL write PKCS#8.
        let pair = RsaKeyPair::from_pkcs8(&der)
            .or_else(|_| RsaKeyPair::from_der(&der))
            .expect("the generated RSA key is PKCS#8 or PKCS#1");
        Arc::new(Self::Rsa {
            pair,
            kid: kid.to_owned(),
        })
    }

    pub fn kid(&self) -> &str {
        match self {
            Self::Ec { kid, .. } | Self::Rsa { kid, .. } => kid,
        }
    }

    pub fn jwk(&self) -> Value {
        match self {
            Self::Ec { pair, kid } => {
                let point = pair.public_key().as_ref();
                json!({"kty": "EC", "crv": "P-256", "alg": "ES256", "use": "sig", "kid": kid,
                       "x": B64.encode(&point[1..33]), "y": B64.encode(&point[33..65])})
            }
            Self::Rsa { pair, kid } => {
                let (n, e) = rsa_components(pair.public().as_ref());
                json!({"kty": "RSA", "alg": "RS256", "use": "sig", "kid": kid,
                       "n": B64.encode(n), "e": B64.encode(e)})
            }
        }
    }

    pub fn alg(&self) -> &'static str {
        match self {
            Self::Ec { .. } => "ES256",
            Self::Rsa { .. } => "RS256",
        }
    }

    fn sign(&self, message: &[u8]) -> Vec<u8> {
        let rng = SystemRandom::new();
        match self {
            Self::Ec { pair, .. } => pair.sign(&rng, message).unwrap().as_ref().to_vec(),
            Self::Rsa { pair, .. } => {
                let mut signature = vec![0u8; pair.public().modulus_len()];
                pair.sign(&RSA_PKCS1_SHA256, &rng, message, &mut signature)
                    .unwrap();
                signature
            }
        }
    }
}

type ClaimsEdit = Arc<dyn Fn(&mut Map<String, Value>) + Send + Sync>;
type DiscoveryEdit = Arc<dyn Fn(&mut Value) + Send + Sync>;

#[derive(Clone, Default)]
pub struct Tweaks {
    pub claims: Option<ClaimsEdit>,
    /// Overrides the `alg` header.
    pub alg: Option<String>,
    /// `Some(None)` leaves `kid` out of the header; `Some(Some(k))` sets it.
    pub kid: Option<Option<String>>,
    /// Index of the key that signs.
    pub sign_with: usize,
    /// Flip a bit of the signature.
    pub tamper: bool,
    /// Secret for an HS256 signature (algorithm-confusion attack).
    pub hmac_secret: Option<String>,
}

#[derive(Clone)]
pub enum Mode {
    Normal,
    Status(u16),
    Hang,
    Huge,
    NoIdToken,
    Redirect,
}

struct Grant {
    nonce: String,
    challenge: String,
}

pub struct Idp {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub keys: Mutex<Vec<Arc<TestKey>>>,
    pub tweaks: Mutex<Tweaks>,
    pub token_mode: Mutex<Mode>,
    pub discovery_mode: Mutex<Mode>,
    pub discovery_edit: Mutex<Option<DiscoveryEdit>>,
    pub jwks_mode: Mutex<Mode>,
    pub jwks_override: Mutex<Option<Value>>,
    pub extra_token_fields: Mutex<Map<String, Value>>,
    pub hits: Mutex<HashMap<String, usize>>,
    pub last_token_request: Mutex<Option<(Option<String>, String)>>,
    codes: Mutex<HashMap<String, Grant>>,
    counter: Mutex<u64>,
}

fn response(status: u16, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

impl Idp {
    pub async fn start(client_id: &str, client_secret: Option<&str>) -> Arc<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let idp = Arc::new(Self {
            issuer: format!("http://127.0.0.1:{port}"),
            client_id: client_id.to_owned(),
            client_secret: client_secret.map(str::to_owned),
            keys: Mutex::new(vec![TestKey::ec("key-1")]),
            tweaks: Mutex::new(Tweaks::default()),
            token_mode: Mutex::new(Mode::Normal),
            discovery_mode: Mutex::new(Mode::Normal),
            discovery_edit: Mutex::new(None),
            jwks_mode: Mutex::new(Mode::Normal),
            jwks_override: Mutex::new(None),
            extra_token_fields: Mutex::new(Map::new()),
            hits: Mutex::new(HashMap::new()),
            last_token_request: Mutex::new(None),
            codes: Mutex::new(HashMap::new()),
            counter: Mutex::new(0),
        });
        let server = Arc::clone(&idp);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let server = Arc::clone(&server);
                tokio::spawn(async move { server.serve(stream).await });
            }
        });
        idp
    }

    pub fn hits(&self, name: &str) -> usize {
        self.hits.lock().unwrap().get(name).copied().unwrap_or(0)
    }

    fn hit(&self, name: &str) {
        *self
            .hits
            .lock()
            .unwrap()
            .entry(name.to_owned())
            .or_default() += 1;
    }

    pub fn tweak(&self, f: impl FnOnce(&mut Tweaks)) {
        f(&mut self.tweaks.lock().unwrap());
    }

    pub fn edit_claims(&self, f: impl Fn(&mut Map<String, Value>) + Send + Sync + 'static) {
        self.tweaks.lock().unwrap().claims = Some(Arc::new(f));
    }

    pub fn set_jwks_override(&self, document: Value) {
        *self.jwks_override.lock().unwrap() = Some(document);
    }

    pub fn edit_discovery(&self, f: impl Fn(&mut Value) + Send + Sync + 'static) {
        *self.discovery_edit.lock().unwrap() = Some(Arc::new(f));
    }

    /// What the browser would do at the authorization endpoint: check the request, hand out a one-time code and build the
    /// callback query string.
    pub fn authorize(&self, authorization_url: &str) -> (String, String) {
        let url = url::Url::parse(authorization_url).unwrap();
        assert_eq!(url.path(), "/authorize");
        let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(query["response_type"], "code");
        assert_eq!(query["client_id"], self.client_id);
        assert_eq!(query["redirect_uri"], REDIRECT_URI);
        assert!(query["scope"].split(' ').any(|s| s == "openid"));
        assert_eq!(query["code_challenge_method"], "S256");
        assert!(
            query["code_challenge"].len() >= 43,
            "a SHA-256 challenge is 43 characters"
        );
        assert!(query["state"].len() >= 32 && query["nonce"].len() >= 32);
        assert_ne!(query["state"], query["nonce"]);
        if let Some(secret) = &self.client_secret {
            assert!(
                !authorization_url.contains(secret.as_str()),
                "the client secret never goes into the browser URL"
            );
        }
        let code = {
            let mut counter = self.counter.lock().unwrap();
            *counter += 1;
            format!("code-{}-{}", *counter, &query["state"][..8])
        };
        self.codes.lock().unwrap().insert(
            code.clone(),
            Grant {
                nonce: query["nonce"].clone(),
                challenge: query["code_challenge"].clone(),
            },
        );
        (code, query["state"].clone())
    }

    pub fn callback(code: &str, state: &str) -> String {
        format!("code={code}&state={state}")
    }

    pub fn mint(&self, nonce: &str) -> String {
        let tweaks = self.tweaks.lock().unwrap().clone();
        let keys = self.keys.lock().unwrap();
        let key = Arc::clone(&keys[tweaks.sign_with.min(keys.len() - 1)]);
        drop(keys);
        let mut claims = Map::new();
        for (name, value) in [
            ("iss", json!(self.issuer)),
            ("aud", json!(self.client_id)),
            ("sub", json!("user-123")),
            ("exp", json!(now() + 300)),
            ("iat", json!(now())),
            ("nonce", json!(nonce)),
            ("email", json!("ada@example.test")),
            ("email_verified", json!(true)),
            ("name", json!("Ada Lovelace")),
        ] {
            claims.insert(name.to_owned(), value);
        }
        if let Some(edit) = &tweaks.claims {
            edit(&mut claims);
        }
        let alg = tweaks.alg.clone().unwrap_or_else(|| key.alg().to_owned());
        let mut header = json!({"alg": alg, "typ": "JWT"});
        match &tweaks.kid {
            None => header["kid"] = json!(key.kid()),
            Some(Some(kid)) => header["kid"] = json!(kid),
            Some(None) => {}
        }
        let signing_input = format!(
            "{}.{}",
            B64.encode(serde_json::to_vec(&header).unwrap()),
            B64.encode(serde_json::to_vec(&Value::Object(claims)).unwrap())
        );
        let mut signature = if alg == "none" {
            Vec::new()
        } else if let Some(secret) = &tweaks.hmac_secret {
            let hmac_key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
            ring::hmac::sign(&hmac_key, signing_input.as_bytes())
                .as_ref()
                .to_vec()
        } else {
            key.sign(signing_input.as_bytes())
        };
        if tweaks.tamper {
            if let Some(last) = signature.last_mut() {
                *last ^= 1;
            }
        }
        format!("{signing_input}.{}", B64.encode(signature))
    }

    async fn serve(self: Arc<Self>, mut stream: TcpStream) {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            let Ok(n) = stream.read(&mut chunk).await else {
                return;
            };
            if n == 0 {
                return;
            }
            buffer.extend_from_slice(&chunk[..n]);
            if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
        };
        let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
        let mut lines = head.lines();
        let request_line = lines.next().unwrap_or_default().to_owned();
        let headers: HashMap<String, String> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
            .collect();
        let length: usize = headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        while buffer.len() < header_end + length {
            let Ok(n) = stream.read(&mut chunk).await else {
                return;
            };
            if n == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..n]);
        }
        let body = String::from_utf8_lossy(&buffer[header_end..]).into_owned();
        let reply = match request_line
            .split(' ')
            .take(2)
            .collect::<Vec<_>>()
            .as_slice()
        {
            ["GET", "/.well-known/openid-configuration"] => self.discovery_reply().await,
            ["GET", "/jwks" | "/jwks-v2"] => self.jwks_reply().await,
            ["POST", "/token"] => {
                self.token_reply(headers.get("authorization").cloned(), &body)
                    .await
            }
            _ => response(404, "{}"),
        };
        let _ = stream.write_all(&reply).await;
        let _ = stream.shutdown().await;
    }

    async fn simple_mode(&self, mode: &Mode) -> Option<Vec<u8>> {
        match mode {
            Mode::Normal | Mode::NoIdToken => None,
            Mode::Status(code) => Some(response(*code, "{\"error\":\"boom\"}")),
            Mode::Hang => {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Some(response(200, "{}"))
            }
            Mode::Huge => Some(response(200, &format!("{{\"pad\":\"{}\"}}", "x".repeat(3 * 1024 * 1024)))),
            Mode::Redirect => Some(
                "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:1/elsewhere\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .as_bytes()
                    .to_vec(),
            ),
        }
    }

    async fn discovery_reply(&self) -> Vec<u8> {
        self.hit("discovery");
        let mode = self.discovery_mode.lock().unwrap().clone();
        if let Some(reply) = self.simple_mode(&mode).await {
            return reply;
        }
        let mut document = json!({
            "issuer": self.issuer,
            "authorization_endpoint": format!("{}/authorize", self.issuer),
            "token_endpoint": format!("{}/token", self.issuer),
            "jwks_uri": format!("{}/jwks", self.issuer),
            "code_challenge_methods_supported": ["S256"],
            "id_token_signing_alg_values_supported": ["ES256", "RS256"],
        });
        let edit = self.discovery_edit.lock().unwrap().clone();
        if let Some(edit) = edit {
            edit(&mut document);
        }
        response(200, &document.to_string())
    }

    async fn jwks_reply(&self) -> Vec<u8> {
        self.hit("jwks");
        let mode = self.jwks_mode.lock().unwrap().clone();
        if let Some(reply) = self.simple_mode(&mode).await {
            return reply;
        }
        if let Some(document) = self.jwks_override.lock().unwrap().clone() {
            return response(200, &document.to_string());
        }
        let keys: Vec<Value> = self.keys.lock().unwrap().iter().map(|k| k.jwk()).collect();
        response(200, &json!({"keys": keys}).to_string())
    }

    async fn token_reply(&self, authorization: Option<String>, body: &str) -> Vec<u8> {
        self.hit("token");
        *self.last_token_request.lock().unwrap() = Some((authorization.clone(), body.to_owned()));
        let mode = self.token_mode.lock().unwrap().clone();
        if let Some(reply) = self.simple_mode(&mode).await {
            return reply;
        }
        let invalid = |why: &str| {
            response(
                400,
                &json!({"error": "invalid_grant", "error_description": why}).to_string(),
            )
        };
        let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        if form.get("grant_type").map(String::as_str) != Some("authorization_code") {
            return invalid("grant_type");
        }
        if form.get("redirect_uri").map(String::as_str) != Some(REDIRECT_URI) {
            return invalid("redirect_uri");
        }
        match &self.client_secret {
            Some(secret) => {
                let enc = |s: &str| {
                    url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>()
                };
                let expected = format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(format!(
                        "{}:{}",
                        enc(&self.client_id),
                        enc(secret)
                    ))
                );
                if authorization.as_deref() != Some(expected.as_str())
                    || form.contains_key("client_secret")
                {
                    return invalid("client authentication");
                }
            }
            None => {
                if form.get("client_id") != Some(&self.client_id) || authorization.is_some() {
                    return invalid("client_id");
                }
            }
        }
        let Some(grant) = form
            .get("code")
            .and_then(|c| self.codes.lock().unwrap().remove(c))
        else {
            return invalid("unknown or reused code");
        };
        let verifier = form.get("code_verifier").cloned().unwrap_or_default();
        if B64.encode(Sha256::digest(verifier.as_bytes())) != grant.challenge {
            return invalid("PKCE verifier does not match the challenge");
        }
        let mut reply = Map::new();
        reply.insert("access_token".into(), json!("ACCESS-TOKEN-CANARY"));
        reply.insert("refresh_token".into(), json!("REFRESH-TOKEN-CANARY"));
        reply.insert("token_type".into(), json!("Bearer"));
        if !matches!(mode, Mode::NoIdToken) {
            reply.insert("id_token".into(), json!(self.mint(&grant.nonce)));
        }
        for (k, v) in self.extra_token_fields.lock().unwrap().iter() {
            reply.insert(k.clone(), v.clone());
        }
        response(200, &Value::Object(reply).to_string())
    }
}

/// Minimal DER reader for `RSAPublicKey ::= SEQUENCE { modulus INTEGER, publicExponent INTEGER }`.
fn rsa_components(der: &[u8]) -> (Vec<u8>, Vec<u8>) {
    fn length(bytes: &[u8]) -> (usize, usize) {
        if bytes[0] < 0x80 {
            (usize::from(bytes[0]), 1)
        } else {
            let count = usize::from(bytes[0] & 0x7f);
            let value = bytes[1..=count]
                .iter()
                .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
            (value, 1 + count)
        }
    }
    assert_eq!(der[0], 0x30);
    let (_, used) = length(&der[1..]);
    let mut rest = &der[1 + used..];
    let mut integers = Vec::new();
    for _ in 0..2 {
        assert_eq!(rest[0], 0x02);
        let (len, used) = length(&rest[1..]);
        let start = 1 + used;
        let value: Vec<u8> = rest[start..start + len]
            .iter()
            .copied()
            .skip_while(|b| *b == 0)
            .collect();
        integers.push(value);
        rest = &rest[start + len..];
    }
    let exponent = integers.pop().unwrap();
    let modulus = integers.pop().unwrap();
    (modulus, exponent)
}
