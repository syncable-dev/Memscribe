//! Pre-gate, device-local evidence. Feed only records approved for one workspace.
//! CaptureEvent and PreparedNode remain unchanged. No text is copied to either stream.
mod codex;
mod native;

pub use codex::CodexCheckpoints;
use memscribe_core::{
    content_id, usage::*, CaptureEvent, EventKind, ParseCtx, RawRecord, SourceKind,
    TranscriptAdapter,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Default)]
pub struct UsageCapture {
    pub observations: Vec<UsageObservation>,
    pub boundaries: Vec<Boundary>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Boundary {
    pub session_id: String,
    pub sequence: u64,
    pub kind: &'static str,
    pub call_id: Option<String>,
    /// Allowlisted action class, never the command, arguments or result text.
    pub action: &'static str,
    pub status: &'static str,
    #[serde(skip)]
    pub message_id: Option<String>,
}

fn action(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "read" | "read_file" | "readfile" => "read",
        "edit" | "write" | "multiedit" | "write_file" | "apply_patch" | "replace" => "edit",
        "grep" | "glob" | "search" | "websearch" | "web_search" => "search",
        "bash" | "shell" | "powershell" | "exec_command" | "run_command" => "command",
        "agent" | "task" | "spawn_agent" => "delegate",
        _ => "tool",
    }
}

fn id(value: &str) -> String {
    if (1..=192).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@+~-".contains(&b))
    {
        value.to_owned()
    } else {
        content_id(value.as_bytes())
    }
}

fn field(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().filter(|s| !s.is_empty()).map(id)
}

fn effort(value: &Value) -> Option<String> {
    match value.as_str()? {
        level @ ("none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max") => {
            Some(level.into())
        }
        _ => None,
    }
}

fn flag(row: &mut UsageObservation, reason: CoverageReason) {
    if row.raw != TokenCounters::default() {
        row.coverage = Coverage::Partial;
    }
    row.reason = Some(reason);
}

fn project(
    event: &CaptureEvent,
    scope: &UsageContext,
    model: Option<String>,
    counts: TokenCounters,
    basis: InputBasis,
) -> Result<UsageObservation, UsageError> {
    if counts.normalize(basis).is_err() {
        let mut row = UsageObservation::from_counters(
            event,
            scope.clone(),
            model,
            TokenCounters::default(),
            basis,
        )?;
        flag(&mut row, CoverageReason::Conflict);
        return Ok(row);
    }
    UsageObservation::from_counters(event, scope.clone(), model, counts, basis)
}

#[cfg(any(
    feature = "zed",
    feature = "cursor",
    feature = "opencode",
    feature = "vscode"
))]
pub(crate) use native::numeric_fields;

/// Parse an approved transcript (or an incremental slice). Save the returned
/// checkpoints only after successfully consuming the rows. For Codex, a
/// transcript tail is always a resume unless a new thread is established.
pub fn capture_usage(
    adapter: &dyn TranscriptAdapter,
    records: &[RawRecord],
    scope: &UsageContext,
    checkpoints: &mut CodexCheckpoints,
    resumed: bool,
) -> Result<UsageCapture, UsageError> {
    let source = adapter.source_kind();
    let mut ctx = ParseCtx::new();
    let mut out = UsageCapture::default();
    let mut codex = codex::Reader::new(checkpoints, scope, resumed);
    let mut sessions = HashSet::new();
    let mut seen = HashMap::<(String, String), usize>::new();
    let mut requests = HashMap::<(String, String), usize>::new();
    let mut calls = HashSet::new();
    let mut tool_indices = HashMap::<(String, String), usize>::new();
    let mut codex_fallback = None;
    let mut has_snapshot = false;
    let mut copilot_selection = None;
    for raw in records {
        let Ok(value) = serde_json::from_slice::<Value>(&raw.bytes) else {
            continue;
        };
        if source == SourceKind::Copilot && value["agentId"].is_null() {
            let data = &value["data"];
            let model = match value["type"].as_str() {
                Some("session.start") => {
                    ctx.session_id = field(data, "sessionId");
                    Some(field(data, "selectedModel"))
                }
                Some("session.model_change") => Some(field(data, "newModel")),
                _ => None,
            };
            if let Some(model) = model {
                copilot_selection = ctx
                    .session_id
                    .clone()
                    .zip(model)
                    .map(|(session, model)| (session, model, effort(&data["reasoningEffort"])));
            }
        }
        if source == SourceKind::Codex && value["method"] == "model/rerouted" {
            codex.rerouted(&value["params"]);
            continue;
        }
        let Ok(events) = adapter.parse(raw, &mut ctx) else {
            continue;
        };
        let Some(first) = events.first() else {
            continue;
        };
        let session = field(&value, "sessionId").unwrap_or_else(|| id(&first.session_id));
        for event in &events {
            let (call_id, action) = match &event.kind {
                EventKind::ToolCall { call_id, name, .. } if !call_id.is_empty() => {
                    (Some(id(call_id)), action(name))
                }
                EventKind::ToolResult { call_id, ok, .. } => {
                    if let Some(&i) = tool_indices.get(&(session.clone(), id(call_id))) {
                        let step = &mut out.boundaries[i];
                        let status = if *ok { "completed" } else { "failed" };
                        step.status = if step.status == "unknown" || step.status == status {
                            status
                        } else {
                            "conflict"
                        };
                    }
                    continue;
                }
                EventKind::Compaction { .. } => (None, "compaction"),
                _ => continue,
            };
            let key = call_id.clone().unwrap_or_else(|| event.event_id.clone());
            if calls.insert((session.clone(), key)) {
                if let Some(call) = &call_id {
                    tool_indices.insert((session.clone(), call.clone()), out.boundaries.len());
                }
                out.boundaries.push(Boundary {
                    session_id: session.clone(),
                    sequence: event.seq,
                    kind: event.kind.tag(),
                    action,
                    status: if call_id.is_some() {
                        "unknown"
                    } else {
                        "completed"
                    },
                    message_id: field(&value["message"], "id"),
                    call_id,
                });
            }
        }
        let compaction = value["subtype"] == "compact_boundary"
            || value["payload"]["type"] == "context_compacted"
            || value["type"] == "compacted";
        if compaction
            && !events
                .iter()
                .any(|e| matches!(e.kind, EventKind::Compaction { .. }))
            && calls.insert((session.clone(), first.event_id.clone()))
        {
            out.boundaries.push(Boundary {
                session_id: session.clone(),
                sequence: first.seq,
                kind: "compaction",
                call_id: None,
                action: "compaction",
                status: "completed",
                message_id: None,
            });
        }
        if source == SourceKind::Codex {
            has_snapshot |= value["method"] == "thread/tokenUsage/updated"
                || value["payload"]["type"] == "token_count";
            if !has_snapshot && codex_fallback.is_none() {
                codex_fallback = UsageObservation::from_capture(first, scope.clone())?;
            }
            if let Some(row) = codex.read(first, &value)? {
                row.validate()?;
                out.observations.push(row);
            }
            continue;
        }
        let rows = native::read(&events, &value, scope)?;
        for mut row in rows {
            if let Some(sid) = field(&value, "sessionId") {
                row.session_id = sid.clone();
                row.segment_id = sid;
            }
            if row.scope == UsageScope::Session {
                sessions.insert(row.session_id.clone());
            }
            // A shutdown aggregate can span model and effort changes. Only
            // the active root request inherits its matching session setting.
            if source == SourceKind::Copilot
                && value["type"] == "assistant.usage"
                && value["agentId"].is_null()
            {
                if let Some((sid, model, level)) = &copilot_selection {
                    if sid == &row.session_id {
                        row.requested_model = Some(model.clone());
                        if row.resolved_model.as_ref() == Some(model) {
                            row.effort.clone_from(level);
                        }
                    }
                }
            }
            if row.session_id == "unknown" {
                flag(&mut row, CoverageReason::AmbiguousScope);
            }
            row.validate()?;
            // Claude emits the same generation across several blocks, even
            // with different UUIDs. Tools are retained independently above.
            let key = (row.session_id.clone(), row.interval_id.clone());
            let request = row
                .request_id
                .as_ref()
                .filter(|_| source == SourceKind::ClaudeCode)
                .map(|r| (row.session_id.clone(), r.clone()));
            let index = seen
                .get(&key)
                .copied()
                .or_else(|| request.as_ref().and_then(|k| requests.get(k).copied()));
            if let Some(k) = request {
                requests.insert(k, index.unwrap_or(out.observations.len()));
            }
            if let Some(index) = index {
                seen.insert(key, index);
                let prior = &mut out.observations[index];
                if row.mode == CounterMode::Cumulative && row.observed_at_ms >= prior.observed_at_ms
                {
                    *prior = row;
                    continue;
                }
                // The same Claude request can gain its thinking breakdown on
                // the last update. Only fill a missing subset when the rest
                // of both records agrees. Conflicting counts remain conflicts.
                if source == SourceKind::ClaudeCode && prior.resolved_model == row.resolved_model {
                    let mut before = prior.raw;
                    let mut after = row.raw;
                    let previous = before.reasoning_output_tokens.take();
                    let current = after.reasoning_output_tokens.take();
                    if before == after && (previous.is_none() || current.is_none()) {
                        let thinking = previous.or(current);
                        prior.raw.reasoning_output_tokens = thinking;
                        prior.tokens.reasoning_output_tokens = thinking;
                        row.raw.reasoning_output_tokens = thinking;
                    }
                }
                if prior.raw == row.raw && prior.resolved_model == row.resolved_model {
                    prior.message_id = prior.message_id.take().or(row.message_id);
                    prior.request_id = prior.request_id.take().or(row.request_id);
                    prior.outcome = row.outcome.or(prior.outcome);
                    continue;
                }
                if prior.coverage == Coverage::Unavailable {
                    *prior = row;
                } else if row.coverage != Coverage::Unavailable {
                    flag(prior, CoverageReason::Conflict);
                    prior.finality = Finality::Provisional;
                }
            } else {
                seen.insert(key, out.observations.len());
                out.observations.push(row);
            }
        }
    }
    if !has_snapshot {
        out.observations.extend(codex_fallback);
    }
    // A session snapshot covers its individual message events, regardless
    // of whether the source stores the summary at the beginning or end.
    out.observations
        .retain(|row| row.scope == UsageScope::Session || !sessions.contains(&row.session_id));
    Ok(out)
}
