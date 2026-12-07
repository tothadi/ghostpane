//! MCP over HTTP (streamable HTTP, `/mcp`) on an axum server, for remote agents. Other routes (the
//! remote viewer) can be served next to it on the same port, behind the same token.

use crate::bridge::{Bridge, Request};
use crate::server::Ghostpane;
use axum::Router;
use axum::extract::{Request as HttpRequest, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

pub struct HttpOptions {
    pub listen: SocketAddr,
    /// Required from clients as `Authorization: Bearer <token>` (or the `ghostpane_token` cookie, or
    /// a `token` query parameter for links). `None` only on loopback addresses.
    pub token: Option<String>,
    /// Serve the MCP endpoint `/mcp` (off when the server only carries the viewer).
    pub mcp: bool,
    /// More routes on the same server (the viewer), behind the same token.
    pub extra: Option<Router>,
    /// The host's idle timeout for tabs (`None`: off). An MCP session that sends nothing for longer ends,
    /// and its tabs close with it; the session outlives the timeout, so the tabs' own timeout decides.
    pub tab_idle_timeout: Option<Duration>,
}

/// Binds `opts.listen` and serves in a thread of its own. Returns the bound address once listening.
/// On Ctrl-C or SIGTERM the server stops and sends [`Request::Shutdown`].
pub fn spawn_http_server(bridge: Bridge, opts: HttpOptions) -> Result<SocketAddr, String> {
    if opts.token.is_none() && !opts.listen.ip().is_loopback() {
        return Err(format!("{} is not a loopback address: a token is required", opts.listen));
    }
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("cannot start the tokio runtime");
        let served_bridge = bridge.clone();
        runtime.block_on(async move {
            let listener = match tokio::net::TcpListener::bind(opts.listen).await {
                Ok(l) => l,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("cannot listen on {}: {e}", opts.listen)));
                    return;
                }
            };
            let _ = ready_tx.send(listener.local_addr().map_err(|e| e.to_string()));
            let app = router(served_bridge, &opts);
            let served = axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await;
            if let Err(e) = served {
                eprintln!("HTTP server failed: {e}");
            }
        });
        bridge.notify(Request::Shutdown);
    });
    ready_rx.recv().map_err(|_| "HTTP server thread ended".to_string())?
}

fn router(bridge: Bridge, opts: &HttpOptions) -> Router {
    // Loopback: keep rmcp's Host check against DNS rebinding. Other addresses: the token protects.
    let config = if opts.listen.ip().is_loopback() {
        StreamableHttpServerConfig::default()
    } else {
        StreamableHttpServerConfig::default().with_allowed_hosts(Vec::<String>::new())
    };
    // Every session is a client of its own; they share the per-tab locks, so actions on a tab still
    // take turns.
    let prototype = Ghostpane::new(bridge);
    let mut sessions = LocalSessionManager::default();
    sessions.session_config.keep_alive =
        Some(opts.tab_idle_timeout.map_or(Duration::from_secs(24 * 3600), |t| t + Duration::from_secs(300)));
    let mcp = StreamableHttpService::new(move || Ok(prototype.for_new_client()), Arc::new(sessions), config);
    let mut app = if opts.mcp { Router::new().nest_service("/mcp", mcp) } else { Router::new() };
    if let Some(extra) = &opts.extra {
        app = app.merge(extra.clone());
    }
    match &opts.token {
        Some(token) => app.layer(middleware::from_fn_with_state(Arc::new(token.clone()), require_token)),
        None => app,
    }
}

async fn require_token(State(token): State<Arc<String>>, request: HttpRequest, next: Next) -> Result<Response, StatusCode> {
    let headers = request.headers();
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let cookie = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix("ghostpane_token="));
    let query = request
        .uri()
        .query()
        .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("token=")));
    let by_query = bearer.or(cookie).is_none();
    let given = bearer.or(cookie).or(query);
    if !given.is_some_and(|g| same(g.as_bytes(), token.as_bytes())) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let mut response = next.run(request).await;
    // A link with the token (opened once) leaves a cookie, so later links without it work on that device.
    if by_query && token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b)) {
        let cookie = format!("ghostpane_token={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000");
        if let Ok(value) = header::HeaderValue::from_str(&cookie) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    Ok(response)
}

/// Compares without an early exit, so the time taken doesn't tell how much of the token matched.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn same_compares_whole_tokens() {
        assert!(super::same(b"abc", b"abc"));
        assert!(!super::same(b"abc", b"abd"));
        assert!(!super::same(b"ab", b"abc"));
    }
}
