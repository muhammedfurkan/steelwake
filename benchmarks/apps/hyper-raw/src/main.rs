//! Hand-routed hyper 1.x service: the floor the frameworks are measured against.

#[cfg(feature = "mimalloc")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde::Deserialize;

#[derive(Deserialize)]
struct NewItem {
    name: String,
    qty: u32,
}

fn reply(status: StatusCode, content_type: &'static str, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    Response::builder().status(status).header("content-type", content_type).body(Full::new(body.into())).unwrap()
}

async fn handle(request: Request<Incoming>) -> Result<Response<Full<Bytes>>, std::convert::Infallible> {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    let response = match (&parts.method, path) {
        (&Method::GET, "/") => reply(StatusCode::OK, "text/plain; charset=utf-8", "Hello, World!"),
        (&Method::GET, "/json") => reply(StatusCode::OK, "application/json", r#"{"message":"Hello, World!"}"#),
        (&Method::GET, p) if p.starts_with("/users/") => match p["/users/".len()..].parse::<u64>() {
            Ok(id) => {
                let verbose = parts.uri.query().is_some_and(|q| q.split('&').any(|kv| kv == "verbose=true"));
                reply(StatusCode::OK, "application/json", format!("{{\"id\":{id},\"verbose\":{verbose}}}"))
            }
            Err(_) => reply(StatusCode::BAD_REQUEST, "text/plain", ""),
        },
        (&Method::POST, "/items") => {
            let bytes = body.collect().await.map(|b| b.to_bytes()).unwrap_or_default();
            match serde_json::from_slice::<NewItem>(&bytes) {
                Ok(item) if !item.name.trim().is_empty() && (1..=100).contains(&item.qty) => reply(
                    StatusCode::CREATED,
                    "application/json",
                    serde_json::json!({"id": 1, "name": item.name, "qty": item.qty}).to_string(),
                ),
                Ok(_) => reply(StatusCode::UNPROCESSABLE_ENTITY, "text/plain", ""),
                Err(_) => reply(StatusCode::BAD_REQUEST, "text/plain", ""),
            }
        }
        _ => reply(StatusCode::NOT_FOUND, "text/plain", ""),
    };
    Ok(response)
}

fn main() {
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080);
    let workers: usize = std::env::var("WORKERS").ok().and_then(|p| p.parse().ok()).unwrap_or(4);
    tokio::runtime::Builder::new_multi_thread().worker_threads(workers).enable_all().build().unwrap().block_on(async move {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        loop {
            let Ok((stream, _)) = listener.accept().await else { continue };
            let _ = stream.set_nodelay(true);
            tokio::spawn(async move {
                let _ = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service_fn(handle)).await;
            });
        }
    });
}
