//! Trusted-proxy policy: derive the real client address from `X-Forwarded-For` **only** when the TCP peer is a
//! proxy you listed. Everything else about forwarded headers from other peers is stripped.
//!
//! Algorithm (rightmost-untrusted): take the entries from the right, skip addresses that are trusted proxies, the first
//! other address is the client. A malformed entry, too many hops or an over-long header make the whole header untrusted
//! and the peer itself is reported. With an empty proxy list no header is ever trusted.

use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};

use futures_util::future::BoxFuture;
use http::header::HeaderName;
use steelwake_core::{AppError, FromRequestParts, HttpBody, PeerAddr, RequestHead, Result, codes};

const MAX_HOPS: usize = 32;
const MAX_HEADER_BYTES: usize = 2048;
const FORWARDED_HEADERS: [&str; 5] = [
    "x-forwarded-for",
    "x-forwarded-proto",
    "x-forwarded-host",
    "x-real-ip",
    "forwarded",
];

/// One trusted network: `192.0.2.1`, `10.0.0.0/8`, `2001:db8::/32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cidr {
    network: IpAddr,
    prefix: u8,
}

impl Cidr {
    fn parse(text: &str) -> Option<Self> {
        let (addr, prefix) = match text.split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix.parse::<u8>().ok()?)),
            None => (text, None),
        };
        let network: IpAddr = addr.parse().ok()?;
        let max = if network.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(max);
        // A /0 range would trust every peer and hand X-Forwarded-For to the client.
        (1..=max)
            .contains(&prefix)
            .then_some(Self { network, prefix })
    }

    fn contains(self, ip: IpAddr) -> bool {
        match (self.network, canonical(ip)) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - u32::from(self.prefix))
                };
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u128::MAX << (128 - u32::from(self.prefix))
                };
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

/// `::ffff:a.b.c.d` is `a.b.c.d`.
pub(crate) fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 @ IpAddr::V4(_) => v4,
    }
}

/// The explicit list of proxies whose forwarding headers are believed.
#[derive(Debug, Clone, Default)]
pub struct TrustedProxies {
    nets: Vec<Cidr>,
}

impl TrustedProxies {
    /// Nobody is trusted: forwarded headers are always ignored and stripped.
    pub fn none() -> Self {
        Self::default()
    }

    /// Parses addresses or CIDR ranges. A `/0` range (`0.0.0.0/0`, `::/0`) is refused: it would trust every peer and
    /// make `X-Forwarded-For` fully client-controlled. List the real proxy addresses or networks instead.
    ///
    /// # Errors
    /// `SWK-E004` naming the index of the first bad entry (including a `/0` prefix).
    pub fn parse(entries: &[&str]) -> Result<Self> {
        let mut nets = Vec::with_capacity(entries.len());
        for (i, entry) in entries.iter().enumerate() {
            let Some(net) = Cidr::parse(entry) else {
                return Err(AppError::from_code(
                    &codes::INVALID_CONFIG,
                    format!(
                        "trusted proxy entry {i} is not an IP address or a CIDR range with a prefix of at least /1"
                    ),
                ));
            };
            nets.push(net);
        }
        Ok(Self { nets })
    }

    /// Whether `ip` is a trusted proxy.
    pub fn trusts(&self, ip: IpAddr) -> bool {
        self.nets.iter().any(|n| n.contains(ip))
    }
}

/// The resolved client, stored in the request extensions by [`ProxyLayer`]; also an extractor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ClientInfo {
    /// The client address (the TCP peer unless a trusted proxy vouched for another).
    pub ip: IpAddr,
    /// The TCP peer.
    pub peer: IpAddr,
    /// Whether the client reached the edge over HTTPS (from `X-Forwarded-Proto`, trusted proxies only).
    pub secure: bool,
    /// Whether forwarded headers were honoured.
    pub via_proxy: bool,
}

impl FromRequestParts for ClientInfo {
    async fn from_request_parts(head: &mut RequestHead) -> Result<Self> {
        head.extensions()
            .get::<ClientInfo>()
            .copied()
            .ok_or_else(|| {
                AppError::internal(
                    "ProxyLayer is not installed (App::outer_layer(ProxyLayer::new(..)))",
                )
            })
    }
}

/// Parses one `X-Forwarded-For` element: `203.0.113.9`, `203.0.113.9:4711`, `[2001:db8::1]:4711`, `2001:db8::1`.
fn parse_hop(text: &str) -> Option<IpAddr> {
    let text = text.trim();
    if let Ok(ip) = text.parse::<IpAddr>() {
        return Some(ip);
    }
    if let Some(rest) = text.strip_prefix('[') {
        let (inside, _) = rest.split_once(']')?;
        return inside.parse().ok();
    }
    let (host, port) = text.rsplit_once(':')?;
    port.parse::<u16>().ok()?;
    host.parse::<Ipv4Addr>().ok().map(IpAddr::V4)
}

/// The client address vouched for by the proxies, or `None` if the header cannot be trusted.
fn forwarded_client(trusted: &TrustedProxies, headers: &http::HeaderMap) -> Option<IpAddr> {
    let mut hops = Vec::new();
    let mut total = 0;
    for value in headers.get_all("x-forwarded-for") {
        total += value.len();
        if total > MAX_HEADER_BYTES {
            return None;
        }
        for part in value.to_str().ok()?.split(',') {
            hops.push(parse_hop(part)?);
            if hops.len() > MAX_HOPS {
                return None;
            }
        }
    }
    let leftmost = *hops.first()?;
    Some(
        hops.iter()
            .rev()
            .copied()
            .find(|ip| !trusted.trusts(*ip))
            .unwrap_or(leftmost),
    )
}

/// An [`App::outer_layer`](steelwake_core::App::outer_layer) that fills [`ClientInfo`] and strips untrusted forwarding headers.
#[derive(Debug, Clone)]
pub struct ProxyLayer {
    trusted: Arc<TrustedProxies>,
}

impl ProxyLayer {
    /// A layer for `trusted`.
    pub fn new(trusted: TrustedProxies) -> Self {
        Self {
            trusted: Arc::new(trusted),
        }
    }
}

impl<S> tower_layer::Layer<S> for ProxyLayer {
    type Service = ProxyService<S>;

    fn layer(&self, inner: S) -> ProxyService<S> {
        ProxyService {
            inner,
            trusted: Arc::clone(&self.trusted),
        }
    }
}

/// The service produced by [`ProxyLayer`].
#[derive(Debug, Clone)]
pub struct ProxyService<S> {
    inner: S,
    trusted: Arc<TrustedProxies>,
}

impl<S> tower_service::Service<http::Request<HttpBody>> for ProxyService<S>
where
    S: tower_service::Service<
            http::Request<HttpBody>,
            Response = http::Response<HttpBody>,
            Error = Infallible,
        > + Send
        + 'static,
    S::Future: Send + 'static,
{
    type Response = http::Response<HttpBody>;
    type Error = Infallible;
    type Future = BoxFuture<'static, std::result::Result<Self::Response, Infallible>>;

    fn poll_ready(
        &mut self,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::result::Result<(), Infallible>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut request: http::Request<HttpBody>) -> Self::Future {
        let peer = request
            .extensions()
            .get::<PeerAddr>()
            .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |p| canonical(p.0.ip()));
        let mut info = ClientInfo {
            ip: peer,
            peer,
            secure: false,
            via_proxy: false,
        };
        if self.trusted.trusts(peer) {
            if let Some(client) = forwarded_client(&self.trusted, request.headers()) {
                info.ip = canonical(client);
                info.via_proxy = true;
            } else if request.headers().contains_key("x-forwarded-for") {
                tracing::debug!(target: "steelwake_auth", "untrustworthy X-Forwarded-For from a trusted proxy; using the peer");
            }
            info.secure = request
                .headers()
                .get_all("x-forwarded-proto")
                .iter()
                .next_back()
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"));
        } else {
            // Not a proxy we trust: nothing downstream may believe these.
            for name in FORWARDED_HEADERS {
                request.headers_mut().remove(HeaderName::from_static(name));
            }
        }
        request.extensions_mut().insert(info);
        let future = self.inner.call(request);
        Box::pin(future)
    }
}
