//! MCP server over stdio or HTTP: GhostPane's browser tools for agents (Claude Code and similar).
//!
//! The server runs on its own thread with a tokio runtime; the browser stays on the main thread.
//! Wire them up with [`bridge::channel`]: the server sends [`bridge::Request`]s, the main loop passes
//! them to a [`Host`] after every engine round.

pub mod bridge;
mod host;
mod http;
mod report;
mod server;

pub use host::{Handled, Host};
pub use http::{HttpOptions, spawn_http_server};

use bridge::{Bridge, Request};
use rmcp::ServiceExt;

/// Starts the MCP server on stdin and `out` (stdout when `None`) in a thread of its own. When the
/// client disconnects, the server sends [`Request::Shutdown`].
pub fn spawn_stdio_server(bridge: Bridge, out: Option<std::fs::File>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("cannot start the tokio runtime");
        runtime.block_on(async {
            let service = server::Ghostpane::new(bridge.clone());
            let served = match out {
                Some(out) => service.serve((tokio::io::stdin(), tokio::fs::File::from_std(out))).await,
                None => service.serve(rmcp::transport::stdio()).await,
            };
            match served {
                Ok(running) => {
                    let _ = running.waiting().await;
                }
                Err(e) => eprintln!("MCP server failed to start: {e}"),
            }
        });
        bridge.notify(Request::Shutdown);
    })
}
