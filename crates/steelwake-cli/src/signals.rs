//! Termination signals as a shutdown request, so the long-running commands clean up their child processes the same way
//! they do on Ctrl-C or end of input (no `unsafe`: `tokio::signal` only).

use std::future::Future;

#[cfg(unix)]
use tokio::signal::unix::{Signal, SignalKind, signal};

#[cfg(unix)]
async fn next(stream: &mut Option<Signal>) {
    match stream {
        Some(stream) => {
            stream.recv().await;
        }
        None => std::future::pending().await,
    }
}

/// Resolves on SIGTERM, SIGHUP or SIGINT (Ctrl-C on other platforms). The handlers are installed when this is called,
/// not when the future is first polled, so a signal that arrives early is not lost to the default action.
// Off Unix there is nothing to install eagerly, so clippy suggests `async fn`; the Unix shape is the one that must stay.
#[cfg_attr(not(unix), allow(clippy::manual_async_fn))]
pub(crate) fn shutdown() -> impl Future<Output = ()> {
    #[cfg(unix)]
    let mut handlers = [
        SignalKind::terminate(),
        SignalKind::hangup(),
        SignalKind::interrupt(),
    ]
    .map(|kind| signal(kind).ok());
    async move {
        #[cfg(unix)]
        {
            let [term, hup, int] = &mut handlers;
            tokio::select! {
                () = next(term) => {}
                () = next(hup) => {}
                () = next(int) => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}
