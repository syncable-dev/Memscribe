use assert_cmd::Command;
use serde_json::{json, Value};
use std::fs;

#[test]
fn bind_only_a_proven_session_interval() {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../memscribe-adapters/tests/fixtures/claude-usage.jsonl");
    let export = |session: &str, last: &str| {
        Command::cargo_bin("memscribe")
            .unwrap()
            .arg("usage")
            .arg(&file)
            .args([
                "--as",
                "claude_code",
                "--workspace-id",
                "w",
                "--project-id",
                "p",
                "--session-id",
                session,
                "--run-id",
                "run",
                "--first-event-id",
                "m1",
                "--last-event-id",
                last,
            ])
            .assert()
    };
    let ok = export("s", "m1").success();
    let row: Value = serde_json::from_slice(&ok.get_output().stdout).unwrap();
    assert_eq!(row["runId"], "run");
    assert_eq!(row["context"]["projectId"], "p");
    assert_eq!(row["tokens"]["totalTokens"], 118232);
    for bad in [export("another", "m1"), export("s", "missing")] {
        assert!(bad.failure().get_output().stdout.is_empty());
    }
}

#[test]
fn scoped_steps_keep_parallel_calls_without_repeating_the_request() {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../memscribe-adapters/tests/fixtures/claude-usage.jsonl");
    let output = Command::cargo_bin("memscribe")
        .unwrap()
        .arg("usage")
        .arg(file)
        .args([
            "--as",
            "claude_code",
            "--workspace-id",
            "w",
            "--project-id",
            "p",
            "--run-id",
            "r",
            "--session-id",
            "s",
            "--first-event-id",
            "m1",
            "--last-event-id",
            "m1",
            "--include-steps",
        ])
        .assert()
        .success();
    let stdout = std::str::from_utf8(&output.get_output().stdout).unwrap();
    let rows = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["tokens"]["totalTokens"], 118232);
    assert_eq!(rows[1]["kind"], "usage_steps");
    assert_eq!(rows[1]["runId"], "r");
    assert_eq!(rows[1]["entries"].as_array().unwrap().len(), 2);
    assert_eq!(rows[1]["entries"][0]["action"], "read");
    assert!(!stdout.contains("PRIVATE"));
    assert!(!stdout.contains("callId"));
}

#[test]
fn usage_command_writes_only_deltas_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("thread.jsonl");
    let checkpoint = dir.path().join("checkpoint.json");
    let sample = |n: u64| {
        json!({"method":"thread/tokenUsage/updated","params":{"threadId":"t","turnId":"tu","tokenUsage":{"total":{"inputTokens":n/2,"outputTokens":n/2,"totalTokens":n}}}}).to_string()
    };
    let read = || {
        let out = Command::cargo_bin("memscribe")
            .unwrap()
            .arg("usage")
            .arg(&input)
            .args([
                "--as",
                "codex",
                "--workspace-id",
                "w",
                "--resumed",
                "--checkpoint",
            ])
            .arg(&checkpoint)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>()
    };
    fs::write(
        &input,
        format!("{{\"prompt\":\"PRIVATE\"}}\n{}\n", sample(100)),
    )
    .unwrap();
    let first = read();
    assert_eq!(first[0]["reason"], "missing_baseline");
    assert!(!fs::read_to_string(&checkpoint).unwrap().contains("PRIVATE"));
    fs::write(
        &input,
        format!("{}\n{}\n{}\n", sample(100), sample(140), sample(140)),
    )
    .unwrap();
    let resumed = read();
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0]["tokens"]["totalTokens"], 40);
    assert!(read().is_empty());
}

#[test]
fn hermes_db_projects_one_partial_session_even_without_optional_columns() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch("CREATE TABLE sessions (id TEXT PRIMARY KEY,model TEXT,started_at REAL,title TEXT,input_tokens INTEGER,output_tokens INTEGER);
    CREATE TABLE messages (id INTEGER PRIMARY KEY,session_id TEXT,role TEXT,content TEXT,tool_call_id TEXT,tool_calls TEXT,timestamp REAL);
    INSERT INTO sessions VALUES ('s','hermes',1770000000.25,'PRIVATE',42,12);
    INSERT INTO messages VALUES (1,'s','assistant','PRIVATE',NULL,NULL,1770000001.50);").unwrap();
    drop(conn);
    let out = Command::cargo_bin("memscribe")
        .unwrap()
        .arg("usage")
        .arg(db)
        .args(["--as", "hermes", "--workspace-id", "w"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let row: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(row["scope"], "session");
    assert_eq!(row["observedAtMs"], 1770000000250_u64);
    assert_eq!(row["raw"]["inputTokens"], 42);
    assert_eq!(row["reason"], "unknown_basis");
    assert!(!row.to_string().contains("PRIVATE"));
}
