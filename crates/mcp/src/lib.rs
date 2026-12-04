//! MCP server over stdio: ghostpane's browser tools for agents (Claude Code and similar).
//!
//! The server runs on its own thread with a tokio runtime; the browser stays on the main thread.
//! Wire them up with [`bridge::channel`]: the server sends [`bridge::Request`]s, the main loop passes
//! them to a [`Host`] after every engine round.

pub mod bridge;
mod host;
mod server;

pub use host::{Handled, Host};

use bridge::{Bridge, Request};
use rmcp::ServiceExt;

/// Starts the MCP server on stdin/stdout in a thread of its own. When the client disconnects, the
/// server sends [`Request::Shutdown`].
pub fn spawn_stdio_server(bridge: Bridge) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("cannot start the tokio runtime");
        runtime.block_on(async {
            match server::Ghostpane::new(bridge.clone()).serve(rmcp::transport::stdio()).await {
                Ok(running) => {
                    let _ = running.waiting().await;
                }
                Err(e) => eprintln!("MCP server failed to start: {e}"),
            }
        });
        bridge.notify(Request::Shutdown);
    })
}
