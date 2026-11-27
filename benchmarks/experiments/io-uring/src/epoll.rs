// The smallest HTTP/1.1 plaintext server on Tokio's epoll reactor: one single-threaded runtime per worker,
// each with its own SO_REUSEPORT listener. Only the I/O mechanism is under test.
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const RESPONSE: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: 11\r\n\r\nHello World";

fn listener(addr: SocketAddr) -> std::net::TcpListener {
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    socket.set_reuse_address(true).unwrap();
    socket.set_reuse_port(true).unwrap();
    socket.bind(&addr.into()).unwrap();
    socket.listen(1024).unwrap();
    socket.set_nonblocking(true).unwrap();
    socket.into()
}

fn main() {
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080);
    let workers: usize = std::env::var("WORKERS").ok().and_then(|p| p.parse().ok()).unwrap_or(2);
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let threads: Vec<_> = (0..workers)
        .map(|_| {
            let std_listener = listener(addr);
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                rt.block_on(async move {
                    let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
                    loop {
                        let (mut stream, _) = listener.accept().await.unwrap();
                        stream.set_nodelay(true).unwrap();
                        tokio::spawn(async move {
                            let mut buf = vec![0u8; 8192];
                            let mut have = 0;
                            loop {
                                let n = match stream.read(&mut buf[have..]).await {
                                    Ok(0) | Err(_) => return,
                                    Ok(n) => n,
                                };
                                have += n;
                                // Every complete request (head ends with a blank line) gets one answer.
                                let mut start = 0;
                                let mut out = 0;
                                while let Some(at) = buf[start..have].windows(4).position(|w| w == b"\r\n\r\n") {
                                    start += at + 4;
                                    out += 1;
                                }
                                buf.copy_within(start..have, 0);
                                have -= start;
                                for _ in 0..out {
                                    if stream.write_all(RESPONSE).await.is_err() {
                                        return;
                                    }
                                }
                            }
                        });
                    }
                })
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
}
