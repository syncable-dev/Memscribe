//! The HTTP side: a small read-only server. Bound to loopback (the default),
//! it answers only requests addressed to a loopback name, so a web page cannot
//! read your transcripts through a DNS-rebinding trick.

use crate::api;
use crate::assets;
use crate::live::LiveStore;
use crate::query::Params;
use crate::store::{CaptureStore, StoreError};
use std::net::SocketAddr;
use std::sync::Arc;
use std::thread;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

/// How many requests the explorer answers at once.
const WORKERS: usize = 4;
/// The names a browser on this machine uses for loopback.
const LOOPBACK_NAMES: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];
const JSON: &str = "application/json";
const TEXT: &str = "text/plain; charset=utf-8";

/// Why the explorer could not start.
#[derive(Debug, thiserror::Error)]
pub enum ExplorerError {
    /// The store could not be read.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The address could not be listened on.
    #[error("cannot listen on {address}: {reason}")]
    Bind {
        /// The address asked for.
        address: String,
        /// Why it failed.
        reason: String,
    },
}

/// Which `Host` headers the explorer answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostGuard {
    /// Only a loopback name on this port.
    Loopback {
        /// The port the explorer listens on.
        port: u16,
    },
    /// Any host: the explorer was bound to a network interface on purpose.
    Open,
}

impl HostGuard {
    /// The guard an explorer listening on `address` needs.
    #[must_use]
    pub fn for_address(address: SocketAddr) -> HostGuard {
        if address.ip().is_loopback() {
            HostGuard::Loopback {
                port: address.port(),
            }
        } else {
            HostGuard::Open
        }
    }

    /// Whether a request with this `Host` header may be answered.
    #[must_use]
    pub fn admits(&self, host: Option<&str>) -> bool {
        match self {
            HostGuard::Open => true,
            HostGuard::Loopback { port } => host.is_some_and(|host| {
                LOOPBACK_NAMES
                    .iter()
                    .any(|name| host.eq_ignore_ascii_case(&format!("{name}:{port}")))
            }),
        }
    }
}

/// The parts of a request the explorer looks at.
#[derive(Debug, Default)]
pub struct RequestHead {
    /// `GET` or `HEAD`.
    pub reads_only: bool,
    /// The path, without the query.
    pub path: String,
    /// The raw query string.
    pub query: String,
    /// The `Host` header.
    pub host: Option<String>,
}

/// A response, before it goes on the wire.
#[derive(Debug)]
pub struct Reply {
    /// The HTTP status.
    pub status: u16,
    /// The `Content-Type`.
    pub content_type: &'static str,
    /// The body.
    pub body: Vec<u8>,
}

/// Answer one request.
#[must_use]
pub fn answer(live: &LiveStore, guard: HostGuard, head: &RequestHead) -> Reply {
    if !guard.admits(head.host.as_deref()) {
        return Reply::text(403, "This explorer only answers on its loopback address.");
    }
    if !head.reads_only {
        return Reply::text(405, "The explorer is read-only.");
    }
    if let Some(endpoint) = head.path.strip_prefix("/api/") {
        return answer_api(live, endpoint, &head.query);
    }
    match assets::find(&head.path) {
        Some(asset) => Reply {
            status: 200,
            content_type: asset.content_type,
            body: asset.body.as_bytes().to_vec(),
        },
        None => Reply::text(404, "Not found."),
    }
}

fn answer_api(live: &LiveStore, endpoint: &str, query: &str) -> Reply {
    let snapshot = live.latest();
    match api::respond(&snapshot, endpoint, &Params::parse(query)) {
        Ok(body) => Reply::json(200, body),
        Err(error) => {
            let body = serde_json::json!({ "error": error.message() });
            Reply::json(error.status(), body.to_string().into_bytes())
        }
    }
}

impl Reply {
    fn text(status: u16, message: &str) -> Reply {
        Reply {
            status,
            content_type: TEXT,
            body: message.as_bytes().to_vec(),
        }
    }

    fn json(status: u16, body: Vec<u8>) -> Reply {
        Reply {
            status,
            content_type: JSON,
            body,
        }
    }

    fn into_response(self) -> Response<std::io::Cursor<Vec<u8>>> {
        let headers = security_headers()
            .into_iter()
            .chain([("Content-Type", self.content_type)])
            .filter_map(|(name, value)| Header::from_bytes(name, value).ok());
        headers.fold(
            Response::from_data(self.body).with_status_code(StatusCode(self.status)),
            Response::with_header,
        )
    }
}

/// The headers every reply carries: no caching, no sniffing, no framing, and
/// scripts from this origin only.
#[must_use]
pub fn security_headers() -> [(&'static str, &'static str); 5] {
    [
        ("Cache-Control", "no-store"),
        ("X-Content-Type-Options", "nosniff"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Frame-Options", "DENY"),
        (
            "Content-Security-Policy",
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
             img-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; \
             frame-ancestors 'none'",
        ),
    ]
}

impl RequestHead {
    fn of(request: &Request) -> RequestHead {
        let url = request.url();
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let host = request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Host"))
            .map(|h| h.value.as_str().to_string());
        RequestHead {
            reads_only: matches!(request.method(), Method::Get | Method::Head),
            path: path.to_string(),
            query: query.to_string(),
            host,
        }
    }
}

/// A running explorer.
pub struct Explorer {
    address: SocketAddr,
    worker: Worker,
}

/// What each serving thread shares.
#[derive(Clone)]
struct Worker {
    http: Arc<Server>,
    live: Arc<LiveStore>,
    guard: HostGuard,
}

impl Worker {
    fn serve_until_closed(&self) {
        while let Ok(request) = self.http.recv() {
            let reply = answer(&self.live, self.guard, &RequestHead::of(&request));
            // A browser that hung up mid-reply needs nothing more from us.
            let _ = request.respond(reply.into_response());
        }
    }
}

impl Explorer {
    /// Read the store and start listening.
    ///
    /// # Errors
    /// An [`ExplorerError`] when the store cannot be read or the address is taken.
    pub fn bind(store: CaptureStore, host: &str, port: u16) -> Result<Explorer, ExplorerError> {
        let live = LiveStore::open(store)?;
        let bind_error = |reason: String| ExplorerError::Bind {
            address: format!("{host}:{port}"),
            reason,
        };
        let http = Server::http((host, port)).map_err(|e| bind_error(e.to_string()))?;
        let address = http
            .server_addr()
            .to_ip()
            .ok_or_else(|| bind_error("not an IP socket".into()))?;
        let worker = Worker {
            http: Arc::new(http),
            live: Arc::new(live),
            guard: HostGuard::for_address(address),
        };
        Ok(Explorer { address, worker })
    }

    /// Where to point a browser.
    #[must_use]
    pub fn url(&self) -> String {
        if self.address.ip().is_unspecified() {
            format!("http://localhost:{}", self.address.port())
        } else {
            format!("http://{}", self.address)
        }
    }

    /// Whether only this machine can reach the explorer.
    #[must_use]
    pub fn is_loopback(&self) -> bool {
        self.address.ip().is_loopback()
    }

    /// Serve until the process ends.
    pub fn run(self) {
        let threads: Vec<_> = (0..WORKERS)
            .map(|_| {
                let worker = self.worker.clone();
                thread::spawn(move || worker.serve_until_closed())
            })
            .collect();
        for thread in threads {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::{conversation, decision};
    use memscribe_core::PreparedNode;

    const PORT: u16 = 7878;

    fn live_store(dir: &tempfile::TempDir) -> LiveStore {
        let nodes: Vec<PreparedNode> = vec![
            conversation("sess-1", 1, "use postgres"),
            decision(1, "use postgres"),
        ];
        let path = dir.path().join("nodes.ndjson");
        let lines: String = nodes
            .iter()
            .map(|n| format!("{}\n", serde_json::to_string(n).unwrap()))
            .collect();
        std::fs::write(&path, lines).unwrap();
        LiveStore::open(CaptureStore::open(&path).unwrap()).unwrap()
    }

    fn get(path: &str, query: &str) -> RequestHead {
        RequestHead {
            reads_only: true,
            path: path.into(),
            query: query.into(),
            host: Some(format!("127.0.0.1:{PORT}")),
        }
    }

    fn loopback() -> HostGuard {
        HostGuard::Loopback { port: PORT }
    }

    #[test]
    fn the_page_is_served_at_the_root() {
        let dir = tempfile::tempdir().unwrap();

        let reply = answer(&live_store(&dir), loopback(), &get("/", ""));

        assert_eq!(
            (reply.status, reply.content_type),
            (200, "text/html; charset=utf-8")
        );
    }

    #[test]
    fn the_api_answers_in_json() {
        let dir = tempfile::tempdir().unwrap();

        let reply = answer(
            &live_store(&dir),
            loopback(),
            &get("/api/decisions", "q=postgres"),
        );

        assert_eq!(
            (reply.status, reply.content_type),
            (200, "application/json")
        );
        let page: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(page["items"][0]["id"], "decision:sess-1:1");
    }

    #[test]
    fn an_api_error_answers_with_its_status_and_a_message() {
        let dir = tempfile::tempdir().unwrap();

        let reply = answer(
            &live_store(&dir),
            loopback(),
            &get("/api/decision", "id=nope"),
        );

        assert_eq!(reply.status, 404);
        let body: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
        assert!(body["error"].as_str().unwrap().contains("nope"));
    }

    #[test]
    fn an_unknown_path_is_not_found() {
        let dir = tempfile::tempdir().unwrap();

        assert_eq!(
            answer(&live_store(&dir), loopback(), &get("/etc/passwd", "")).status,
            404
        );
    }

    #[test]
    fn a_write_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let post = RequestHead {
            reads_only: false,
            ..get("/api/decisions", "")
        };

        assert_eq!(answer(&live_store(&dir), loopback(), &post).status, 405);
    }

    #[test]
    fn a_request_addressed_to_another_host_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let rebound = RequestHead {
            host: Some("evil.example:7878".into()),
            ..get("/api/overview", "")
        };

        assert_eq!(answer(&live_store(&dir), loopback(), &rebound).status, 403);
    }

    #[test]
    fn a_loopback_guard_admits_only_loopback_names_on_its_port() {
        let guard = loopback();

        for host in [
            "localhost:7878",
            "127.0.0.1:7878",
            "[::1]:7878",
            "LOCALHOST:7878",
        ] {
            assert!(guard.admits(Some(host)), "{host}");
        }
        for host in [
            "localhost:9999",
            "evil.example:7878",
            "127.0.0.1.evil.example:7878",
        ] {
            assert!(!guard.admits(Some(host)), "{host}");
        }
        assert!(!guard.admits(None));
    }

    #[test]
    fn binding_a_network_interface_opens_the_guard() {
        let loopback_address: SocketAddr = "127.0.0.1:7878".parse().unwrap();
        let network_address: SocketAddr = "0.0.0.0:7878".parse().unwrap();

        assert_eq!(HostGuard::for_address(loopback_address), loopback());
        assert_eq!(HostGuard::for_address(network_address), HostGuard::Open);
        assert!(HostGuard::Open.admits(Some("my-laptop.lan:7878")));
    }

    #[test]
    fn scripts_may_come_only_from_the_explorer_itself() {
        let csp = security_headers()
            .into_iter()
            .find(|(name, _)| *name == "Content-Security-Policy")
            .map(|(_, value)| value)
            .unwrap();

        assert!(csp.contains("script-src 'self'"));
        assert!(csp.contains("frame-ancestors 'none'"));
    }
}
