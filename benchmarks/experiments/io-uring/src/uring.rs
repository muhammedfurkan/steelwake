// The same server on io_uring (tokio-uring): owned buffers, completion-based reads and writes.
use std::net::SocketAddr;
use tokio_uring::buf::BoundedBuf;

const RESPONSE: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: 11\r\n\r\nHello World";

fn listener(addr: SocketAddr) -> std::net::TcpListener {
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    socket.set_reuse_address(true).unwrap();
    socket.set_reuse_port(true).unwrap();
    socket.bind(&addr.into()).unwrap();
    socket.listen(1024).unwrap();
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
                tokio_uring::start(async move {
                    let listener = tokio_uring::net::TcpListener::from_std(std_listener);
                    loop {
                        let (stream, _) = listener.accept().await.unwrap();
                        stream.set_nodelay(true).unwrap();
                        tokio_uring::spawn(async move {
                            let mut buf = vec![0u8; 8192];
                            let mut have = 0usize;
                            loop {
                                let slice = buf.slice(have..);
                                let (res, slice) = stream.read(slice).await;
                                buf = slice.into_inner();
                                let n = match res {
                                    Ok(0) | Err(_) => return,
                                    Ok(n) => n,
                                };
                                have += n;
                                let mut start = 0;
                                let mut out = 0;
                                while let Some(at) = buf[start..have].windows(4).position(|w| w == b"\r\n\r\n") {
                                    start += at + 4;
                                    out += 1;
                                }
                                buf.copy_within(start..have, 0);
                                have -= start;
                                for _ in 0..out {
                                    let (res, _) = stream.write_all(RESPONSE.to_vec()).await;
                                    if res.is_err() {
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
