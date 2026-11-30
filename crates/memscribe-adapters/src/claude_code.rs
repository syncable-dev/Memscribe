//! Claude Code adapter.
//!
//! Transcripts: `~/.claude/projects/<slug>/<session>.jsonl`, append-only JSONL,
//! DAG via `parentUuid`. Dialogue: `type:user`/`assistant` records;
//! `message.content[]` text/thinking/tool_use/tool_result; `model`, `usage`.
//! Edits: `toolUseResult.structuredPatch` (Edit/Write/MultiEdit) → old/new/
//! unified; `file-history-snapshot` baseline. Quirks: dedup by `uuid`; a
//! session's summary may live in another file (join by `leafUuid`); subagents
//! are separate `isSidechain` files.
//!
//! One on-disk record can normalize to several events: an assistant record with
//! a `tool_use` block emits an [`EventKind::AssistantTurn`] plus an
//! [`EventKind::ToolCall`]; a user record with a `tool_result` block emits an
//! [`EventKind::UserTurn`] plus an [`EventKind::ToolResult`]; an edit record's
//! top-level `toolUseResult.structuredPatch` emits an [`EventKind::FileEdit`].
//!
//! Whose words a user-role record holds is read from the tool's own flags, never
//! guessed from the text: a record flagged `isMeta` / `isCompactSummary` is the
//! harness speaking and stays an [`EventKind::Unknown`]; a `queued_command`
//! attachment with a human origin is a message typed while the agent worked and
//! becomes an [`EventKind::UserTurn`]; a question-dialog result
//! (`toolUseResult.questions` + `answers`) emits one more
//! [`EventKind::UserTurn`] per answered question, carrying a [`Part::Answer`].
//!
//! Every event for one record shares that record's `uuid` lineage; secondary
//! events derive a deterministic id from `uuid` + a stable discriminator so they
//! never collide. The whole record is deduplicated once, on its `uuid`.

use crate::util;
use memscribe_core::{
    content_id, CaptureEvent, Diff, DiscoverCfg, EventKind, GitRef, ParseCtx, ParseError, Part,
    ProjectRef, RawRecord, SchemaVariant, SourceKind, TranscriptAdapter, TranscriptHandle, Usage,
};
use std::path::PathBuf;

const SOURCE: SourceKind = SourceKind::ClaudeCode;

/// Adapter for Anthropic Claude Code transcripts.
#[derive(Debug, Default, Clone, Copy)]
pub struct ClaudeCodeAdapter;

impl TranscriptAdapter for ClaudeCodeAdapter {
    fn source_kind(&self) -> SourceKind {
        SOURCE
    }

    fn discover(&self, cfg: &DiscoverCfg) -> Vec<TranscriptHandle> {
        discover_transcripts(cfg)
    }

    fn parse(&self, raw: &RawRecord, ctx: &mut ParseCtx) -> Result<Vec<CaptureEvent>, ParseError> {
        // A blank line or non-JSON line carries nothing; stay lossless via the
        // shared stub (which routes non-JSON to Unknown and skips blanks).
        let Some(value) = util::parse_json_line(raw) else {
            return util::stub_parse(SOURCE, raw, ctx);
        };
        Ok(parse_record(raw, ctx, &value))
    }

    fn schema_fingerprint(&self, sample: &RawRecord) -> SchemaVariant {
        fingerprint(sample)
    }
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// Discover `<config>/projects/<slug>/<session>.jsonl` transcripts. The config
/// dir is `CLAUDE_CONFIG_DIR` (memscribe.toml override, then the REAL process
/// env var — Claude Code's own officially documented override, per
/// code.claude.com/docs/en/claude-directory — else `<home>/.claude`).
///
/// Before this fix, a user who legitimately set `CLAUDE_CONFIG_DIR` in their
/// shell (the real, documented way to relocate Claude Code's data) was never
/// honored unless they ALSO duplicated it into a memscribe.toml — silently
/// diverging from where Claude Code itself actually writes transcripts.
fn discover_transcripts(cfg: &DiscoverCfg) -> Vec<TranscriptHandle> {
    let base = cfg
        .overrides
        .get("CLAUDE_CONFIG_DIR")
        .cloned()
        .or_else(|| {
            std::env::var("CLAUDE_CONFIG_DIR")
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| cfg.home_dir().join(".claude"));
    let projects = base.join("projects");

    // Workspace scoping (`project_filter`): Claude Code's per-project dirs are
    // the cwd slugified (every non-alphanumeric byte → '-'), so a workspace
    // root maps to its slug plus every `<slug>-…` sub-project dir. Without
    // this, a capture daemon anchored to ONE workspace ingested every
    // workspace's sessions on the machine — foreign projects' conversations
    // polluted the decision store (found live: a client project's sessions
    // in a different workspace's memory). `None` keeps the old global walk.
    let slug_prefix = cfg.project_filter.as_deref().map(project_slug);

    let mut out = Vec::new();
    for entry in walkdir::WalkDir::new(&projects)
        .into_iter()
        .filter_map(Result::ok)
    {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        if let Some(slug) = &slug_prefix {
            let in_scope = path
                .strip_prefix(&projects)
                .ok()
                .and_then(|rel| rel.components().next())
                .and_then(|c| c.as_os_str().to_str())
                .is_some_and(|dir| dir == slug || dir.starts_with(&format!("{slug}-")));
            if !in_scope {
                continue;
            }
        }
        let session_hint = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_string);
        out.push(TranscriptHandle {
            path: path.to_path_buf(),
            source: SOURCE,
            session_hint,
            compressed: false,
        });
    }
    // Deterministic order regardless of filesystem walk order.
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Claude Code's project-directory slug for a cwd: every non-alphanumeric byte
/// becomes `-` (so `/Users/x/Desktop/Ws` → `-Users-x-Desktop-Ws`). Pure.
fn project_slug(cwd: &std::path::Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

// ---------------------------------------------------------------------------
// Fingerprinting
// ---------------------------------------------------------------------------

/// Fingerprint a sample record. Claude Code records are JSON objects carrying a
/// `type` plus `uuid`/`message`/`parentUuid` shape and (modern) a top-level
/// `version`.
fn fingerprint(sample: &RawRecord) -> SchemaVariant {
    let Some(value) = util::parse_json_line(sample) else {
        return SchemaVariant::unknown(SOURCE);
    };
    let has_type = value.get("type").and_then(|v| v.as_str()).is_some();
    let looks_claude = value.get("uuid").is_some()
        || value.get("parentUuid").is_some()
        || value.get("sessionId").is_some()
        || value.get("message").is_some();
    if !has_type || !looks_claude {
        return SchemaVariant::unknown(SOURCE);
    }
    // The `2.x` line stamps a top-level `version`; older lines do not.
    let variant = match value.get("version").and_then(|v| v.as_str()) {
        Some(v) if v.starts_with("2.") => "claude_code/2.0",
        Some(_) => "claude_code/1.x",
        None => "claude_code/unknown",
    };
    SchemaVariant::certain(SOURCE, variant)
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Parse one record into zero or more normalized events.
fn parse_record(
    raw: &RawRecord,
    ctx: &mut ParseCtx,
    value: &serde_json::Value,
) -> Vec<CaptureEvent> {
    // Learn the session id the first time we see it (subagents keep their own
    // distinct sessionId — we never merge sidechains into the parent session).
    if ctx.session_id.is_none() {
        if let Some(sid) = value.get("sessionId").and_then(|v| v.as_str()) {
            ctx.session_id = Some(sid.to_string());
        }
    }

    // The record's native id and DAG parent.
    let uuid = value
        .get("uuid")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| content_id(&raw.bytes));
    let parent_uuid = value
        .get("parentUuid")
        .and_then(|v| v.as_str())
        .map(str::to_string);

    // Idempotency: a repeated record (same uuid) yields nothing on the replay.
    if !ctx.first_seen(&uuid) {
        return Vec::new();
    }

    let ts = util::ts_from(value, &["timestamp", "time", "ts"]);
    let rec_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("");

    // The very first record opens the session: capture cwd / git / model /
    // version as a SessionStart, then continue parsing the same record's body.
    let mut events: Vec<CaptureEvent> = Vec::new();
    let is_session_start = ctx.project.is_none() && session_startable(rec_type);
    if is_session_start {
        let project = project_from(value);
        ctx.project = Some(project.clone());
        let model = string_field(value, "model").or_else(|| {
            value
                .get("message")
                .and_then(|m| m.get("model"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        });
        let tool_version = string_field(value, "version");
        events.push(util::mk_event(
            SOURCE,
            ctx,
            raw,
            session_start_id(&uuid),
            parent_uuid.clone(),
            ts,
            EventKind::SessionStart {
                cwd: project.cwd.clone(),
                git: project.git.clone(),
                model,
                tool_version,
            },
        ));
    }

    match rec_type {
        // A user-role record the harness wrote (injected skill text, a hook's
        // feedback, an image reference, a compaction summary) is not a turn of
        // the human: keep it lossless, under the record's own uuid so the DAG
        // stays whole, but never as a `UserTurn`.
        "user" if harness_user_kind(value).is_some() => {
            let raw_type = harness_user_kind(value).unwrap_or("user").to_string();
            events.push(util::mk_event(
                SOURCE,
                ctx,
                raw,
                uuid.clone(),
                parent_uuid,
                ts,
                EventKind::Unknown {
                    raw_type,
                    raw: value.clone(),
                },
            ));
        }
        "user" => parse_turn(raw, ctx, value, &uuid, parent_uuid, ts, false, &mut events),
        "assistant" => parse_turn(raw, ctx, value, &uuid, parent_uuid, ts, true, &mut events),
        // What the human typed while the agent was working is recorded as a
        // queued-command attachment, not as a `user` record: it is a turn.
        "attachment" => match queued_human_turn(value) {
            Some((text, parts)) => events.push(util::mk_event(
                SOURCE,
                ctx,
                raw,
                uuid.clone(),
                parent_uuid,
                ts,
                EventKind::UserTurn { text, parts },
            )),
            None => events.push(util::unknown_event(SOURCE, ctx, raw, value.clone())),
        },
        "summary" | "file-history-snapshot" | "system" => {
            // Recognized container records we do not normalize into a turn:
            // keep them lossless as Unknown (a summary explicitly maps to
            // Unknown per the format spec).
            events.push(util::unknown_event(SOURCE, ctx, raw, value.clone()));
        }
        _ => {
            events.push(util::unknown_event(SOURCE, ctx, raw, value.clone()));
        }
    }

    events
}

/// The `raw_type` for a `user` record that the harness wrote, or `None` when the
/// record is (or may carry) something else.
///
/// Claude Code flags these itself: `isMeta` (skill bodies, hook feedback,
/// "another session sent …", image references, resume prompts) and
/// `isCompactSummary` (the model-written summary that replaces history after a
/// compaction). The flag is the only certain signal — the text of such a record
/// reads like instructions and used to be gated as the human's own. A flagged
/// record that also carries a tool result or an edit is left to the normal path
/// so none of that is lost.
fn harness_user_kind(value: &serde_json::Value) -> Option<&'static str> {
    let flag = |k: &str| value.get(k).and_then(serde_json::Value::as_bool) == Some(true);
    let kind = if flag("isCompactSummary") {
        "user_compact_summary"
    } else if flag("isMeta") {
        "user_meta"
    } else {
        return None;
    };
    if value.get("toolUseResult").is_some() {
        return None;
    }
    let has_tool_result = value
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
        .is_some_and(|blocks| {
            blocks
                .iter()
                .any(|b| b.get("type").and_then(|v| v.as_str()) == Some("tool_result"))
        });
    if has_tool_result {
        return None;
    }
    Some(kind)
}

/// The text and parts of a message the human typed while the agent was working.
///
/// Claude Code records it as `{"type":"attachment","attachment":{"type":
/// "queued_command","prompt":…,"origin":{"kind":"human"}}}` and shows it to the
/// model inside a system reminder; it never becomes a `user` record. Only a
/// queued command the tool itself marks as the human's is taken: background-task
/// notifications and messages from other agent sessions use the same record
/// with a different origin.
fn queued_human_turn(value: &serde_json::Value) -> Option<(String, Vec<Part>)> {
    let att = value.get("attachment")?;
    if att.get("type").and_then(|v| v.as_str()) != Some("queued_command") {
        return None;
    }
    let origin = att.get("origin");
    let origin_kind = origin
        .and_then(|o| o.get("kind"))
        .or(origin)
        .and_then(|v| v.as_str());
    let human = match origin_kind {
        Some(kind) => kind == "human",
        // Older records carry no origin; `humanTurn` is the same statement.
        None => att.get("humanTurn").and_then(serde_json::Value::as_bool) == Some(true),
    };
    if !human {
        return None;
    }
    let mut text = String::new();
    let mut parts: Vec<Part> = Vec::new();
    match att.get("prompt")? {
        serde_json::Value::String(s) => {
            push_text(&mut text, s);
            parts.push(Part::Text { text: s.clone() });
        }
        serde_json::Value::Array(blocks) => {
            for block in blocks {
                match block.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                    "text" => {
                        let t = block.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        push_text(&mut text, t);
                        parts.push(Part::Text {
                            text: t.to_string(),
                        });
                    }
                    "image" => parts.push(Part::Image {
                        media_type: block
                            .get("source")
                            .and_then(|s| s.get("media_type"))
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                    }),
                    _ => parts.push(Part::Other { raw: block.clone() }),
                }
            }
        }
        _ => return None,
    }
    Some((text, parts))
}

/// The structured answers in a question-dialog result: one [`Part::Answer`] per
/// answered question, in source order.
///
/// When the agent asks through `AskUserQuestion`, what the human picked comes
/// back as a tool result; the record's top-level `toolUseResult` holds the
/// questions (with the offered option labels) and the answers. Both must be
/// present — `answers` alone is not enough to know this is that dialog.
fn answer_parts(value: &serde_json::Value) -> Vec<Part> {
    let Some(tur) = value.get("toolUseResult") else {
        return Vec::new();
    };
    let (Some(answers), Some(questions)) = (
        tur.get("answers").and_then(|v| v.as_object()),
        tur.get("questions").and_then(|v| v.as_array()),
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (question, answer) in answers {
        let asked = questions
            .iter()
            .find(|q| q.get("question").and_then(|v| v.as_str()) == Some(question.as_str()));
        let options: Vec<String> = asked
            .and_then(|q| q.get("options"))
            .and_then(|v| v.as_array())
            .map(|opts| {
                opts.iter()
                    .filter_map(|o| o.get("label").and_then(|v| v.as_str()))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let multi = asked
            .and_then(|q| q.get("multiSelect"))
            .and_then(serde_json::Value::as_bool)
            == Some(true);
        let given: Vec<String> = match answer {
            serde_json::Value::String(s) => split_multi_select(s, &options, multi),
            serde_json::Value::Array(items) => items
                .iter()
                .filter_map(|v| v.as_str())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        };
        if given.iter().all(|a| a.trim().is_empty()) {
            continue;
        }
        out.push(Part::Answer {
            question: question.clone(),
            options,
            answers: given,
        });
    }
    out
}

/// A multi-select answer recorded as one `", "`-joined string is split back into
/// its option labels — only when the question allowed several picks, the string
/// is not itself a label, and every piece is one. Anything else stays whole.
fn split_multi_select(answer: &str, options: &[String], multi: bool) -> Vec<String> {
    if multi && !options.iter().any(|o| o == answer) {
        let pieces: Vec<&str> = answer.split(", ").collect();
        if pieces.len() > 1 && pieces.iter().all(|p| options.iter().any(|o| o == p)) {
            return pieces.into_iter().map(str::to_string).collect();
        }
    }
    vec![answer.to_string()]
}

/// Whether a record type can open a session (only the dialogue records carry the
/// cwd/git/version we bind the project from).
fn session_startable(rec_type: &str) -> bool {
    matches!(rec_type, "user" | "assistant" | "system")
}

/// Parse a `user`/`assistant` record body into a turn plus any embedded
/// tool_use / tool_result / file-edit events.
#[allow(clippy::too_many_arguments)]
fn parse_turn(
    raw: &RawRecord,
    ctx: &mut ParseCtx,
    value: &serde_json::Value,
    uuid: &str,
    parent_uuid: Option<String>,
    ts: memscribe_core::Timestamp,
    is_assistant: bool,
    events: &mut Vec<CaptureEvent>,
) {
    let message = value.get("message");
    let blocks = message.and_then(|m| m.get("content"));

    let mut text = String::new();
    let mut thinking = String::new();
    let mut parts: Vec<Part> = Vec::new();
    // Tool calls / results discovered inside the content blocks; emitted after
    // the turn so the turn always precedes its embedded tool events.
    let mut tool_calls: Vec<(String, String, serde_json::Value)> = Vec::new();
    let mut tool_results: Vec<(String, bool, serde_json::Value)> = Vec::new();

    match blocks {
        // content as a plain string.
        Some(serde_json::Value::String(s)) => {
            push_text(&mut text, s);
            parts.push(Part::Text { text: s.clone() });
        }
        // content as an array of typed blocks.
        Some(serde_json::Value::Array(arr)) => {
            for block in arr {
                let btype = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match btype {
                    "text" => {
                        let t = block.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        push_text(&mut text, t);
                        parts.push(Part::Text {
                            text: t.to_string(),
                        });
                    }
                    "thinking" => {
                        let t = block.get("thinking").and_then(|v| v.as_str()).unwrap_or("");
                        push_text(&mut thinking, t);
                        parts.push(Part::Thinking {
                            text: t.to_string(),
                        });
                    }
                    "tool_use" => {
                        let call_id = block
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let name = block
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let args = block
                            .get("input")
                            .cloned()
                            .unwrap_or(serde_json::Value::Null);
                        parts.push(Part::ToolUse {
                            call_id: call_id.clone(),
                            name: name.clone(),
                            args: args.clone(),
                        });
                        tool_calls.push((call_id, name, args));
                    }
                    "tool_result" => {
                        let call_id = block
                            .get("tool_use_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let is_error = block
                            .get("is_error")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                        let output = block
                            .get("content")
                            .cloned()
                            .unwrap_or(serde_json::Value::Null);
                        parts.push(Part::ToolResult {
                            call_id: call_id.clone(),
                            output: output.clone(),
                        });
                        tool_results.push((call_id, !is_error, output));
                    }
                    "image" => {
                        let media_type = block
                            .get("source")
                            .and_then(|s| s.get("media_type"))
                            .and_then(|v| v.as_str())
                            .map(str::to_string);
                        parts.push(Part::Image { media_type });
                    }
                    _ => {
                        parts.push(Part::Other { raw: block.clone() });
                    }
                }
            }
        }
        _ => {}
    }

    // The turn event itself, carrying the record's native uuid.
    if is_assistant {
        let model = message
            .and_then(|m| m.get("model"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| string_field(value, "model"));
        let usage = message.and_then(|m| m.get("usage")).map(usage_from);
        events.push(util::mk_event(
            SOURCE,
            ctx,
            raw,
            uuid.to_string(),
            parent_uuid.clone(),
            ts,
            EventKind::AssistantTurn {
                text,
                thinking: if thinking.is_empty() {
                    None
                } else {
                    Some(thinking)
                },
                model,
                usage,
                parts,
            },
        ));
    } else {
        events.push(util::mk_event(
            SOURCE,
            ctx,
            raw,
            uuid.to_string(),
            parent_uuid.clone(),
            ts,
            EventKind::UserTurn { text, parts },
        ));
    }

    // Embedded tool calls (assistant) — one ToolCall per tool_use block.
    for (idx, (call_id, name, args)) in tool_calls.into_iter().enumerate() {
        events.push(util::mk_event(
            SOURCE,
            ctx,
            raw,
            derived_id(uuid, "tool_call", idx),
            Some(uuid.to_string()),
            ts,
            EventKind::ToolCall {
                call_id,
                name,
                args,
            },
        ));
    }

    // Embedded tool results (user) — one ToolResult per tool_result block.
    for (idx, (call_id, ok, output)) in tool_results.into_iter().enumerate() {
        events.push(util::mk_event(
            SOURCE,
            ctx,
            raw,
            derived_id(uuid, "tool_result", idx),
            Some(uuid.to_string()),
            ts,
            EventKind::ToolResult {
                call_id,
                ok,
                output,
            },
        ));
    }

    // A top-level `toolUseResult` with a structured patch is a file edit.
    if let Some(edit) = parse_file_edit(value) {
        events.push(util::mk_event(
            SOURCE,
            ctx,
            raw,
            derived_id(uuid, "file_edit", 0),
            Some(uuid.to_string()),
            ts,
            edit,
        ));
    }

    // A question-dialog result: each answered question is a turn of the human —
    // their answer, which was never typed as turn text. One turn per answer, so
    // each has its own `seq` and a consumer that keys a decision by its turn can
    // tell two answers from one dialog apart.
    if !is_assistant {
        for (idx, answer) in answer_parts(value).into_iter().enumerate() {
            events.push(util::mk_event(
                SOURCE,
                ctx,
                raw,
                derived_id(uuid, "answer", idx),
                Some(uuid.to_string()),
                ts,
                EventKind::UserTurn {
                    text: String::new(),
                    parts: vec![answer],
                },
            ));
        }
    }
}

/// Build a [`EventKind::FileEdit`] from a record's top-level `toolUseResult`,
/// when it carries a `structuredPatch`. Returns `None` otherwise.
fn parse_file_edit(value: &serde_json::Value) -> Option<EventKind> {
    let tur = value.get("toolUseResult")?;
    let patch = tur.get("structuredPatch")?.as_array()?;

    let path = tur
        .get("filePath")
        .and_then(|v| v.as_str())
        .map(PathBuf::from)
        .unwrap_or_default();
    let old = tur
        .get("oldString")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let new = tur
        .get("newString")
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let mut unified_lines: Vec<String> = Vec::new();
    let mut added: u32 = 0;
    let mut removed: u32 = 0;
    for hunk in patch {
        if let Some(lines) = hunk.get("lines").and_then(|v| v.as_array()) {
            for line in lines {
                if let Some(s) = line.as_str() {
                    if let Some(first) = s.chars().next() {
                        if first == '+' {
                            added += 1;
                        } else if first == '-' {
                            removed += 1;
                        }
                    }
                    unified_lines.push(s.to_string());
                }
            }
        }
    }
    let unified = if unified_lines.is_empty() {
        None
    } else {
        Some(unified_lines.join("\n"))
    };

    // The originating tool call id. An edit's structuredPatch arrives on the
    // tool_result record, so the call id is the content block's `tool_use_id`
    // (a `tool_result`) — or, when the patch is colocated with the call, the
    // `tool_use` block's `id`. Either block type resolves the same call.
    let call_id = value
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
        .and_then(|arr| {
            arr.iter()
                .find_map(|b| match b.get("type").and_then(|v| v.as_str()) {
                    Some("tool_result") => b
                        .get("tool_use_id")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    Some("tool_use") => b.get("id").and_then(|v| v.as_str()).map(str::to_string),
                    _ => None,
                })
        });

    Some(EventKind::FileEdit {
        call_id,
        diff: Diff {
            path,
            old,
            new,
            unified,
            added_lines: added,
            removed_lines: removed,
        },
    })
}

// ---------------------------------------------------------------------------
// Small deterministic helpers
// ---------------------------------------------------------------------------

/// Build the project binding from a session-opening record's cwd / git fields.
fn project_from(value: &serde_json::Value) -> ProjectRef {
    let cwd = value
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let branch = value
        .get("gitBranch")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let sha = value
        .get("gitSha")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_default();
    let git = if branch.is_some() || !sha.is_empty() {
        Some(GitRef { sha, branch })
    } else {
        None
    };
    ProjectRef {
        cwd,
        repo_root: None,
        git,
    }
}

/// Read a top-level string field.
fn string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

/// Build a [`Usage`] from a Claude Code `usage` object.
fn usage_from(u: &serde_json::Value) -> Usage {
    let g = |k: &str| u.get(k).and_then(serde_json::Value::as_u64);
    Usage {
        input_tokens: g("input_tokens"),
        output_tokens: g("output_tokens"),
        cache_read_tokens: g("cache_read_input_tokens"),
        cache_creation_tokens: g("cache_creation_input_tokens"),
    }
}

/// Append `s` to a text accumulator, separating multiple text blocks by a single
/// newline so concatenation stays readable and deterministic.
fn push_text(acc: &mut String, s: &str) {
    if s.is_empty() {
        return;
    }
    if !acc.is_empty() {
        acc.push('\n');
    }
    acc.push_str(s);
}

/// A deterministic event id for the SessionStart synthesized from a record.
fn session_start_id(uuid: &str) -> String {
    content_id(format!("claude_code/session_start/{uuid}").as_bytes())
}

/// A deterministic, collision-free id for a secondary event derived from a
/// record's `uuid` (the primary turn keeps the bare `uuid`).
fn derived_id(uuid: &str, kind: &str, idx: usize) -> String {
    content_id(format!("claude_code/{kind}/{idx}/{uuid}").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use memscribe_core::SourceLocation;

    fn raw(s: &str) -> RawRecord {
        RawRecord::from_line(s, SourceLocation::new("session.jsonl", 0, 1))
    }

    fn parse_all(lines: &[&str]) -> Vec<CaptureEvent> {
        let adapter = ClaudeCodeAdapter;
        let mut ctx = ParseCtx::new();
        let mut out = Vec::new();
        for line in lines {
            let evs = adapter.parse(&raw(line), &mut ctx).expect("never errors");
            out.extend(evs);
        }
        out
    }

    fn tags(evs: &[CaptureEvent]) -> Vec<&'static str> {
        evs.iter().map(|e| e.kind.tag()).collect()
    }

    /// Workspace scoping: with `project_filter` set, only the workspace's own
    /// project dir (exact slug) and its sub-project dirs (`<slug>-…`) are
    /// discovered; a sibling workspace whose name merely shares the prefix
    /// (`…-MemtraceOther`) and a foreign project are excluded. Without the
    /// filter, everything is discovered (the pre-existing global behavior).
    #[test]
    fn project_filter_scopes_discovery_to_the_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let projects = tmp.path().join(".claude/projects");
        for dir in [
            "-Users-u-Desktop-Ws",      // the workspace itself
            "-Users-u-Desktop-Ws-sub",  // a sub-project inside it
            "-Users-u-Desktop-WsOther", // prefix-sharing SIBLING — must NOT match
            "-Users-u-Work-Client",     // foreign project
        ] {
            std::fs::create_dir_all(projects.join(dir)).unwrap();
            std::fs::write(projects.join(dir).join("s.jsonl"), b"{}\n").unwrap();
        }

        let scoped = DiscoverCfg {
            home: Some(tmp.path().to_path_buf()),
            project_filter: Some(PathBuf::from("/Users/u/Desktop/Ws")),
            ..Default::default()
        };
        let handles = discover_transcripts(&scoped);
        let dirs: Vec<String> = handles
            .iter()
            .map(|h| {
                h.path
                    .parent()
                    .unwrap()
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(dirs, ["-Users-u-Desktop-Ws", "-Users-u-Desktop-Ws-sub"]);

        let global = DiscoverCfg {
            home: Some(tmp.path().to_path_buf()),
            ..Default::default()
        };
        assert_eq!(
            discover_transcripts(&global).len(),
            4,
            "no filter ⇒ global walk"
        );
    }

    // --- TDD: the normalized sequence for a small dialogue --------------------

    #[test]
    fn first_user_record_yields_session_start_then_user_turn() {
        let line = r#"{"type":"user","uuid":"u1","parentUuid":null,"timestamp":"2026-06-22T10:00:00Z","sessionId":"s1","cwd":"/repo","gitBranch":"main","version":"2.0.1","message":{"role":"user","content":"Let's use Postgres instead of MySQL."}}"#;
        let evs = parse_all(&[line]);
        assert_eq!(tags(&evs), vec!["session_start", "user_turn"]);
        // Session + project were learned from the first record.
        assert_eq!(evs[1].session_id, "s1");
        match &evs[0].kind {
            EventKind::SessionStart {
                cwd,
                git,
                tool_version,
                ..
            } => {
                assert_eq!(cwd.to_str(), Some("/repo"));
                assert_eq!(git.as_ref().and_then(|g| g.branch.as_deref()), Some("main"));
                assert_eq!(tool_version.as_deref(), Some("2.0.1"));
            }
            other => panic!("expected session_start, got {other:?}"),
        }
        match &evs[1].kind {
            EventKind::UserTurn { text, .. } => {
                assert_eq!(text, "Let's use Postgres instead of MySQL.");
            }
            other => panic!("expected user_turn, got {other:?}"),
        }
    }

    #[test]
    fn assistant_with_tool_use_yields_turn_then_tool_call() {
        let session = r#"{"type":"user","uuid":"u1","parentUuid":null,"timestamp":"2026-06-22T10:00:00Z","sessionId":"s1","cwd":"/repo","gitBranch":"main","version":"2.0.1","message":{"role":"user","content":"go"}}"#;
        let asst = r#"{"type":"assistant","uuid":"a1","parentUuid":"u1","timestamp":"2026-06-22T10:00:01Z","sessionId":"s1","message":{"role":"assistant","model":"claude-opus-4-8","usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":2,"cache_creation_input_tokens":1},"content":[{"type":"text","text":"Editing now."},{"type":"tool_use","id":"call_1","name":"Edit","input":{"file_path":"/repo/a.rs"}}]}}"#;
        let evs = parse_all(&[session, asst]);
        assert_eq!(
            tags(&evs),
            vec!["session_start", "user_turn", "assistant_turn", "tool_call"]
        );
        match &evs[2].kind {
            EventKind::AssistantTurn {
                text, model, usage, ..
            } => {
                assert_eq!(text, "Editing now.");
                assert_eq!(model.as_deref(), Some("claude-opus-4-8"));
                let u = usage.as_ref().expect("usage present");
                assert_eq!(u.input_tokens, Some(10));
                assert_eq!(u.cache_read_tokens, Some(2));
                assert_eq!(u.cache_creation_tokens, Some(1));
            }
            other => panic!("expected assistant_turn, got {other:?}"),
        }
        match &evs[3].kind {
            EventKind::ToolCall { call_id, name, .. } => {
                assert_eq!(call_id, "call_1");
                assert_eq!(name, "Edit");
            }
            other => panic!("expected tool_call, got {other:?}"),
        }
        // The secondary tool_call carries a distinct, deterministic id.
        assert_ne!(evs[2].event_id, evs[3].event_id);
        assert_eq!(evs[3].parent_id.as_deref(), Some("a1"));
    }

    #[test]
    fn tool_result_record_yields_user_turn_then_tool_result() {
        let session = r#"{"type":"user","uuid":"u1","parentUuid":null,"timestamp":"2026-06-22T10:00:00Z","sessionId":"s1","cwd":"/repo","version":"2.0.1","message":{"role":"user","content":"go"}}"#;
        let res = r#"{"type":"user","uuid":"u2","parentUuid":"a1","timestamp":"2026-06-22T10:00:02Z","sessionId":"s1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call_1","content":"ok","is_error":false}]}}"#;
        let evs = parse_all(&[session, res]);
        // The session record emits session_start + user_turn; the tool_result
        // record emits its own (empty) user_turn carrier + the tool_result.
        assert_eq!(
            tags(&evs),
            vec!["session_start", "user_turn", "user_turn", "tool_result"]
        );
        let res_ev = evs.iter().find(|e| e.kind.tag() == "tool_result").unwrap();
        match &res_ev.kind {
            EventKind::ToolResult { call_id, ok, .. } => {
                assert_eq!(call_id, "call_1");
                assert!(*ok);
            }
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    // --- TDD: a decision + an edit produces UserTurn then FileEdit ------------

    #[test]
    fn decision_then_edit_yields_user_turn_then_file_edit() {
        let decision = r#"{"type":"user","uuid":"u1","parentUuid":null,"timestamp":"2026-06-22T10:00:00Z","sessionId":"s1","cwd":"/repo","gitBranch":"main","version":"2.0.1","message":{"role":"user","content":"Let's use Postgres instead of MySQL."}}"#;
        let edit = r#"{"type":"assistant","uuid":"a1","parentUuid":"u1","timestamp":"2026-06-22T10:00:01Z","sessionId":"s1","message":{"role":"assistant","model":"claude-opus-4-8","content":[{"type":"tool_use","id":"call_1","name":"Edit","input":{"file_path":"/repo/db.rs"}}]},"toolUseResult":{"filePath":"/repo/db.rs","oldString":"mysql","newString":"postgres","structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":1,"lines":["-mysql","+postgres"]}]}}"#;
        let evs = parse_all(&[decision, edit]);
        let t = tags(&evs);
        // user_turn appears (the decision), and a file_edit appears.
        assert!(t.contains(&"user_turn"), "tags: {t:?}");
        assert!(t.contains(&"file_edit"), "tags: {t:?}");
        // The user_turn precedes the file_edit.
        let ut = t.iter().position(|x| *x == "user_turn").unwrap();
        let fe = t.iter().position(|x| *x == "file_edit").unwrap();
        assert!(ut < fe, "user_turn must precede file_edit: {t:?}");

        let edit_ev = evs.iter().find(|e| e.kind.tag() == "file_edit").unwrap();
        match &edit_ev.kind {
            EventKind::FileEdit { call_id, diff } => {
                assert_eq!(call_id.as_deref(), Some("call_1"));
                assert_eq!(diff.path.to_str(), Some("/repo/db.rs"));
                assert_eq!(diff.added_lines, 1);
                assert_eq!(diff.removed_lines, 1);
                assert_eq!(diff.old.as_deref(), Some("mysql"));
                assert_eq!(diff.new.as_deref(), Some("postgres"));
                assert_eq!(diff.unified.as_deref(), Some("-mysql\n+postgres"));
            }
            other => panic!("expected file_edit, got {other:?}"),
        }
    }

    // --- TDD: tool failure → FileEdit references a failing result -------------

    #[test]
    fn failed_edit_keeps_call_id_so_segmenter_can_drop_it() {
        // The FileEdit must carry the call_id, and a sibling tool_result with
        // ok=false must exist, so the segmenter drops the episode.
        let session = r#"{"type":"user","uuid":"u1","parentUuid":null,"timestamp":"2026-06-22T10:00:00Z","sessionId":"s1","cwd":"/repo","version":"2.0.1","message":{"role":"user","content":"edit"}}"#;
        let edit = r#"{"type":"assistant","uuid":"a1","parentUuid":"u1","timestamp":"2026-06-22T10:00:01Z","sessionId":"s1","message":{"role":"assistant","content":[{"type":"tool_use","id":"call_x","name":"Edit","input":{}}]},"toolUseResult":{"filePath":"/repo/x.rs","oldString":"a","newString":"b","structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":1,"lines":["-a","+b"]}]}}"#;
        let fail = r#"{"type":"user","uuid":"u2","parentUuid":"a1","timestamp":"2026-06-22T10:00:02Z","sessionId":"s1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call_x","content":"boom","is_error":true}]}}"#;
        let evs = parse_all(&[session, edit, fail]);

        let edit_ev = evs.iter().find(|e| e.kind.tag() == "file_edit").unwrap();
        let edit_call = match &edit_ev.kind {
            EventKind::FileEdit { call_id, .. } => call_id.clone(),
            _ => unreachable!(),
        };
        assert_eq!(edit_call.as_deref(), Some("call_x"));

        let res_ev = evs.iter().find(|e| e.kind.tag() == "tool_result").unwrap();
        match &res_ev.kind {
            EventKind::ToolResult { call_id, ok, .. } => {
                assert_eq!(call_id, "call_x");
                assert!(!ok, "the failing edit's result must be ok=false");
            }
            _ => unreachable!(),
        }
    }

    // --- TDD: never panics on garbage ----------------------------------------

    #[test]
    fn garbage_input_never_panics_and_is_lossless() {
        let adapter = ClaudeCodeAdapter;
        let mut ctx = ParseCtx::new();
        // Not JSON at all.
        let e1 = adapter.parse(&raw("}{ not json"), &mut ctx).unwrap();
        assert_eq!(e1.len(), 1);
        assert_eq!(e1[0].kind.tag(), "unknown");
        // Valid JSON, unrecognized shape.
        let e2 = adapter
            .parse(&raw(r#"{"hello":"world"}"#), &mut ctx)
            .unwrap();
        assert_eq!(e2.len(), 1);
        assert_eq!(e2[0].kind.tag(), "unknown");
        // Blank line yields nothing.
        let e3 = adapter.parse(&raw("   "), &mut ctx).unwrap();
        assert!(e3.is_empty());
        // A record with a non-string/array content does not panic.
        let e4 = adapter
            .parse(
                &raw(r#"{"type":"user","uuid":"z","message":{"content":42}}"#),
                &mut ctx,
            )
            .unwrap();
        assert!(!e4.is_empty());
    }

    // --- TDD: dedup / idempotency on a repeated record -----------------------

    #[test]
    fn repeated_uuid_is_deduped_to_empty() {
        let adapter = ClaudeCodeAdapter;
        let mut ctx = ParseCtx::new();
        let line = r#"{"type":"user","uuid":"dup","parentUuid":null,"timestamp":"2026-06-22T10:00:00Z","sessionId":"s1","cwd":"/repo","version":"2.0.1","message":{"role":"user","content":"hi"}}"#;
        let first = adapter.parse(&raw(line), &mut ctx).unwrap();
        assert!(!first.is_empty());
        let second = adapter.parse(&raw(line), &mut ctx).unwrap();
        assert!(second.is_empty(), "a repeated uuid must yield nothing");
    }

    // --- summary → Unknown ----------------------------------------------------

    #[test]
    fn summary_record_is_unknown() {
        let line = r#"{"type":"summary","summary":"A recap","leafUuid":"x"}"#;
        let evs = parse_all(&[line]);
        assert_eq!(tags(&evs), vec!["unknown"]);
    }

    // --- ban turn surfaces as a UserTurn (gate runs downstream) ---------------

    #[test]
    fn ban_turn_is_a_user_turn() {
        let line = r#"{"type":"user","uuid":"b1","parentUuid":null,"timestamp":"2026-06-22T10:00:00Z","sessionId":"s1","cwd":"/repo","version":"2.0.1","message":{"role":"user","content":"We will never add a dependency on left-pad."}}"#;
        let evs = parse_all(&[line]);
        assert_eq!(tags(&evs), vec!["session_start", "user_turn"]);
        match &evs[1].kind {
            EventKind::UserTurn { text, .. } => {
                assert!(text.contains("never add a dependency"));
            }
            other => panic!("expected user_turn, got {other:?}"),
        }
    }

    // --- determinism ----------------------------------------------------------

    #[test]
    fn parsing_is_deterministic() {
        let line = r#"{"type":"user","uuid":"u1","parentUuid":null,"timestamp":"2026-06-22T10:00:00Z","sessionId":"s1","cwd":"/repo","gitBranch":"main","version":"2.0.1","message":{"role":"user","content":"Let's use Postgres."}}"#;
        let a = parse_all(&[line]);
        let b = parse_all(&[line]);
        assert_eq!(a, b);
    }

    // --- fingerprint ----------------------------------------------------------

    #[test]
    fn fingerprint_recognizes_claude_2x() {
        let adapter = ClaudeCodeAdapter;
        let v = adapter.schema_fingerprint(&raw(
            r#"{"type":"user","uuid":"u1","sessionId":"s1","version":"2.0.1","message":{"content":"hi"}}"#,
        ));
        assert_eq!(v.source, SourceKind::ClaudeCode);
        assert_eq!(v.variant, "claude_code/2.0");
        assert_eq!(v.confidence, 100);
    }

    #[test]
    fn fingerprint_unknown_for_foreign_json() {
        let adapter = ClaudeCodeAdapter;
        let v = adapter.schema_fingerprint(&raw(r#"{"foo":"bar"}"#));
        assert_eq!(v.confidence, 0);
    }

    // An edit's structuredPatch arrives on the tool_result record, so the
    // FileEdit must resolve its call_id from the `tool_result` block's
    // `tool_use_id` — this is what lets the segmenter drop a failed edit.
    #[test]
    fn file_edit_on_result_record_resolves_call_id_from_tool_result_block() {
        let session = r#"{"type":"user","uuid":"u1","parentUuid":null,"timestamp":"2026-06-22T10:00:00Z","sessionId":"s1","cwd":"/repo","version":"2.0.1","message":{"role":"user","content":"go"}}"#;
        // The structuredPatch is colocated with the tool_result block (no
        // tool_use block on this record), exactly as Claude Code writes it.
        let result = r#"{"type":"user","uuid":"u2","parentUuid":"a1","timestamp":"2026-06-22T10:00:02Z","sessionId":"s1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call_z","content":"ok","is_error":false}]},"toolUseResult":{"filePath":"/repo/z.rs","oldString":"a","newString":"b","structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":1,"lines":["-a","+b"]}]}}"#;
        let evs = parse_all(&[session, result]);
        let edit = evs.iter().find(|e| e.kind.tag() == "file_edit").unwrap();
        match &edit.kind {
            EventKind::FileEdit { call_id, .. } => {
                assert_eq!(call_id.as_deref(), Some("call_z"));
            }
            other => panic!("expected file_edit, got {other:?}"),
        }
    }

    // --- whose words a user-role record holds --------------------------------

    const OPEN: &str = r#"{"type":"user","uuid":"u1","parentUuid":null,"timestamp":"2026-06-22T10:00:00Z","sessionId":"s1","cwd":"/repo","version":"2.1.300","message":{"role":"user","content":"go"}}"#;
    const ASK: &str = r#"{"type":"assistant","uuid":"a1","parentUuid":"u1","timestamp":"2026-06-22T10:00:01Z","sessionId":"s1","message":{"role":"assistant","model":"claude-opus-5-5","content":[{"type":"tool_use","id":"call_q","name":"AskUserQuestion","input":{"questions":[{"question":"How should graceful stop be triggered on Windows?","header":"Stop","multiSelect":false,"options":[{"label":"CTRL_BREAK (Recommended)","description":"Listen for ctrl_break next to ctrl_c."},{"label":"Named event object","description":"A named kernel event."}]}]}}]}}"#;
    const ANSWERED: &str = r#"{"type":"user","uuid":"u2","parentUuid":"a1","timestamp":"2026-06-22T10:00:09Z","sessionId":"s1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call_q","content":"Your questions have been answered: \"How should graceful stop be triggered on Windows?\"=\"CTRL_BREAK (Recommended)\". You can now continue with these answers in mind."}]},"toolUseResult":{"questions":[{"question":"How should graceful stop be triggered on Windows?","header":"Stop","options":[{"label":"CTRL_BREAK (Recommended)","description":"Listen for ctrl_break next to ctrl_c."},{"label":"Named event object","description":"A named kernel event."}],"multiSelect":false}],"answers":{"How should graceful stop be triggered on Windows?":"CTRL_BREAK (Recommended)"}}}"#;

    #[test]
    fn harness_written_user_records_are_not_user_turns() {
        // A skill body and a compaction summary: user-role, flagged by the tool.
        // Both read like instructions from the human; neither is.
        let meta = r#"{"type":"user","uuid":"m1","parentUuid":"u1","isMeta":true,"timestamp":"2026-06-22T10:00:01Z","sessionId":"s1","message":{"role":"user","content":[{"type":"text","text":"Base directory for this skill: /skills/x\nYou must always run the checks and never skip the hooks."}]}}"#;
        let summary = r#"{"type":"user","uuid":"c1","parentUuid":"m1","isCompactSummary":true,"isVisibleInTranscriptOnly":true,"timestamp":"2026-06-22T10:00:02Z","sessionId":"s1","message":{"role":"user","content":"This session is being continued from a previous conversation. The user decided we will never push without approval."}}"#;
        let evs = parse_all(&[OPEN, meta, summary]);
        assert_eq!(
            tags(&evs),
            vec!["session_start", "user_turn", "unknown", "unknown"]
        );
        match (&evs[2].kind, &evs[3].kind) {
            (EventKind::Unknown { raw_type: a, raw }, EventKind::Unknown { raw_type: b, .. }) => {
                assert_eq!(a, "user_meta");
                assert_eq!(b, "user_compact_summary");
                // Lossless: the whole record is still there.
                assert_eq!(raw.get("uuid").and_then(|v| v.as_str()), Some("m1"));
            }
            other => panic!("expected two unknowns, got {other:?}"),
        }
        // The event keeps the record's own uuid, so children still resolve.
        assert_eq!(evs[2].event_id, "m1");
        assert_eq!(evs[3].parent_id.as_deref(), Some("m1"));
    }

    #[test]
    fn a_flagged_record_that_carries_a_tool_result_keeps_the_normal_path() {
        let rec = r#"{"type":"user","uuid":"m2","parentUuid":"u1","isMeta":true,"timestamp":"2026-06-22T10:00:01Z","sessionId":"s1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call_1","content":"ok"}]}}"#;
        let evs = parse_all(&[OPEN, rec]);
        assert_eq!(
            tags(&evs),
            vec!["session_start", "user_turn", "user_turn", "tool_result"]
        );
    }

    #[test]
    fn a_message_typed_while_the_agent_worked_is_a_user_turn() {
        let typed = r#"{"type":"attachment","uuid":"q1","parentUuid":"u1","timestamp":"2026-06-22T10:00:05Z","sessionId":"s1","attachment":{"type":"queued_command","prompt":"You need to use the 1.2.20 build, not 1.2.19.","commandMode":"prompt","origin":{"kind":"human"},"humanTurn":true}}"#;
        // The same record type also carries messages that are not the human's.
        let peer = r#"{"type":"attachment","uuid":"q2","parentUuid":"q1","timestamp":"2026-06-22T10:00:06Z","sessionId":"s1","attachment":{"type":"queued_command","prompt":"Another session finished the build.","commandMode":"prompt","origin":{"kind":"peer"}}}"#;
        let task = r#"{"type":"attachment","uuid":"q3","parentUuid":"q2","timestamp":"2026-06-22T10:00:07Z","sessionId":"s1","attachment":{"type":"queued_command","prompt":"<task-notification>\n<status>completed</status>\n</task-notification>","commandMode":"task-notification","origin":{"kind":"task-notification"}}}"#;
        // An older shape: no origin, `humanTurn` says the same; block content.
        let blocks = r#"{"type":"attachment","uuid":"q4","parentUuid":"q3","timestamp":"2026-06-22T10:00:08Z","sessionId":"s1","attachment":{"type":"queued_command","prompt":[{"type":"text","text":"look at this screenshot"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":""}}],"commandMode":"prompt","humanTurn":true}}"#;
        // Any other attachment stays what it was.
        let other = r#"{"type":"attachment","uuid":"q5","parentUuid":"q4","timestamp":"2026-06-22T10:00:09Z","sessionId":"s1","attachment":{"type":"goal_status","met":false}}"#;
        let evs = parse_all(&[OPEN, typed, peer, task, blocks, other]);
        assert_eq!(
            tags(&evs),
            vec![
                "session_start",
                "user_turn",
                "user_turn",
                "unknown",
                "unknown",
                "user_turn",
                "unknown"
            ]
        );
        match &evs[2].kind {
            EventKind::UserTurn { text, .. } => {
                assert_eq!(text, "You need to use the 1.2.20 build, not 1.2.19.");
            }
            other => panic!("expected user_turn, got {other:?}"),
        }
        assert_eq!(evs[2].event_id, "q1");
        match &evs[5].kind {
            EventKind::UserTurn { text, parts } => {
                assert_eq!(text, "look at this screenshot");
                assert!(matches!(parts[1], Part::Image { .. }));
            }
            other => panic!("expected user_turn, got {other:?}"),
        }
    }

    #[test]
    fn a_question_dialog_result_carries_the_answer_as_structure() {
        let evs = parse_all(&[OPEN, ASK, ANSWERED]);
        // The result record still yields its carrier turn and the tool result;
        // the answer is one more turn, with its own seq and a derived id.
        assert_eq!(
            tags(&evs),
            vec![
                "session_start",
                "user_turn",
                "assistant_turn",
                "tool_call",
                "user_turn",
                "tool_result",
                "user_turn"
            ]
        );
        match &evs[6].kind {
            EventKind::UserTurn { text, parts } => {
                assert!(
                    text.is_empty(),
                    "nothing was typed; the answer is structure"
                );
                assert_eq!(
                    parts,
                    &vec![Part::Answer {
                        question: "How should graceful stop be triggered on Windows?".to_string(),
                        options: vec![
                            "CTRL_BREAK (Recommended)".to_string(),
                            "Named event object".to_string()
                        ],
                        answers: vec!["CTRL_BREAK (Recommended)".to_string()],
                    }]
                );
            }
            other => panic!("expected user_turn, got {other:?}"),
        }
        assert_eq!(evs[6].parent_id.as_deref(), Some("u2"));
        assert!(evs[6].seq > evs[5].seq);
        // Replaying the record yields nothing new (dedup is on the record uuid).
        let again = parse_all(&[OPEN, ASK, ANSWERED, ANSWERED]);
        assert_eq!(again.len(), evs.len());
    }

    #[test]
    fn dialog_answers_keep_source_order_and_split_only_certain_multi_selects() {
        // Two questions in one dialog: a multi-select given as a list, and one
        // given as a ", "-joined string of labels. A third answer that is not
        // made of labels stays whole.
        let result = r#"{"type":"user","uuid":"u3","parentUuid":"a1","timestamp":"2026-06-22T10:00:09Z","sessionId":"s1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call_q","content":"answered"}]},"toolUseResult":{"questions":[{"question":"Which caches may I delete?","multiSelect":true,"options":[{"label":"Old builds"},{"label":"Test leftovers"},{"label":"Docker images"}]},{"question":"Which checks run?","multiSelect":true,"options":[{"label":"Unit"},{"label":"Golden"}]},{"question":"Anything else?","multiSelect":true,"options":[{"label":"No"},{"label":"Yes"}]}],"answers":{"Which caches may I delete?":["Old builds","you can also remove the game"],"Which checks run?":"Unit, Golden","Anything else?":"No, but keep the logs"}}}"#;
        let evs = parse_all(&[OPEN, result]);
        // One turn per answered question, in source order, each with its own seq.
        let answers: Vec<(&str, Vec<&str>)> = evs
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::UserTurn { parts, .. } => Some(parts),
                _ => None,
            })
            .flatten()
            .filter_map(|p| match p {
                Part::Answer {
                    question, answers, ..
                } => Some((
                    question.as_str(),
                    answers.iter().map(String::as_str).collect(),
                )),
                _ => None,
            })
            .collect();
        let mut ids: Vec<&str> = evs.iter().map(|e| e.event_id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), evs.len(), "every event id is unique");
        assert_eq!(
            answers,
            vec![
                (
                    "Which caches may I delete?",
                    vec!["Old builds", "you can also remove the game"]
                ),
                ("Which checks run?", vec!["Unit", "Golden"]),
                ("Anything else?", vec!["No, but keep the logs"]),
            ]
        );
    }

    #[test]
    fn answers_without_their_questions_are_not_taken_for_a_dialog() {
        // Some other tool whose result happens to have an `answers` field.
        let result = r#"{"type":"user","uuid":"u4","parentUuid":"a1","timestamp":"2026-06-22T10:00:09Z","sessionId":"s1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call_x","content":"ok"}]},"toolUseResult":{"answers":{"q":"a"}}}"#;
        let evs = parse_all(&[OPEN, result]);
        assert_eq!(
            tags(&evs),
            vec!["session_start", "user_turn", "user_turn", "tool_result"]
        );
        for e in &evs {
            if let EventKind::UserTurn { parts, .. } = &e.kind {
                assert!(!parts.iter().any(|p| matches!(p, Part::Answer { .. })));
            }
        }
    }

    #[test]
    fn the_humans_pick_is_the_decision_the_following_edit_binds_to() {
        use memscribe_core::{DefaultPipeline, PreparedNode};
        // The agent asks, the human picks, the agent narrates and edits. Before,
        // the only decision here was the agent's narration.
        let narrate = r#"{"type":"assistant","uuid":"a2","parentUuid":"u2","timestamp":"2026-06-22T10:00:10Z","sessionId":"s1","message":{"role":"assistant","model":"claude-opus-5-5","content":[{"type":"text","text":"Thanks."}]}}"#;
        let edit = r#"{"type":"assistant","uuid":"a3","parentUuid":"a2","timestamp":"2026-06-22T10:00:12Z","sessionId":"s1","message":{"role":"assistant","model":"claude-opus-5-5","content":[{"type":"tool_use","id":"call_e","name":"Edit","input":{"file_path":"/repo/server.rs"}}]},"toolUseResult":{"filePath":"/repo/server.rs","oldString":"ctrl_c","newString":"ctrl_c | ctrl_break","structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":1,"lines":["-ctrl_c","+ctrl_c | ctrl_break"]}]}}"#;
        let records: Vec<RawRecord> = [OPEN, ASK, ANSWERED, narrate, edit]
            .iter()
            .map(|l| raw(l))
            .collect();
        let nodes = DefaultPipeline::without_redaction().run_records(&ClaudeCodeAdapter, &records);

        let decisions: Vec<_> = nodes
            .iter()
            .filter_map(|n| match n {
                PreparedNode::Decision(d) => Some(d),
                _ => None,
            })
            .collect();
        assert_eq!(decisions.len(), 1, "nodes: {nodes:?}");
        let d = decisions[0];
        assert_eq!(
            d.epitome,
            "How should graceful stop be triggered on Windows? \u{2192} CTRL_BREAK (Recommended)"
        );
        assert_eq!(d.decided_by, None);
        assert_eq!(
            d.considered_options
                .iter()
                .filter(|o| o.chosen)
                .map(|o| o.text.as_str())
                .collect::<Vec<_>>(),
            vec!["CTRL_BREAK (Recommended)"]
        );
        // The edit is produced by the human's pick (the human-turn link); earlier
        // turns of the same stretch may ride along as context (`DerivedFrom`).
        let bindings: Vec<_> = nodes
            .iter()
            .filter_map(|n| match n {
                PreparedNode::Binding(b) if b.relation == memscribe_core::Relation::Produced => {
                    Some(b)
                }
                _ => None,
            })
            .collect();
        assert_eq!(bindings.len(), 1, "nodes: {nodes:?}");
        // The answer is its own turn, so its decision has the plain turn-keyed id
        // a consumer resolves a binding by.
        assert_eq!(bindings[0].from.as_str(), "decision:s1:6");
        assert_eq!(d.source_span, 6..7);
        assert!(bindings[0].prov.is_temporally_valid());
    }

    #[test]
    fn injected_text_seeds_nothing_and_the_typed_words_do() {
        use memscribe_core::{DefaultPipeline, PreparedNode};
        // A skill body (isMeta), a compaction summary, a reminder block in front
        // of a typed message, and a message typed mid-turn.
        let meta = r#"{"type":"user","uuid":"m1","parentUuid":"u1","isMeta":true,"timestamp":"2026-06-22T10:00:01Z","sessionId":"s1","message":{"role":"user","content":[{"type":"text","text":"You must always run the checks and never skip the hooks."}]}}"#;
        let summary = r#"{"type":"user","uuid":"c1","parentUuid":"m1","isCompactSummary":true,"timestamp":"2026-06-22T10:00:02Z","sessionId":"s1","message":{"role":"user","content":"This session is being continued from a previous conversation. We will never push without approval."}}"#;
        let wrapped = r#"{"type":"user","uuid":"u5","parentUuid":"c1","timestamp":"2026-06-22T10:00:03Z","sessionId":"s1","message":{"role":"user","content":[{"type":"text","text":"<system-reminder>\nYou must always answer in English and never edit CLAUDE.md.\n</system-reminder>"},{"type":"text","text":"We will use Postgres for the orders service."}]}}"#;
        let typed = r#"{"type":"attachment","uuid":"q1","parentUuid":"u5","timestamp":"2026-06-22T10:00:05Z","sessionId":"s1","attachment":{"type":"queued_command","prompt":"We must keep the Mac build green as well.","commandMode":"prompt","origin":{"kind":"human"},"humanTurn":true}}"#;
        let records: Vec<RawRecord> = [OPEN, meta, summary, wrapped, typed]
            .iter()
            .map(|l| raw(l))
            .collect();
        let nodes = DefaultPipeline::without_redaction().run_records(&ClaudeCodeAdapter, &records);
        let mut epitomes: Vec<&str> = nodes
            .iter()
            .filter_map(|n| match n {
                PreparedNode::Decision(d) => Some(d.epitome.as_str()),
                _ => None,
            })
            .collect();
        epitomes.sort_unstable();
        assert_eq!(
            epitomes,
            vec![
                "We must keep the Mac build green as well.",
                "We will use Postgres for the orders service."
            ]
        );
        for n in &nodes {
            if let PreparedNode::Conversation(c) = n {
                assert!(
                    !c.text.contains("CLAUDE.md"),
                    "reminder text leaked: {}",
                    c.text
                );
                assert!(
                    !c.text.contains("never push"),
                    "summary text leaked: {}",
                    c.text
                );
            }
        }
    }
}
