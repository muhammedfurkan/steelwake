//! `App::outer_layer` wraps the whole pipeline (including unrouted requests) and the network
//! server records the TCP peer; both are contracts other crates (CORS, trusted proxies) build on.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use futures_util::future::BoxFuture;
use steelwake::prelude::*;
use steelwake::{HttpBody, OuterService, PeerAddr};
use steelwake_testing::{TestClient, TestServer};

type Log = Arc<Mutex<Vec<String>>>;

/// Records `name`, the path and the peer before the request, and the status after it.
#[derive(Clone)]
struct Tag {
    name: &'static str,
    log: Log,
    header: bool,
}

impl tower_layer::Layer<OuterService> for Tag {
    type Service = TagService;
    fn layer(&self, inner: OuterService) -> TagService {
        TagService {
            inner,
            tag: self.clone(),
        }
    }
}

#[derive(Clone)]
struct TagService {
    inner: OuterService,
    tag: Tag,
}

impl tower_service::Service<http::Request<HttpBody>> for TagService {
    type Response = http::Response<HttpBody>;
    type Error = Infallible;
    type Future = BoxFuture<'static, Result<Self::Response, Infallible>>;

    fn poll_ready(&mut self, cx: &mut TaskContext<'_>) -> Poll<Result<(), Infallible>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: http::Request<HttpBody>) -> Self::Future {
        let tag = self.tag.clone();
        let peer = request
            .extensions()
            .get::<PeerAddr>()
            .map_or_else(|| "none".to_owned(), |p| p.0.ip().to_string());
        tag.log.lock().unwrap().push(format!(
            "{}>{} {} peer={peer}",
            tag.name,
            request.method(),
            request.uri().path()
        ));
        let future = self.inner.call(request);
        Box::pin(async move {
            let mut response = future.await?;
            tag.log
                .lock()
                .unwrap()
                .push(format!("{}<{}", tag.name, response.status().as_u16()));
            if tag.header {
                response
                    .headers_mut()
                    .insert("x-outer", http::HeaderValue::from_static("yes"));
            }
            Ok(response)
        })
    }
}

fn app(log: &Log) -> App {
    let mut app = App::new();
    app.get("/ok", || async { "ok" }).unwrap();
    app.outer_layer(Tag {
        name: "A",
        log: Arc::clone(log),
        header: true,
    });
    app.outer_layer(Tag {
        name: "B",
        log: Arc::clone(log),
        header: false,
    });
    app
}

#[tokio::test]
async fn outer_layers_see_routed_and_unrouted_requests_first_added_is_outermost() {
    let log: Log = Arc::default();
    let client = TestClient::new(&app(&log).build().await.unwrap());

    for (method, path, status) in [
        ("GET", "/ok", 200),
        ("GET", "/missing", 404),
        ("POST", "/ok", 405),
        ("OPTIONS", "/ok", 204),
    ] {
        log.lock().unwrap().clear();
        let response = client
            .request(method.parse().unwrap(), path)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status, "{method} {path}");
        assert_eq!(response.header("x-outer"), Some("yes"), "{method} {path}");
        assert_eq!(
            *log.lock().unwrap(),
            vec![
                format!("A>{method} {path} peer=127.0.0.1"),
                format!("B>{method} {path} peer=127.0.0.1"),
                format!("B<{status}"),
                format!("A<{status}"),
            ],
            "A is outermost: it sees the request first and the response last"
        );
    }
}

#[tokio::test]
async fn the_network_server_records_the_real_tcp_peer() {
    let log: Log = Arc::default();
    let server = TestServer::serve(app(&log).build().await.unwrap())
        .await
        .unwrap();
    let response = server.get("/ok").send().await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(response.header("x-outer"), Some("yes"));
    assert!(
        log.lock().unwrap()[0].ends_with("peer=127.0.0.1"),
        "{:?}",
        log.lock().unwrap()
    );
    // A test cannot spoof the peer of a real connection.
    let error = server
        .get("/ok")
        .peer("10.0.0.1:1")
        .send()
        .await
        .unwrap_err();
    assert!(error.to_string().contains("in-process"), "{error}");
}

#[tokio::test]
async fn without_outer_layers_nothing_changes_and_a_test_peer_is_visible_to_handlers() {
    let mut app = App::new();
    app.get("/peer", |ctx: Context| async move {
        let peer = ctx.extensions().get::<PeerAddr>().map(|p| p.0.to_string());
        Ok::<_, AppError>(peer.unwrap_or_default())
    })
    .unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    assert_eq!(
        client.get("/peer").send().await.unwrap().text(),
        "127.0.0.1:49152"
    );
    assert_eq!(
        client
            .get("/peer")
            .peer("203.0.113.9:4000")
            .send()
            .await
            .unwrap()
            .text(),
        "203.0.113.9:4000"
    );
}
