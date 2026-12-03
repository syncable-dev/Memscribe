//! The explorer over a real socket: a captured fixture session goes in, the
//! browser-facing API comes out.

use memscribe_core::SourceKind;
use memscribe_explorer::{CaptureStore, Explorer};
use memscribe_testkit::{golden::fixtures_dir, prepare_nodes};
use std::io::{Read, Write};
use std::net::TcpStream;

/// Start an explorer over the Claude Code happy-path fixture; returns `ip:port`.
fn start_explorer(dir: &tempfile::TempDir) -> String {
    let transcript = fixtures_dir().join("claude_code/2.0/happy_path_decision_then_edits.jsonl");
    let bytes = std::fs::read(&transcript).unwrap();
    let lines: String = prepare_nodes(SourceKind::ClaudeCode, &bytes, &transcript)
        .iter()
        .map(|node| format!("{}\n", serde_json::to_string(node).unwrap()))
        .collect();
    let store_path = dir.path().join("nodes.ndjson");
    std::fs::write(&store_path, lines).unwrap();

    let explorer =
        Explorer::bind(CaptureStore::open(&store_path).unwrap(), "127.0.0.1", 0).unwrap();
    let address = explorer.url().trim_start_matches("http://").to_string();
    std::thread::spawn(move || explorer.run());
    address
}

/// `GET path` with the given `Host`; returns the status and body.
fn fetch(address: &str, host: &str, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(address).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let status = response
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap();
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default();
    (status, body)
}

#[test]
fn the_captured_session_is_served_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let address = start_explorer(&dir);

    let (status, body) = fetch(&address, &address, "/api/decisions");

    assert_eq!(status, 200);
    let page: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(page["items"][0]["id"], "decision:sess-happy-001:1");
    assert_eq!(page["items"][0]["edit_count"], 2);
}

#[test]
fn the_page_and_its_scripts_are_served() {
    let dir = tempfile::tempdir().unwrap();
    let address = start_explorer(&dir);

    let (page_status, page) = fetch(&address, &address, "/");
    let (script_status, _) = fetch(&address, &address, "/js/app.js");

    assert_eq!((page_status, script_status), (200, 200));
    assert!(page.contains("Memscribe"));
}

#[test]
fn a_request_for_another_host_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let address = start_explorer(&dir);

    let (status, _) = fetch(&address, "attacker.example", "/api/overview");

    assert_eq!(status, 403);
}
