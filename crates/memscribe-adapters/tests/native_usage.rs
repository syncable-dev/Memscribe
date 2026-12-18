#![cfg(all(
    feature = "codex",
    feature = "claude_code",
    feature = "otel",
    feature = "gemini",
    feature = "cursor",
    feature = "zed",
    feature = "windsurf",
    feature = "vscode",
    feature = "copilot",
    feature = "opencode",
    feature = "hermes"
))]
use memscribe_adapters::{
    adapter_for,
    usage::{capture_usage, CodexCheckpoints, UsageCapture},
};
use memscribe_core::{usage::*, RawRecord, SourceKind, SourceLocation};
use serde_json::{json, Value};

fn capture(
    kind: SourceKind,
    values: &[Value],
    checkpoints: &mut CodexCheckpoints,
    resumed: bool,
) -> UsageCapture {
    let records = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            RawRecord::from_line(
                &v.to_string(),
                SourceLocation::new("fixture.jsonl", i as u64, i as u64 + 1),
            )
        })
        .collect::<Vec<_>>();
    let scope = UsageContext {
        workspace_id: "scope".into(),
        ..Default::default()
    };
    let result = capture_usage(
        adapter_for(kind).unwrap().as_ref(),
        &records,
        &scope,
        checkpoints,
        resumed,
    )
    .unwrap();
    for row in &result.observations {
        let wire = serde_json::to_string(row).unwrap();
        assert_eq!(&UsageObservation::decode(&wire).unwrap(), row);
        assert!(!wire.contains("PRIVATE"));
    }
    result
}
fn read(kind: SourceKind, values: &[Value]) -> Vec<UsageObservation> {
    capture(kind, values, &mut Default::default(), false).observations
}
#[test]
fn tool_updates_pair_by_session_and_call_without_copying_arguments() {
    let rows = [
        json!({"type":"assistant","uuid":"one","sessionId":"s","message":{"id":"m1","role":"assistant","model":"sonnet","content":[{"type":"tool_use","id":"a","name":"Bash","input":{"command":"PRIVATE"}}]}}),
        json!({"type":"assistant","uuid":"two","sessionId":"s","message":{"id":"m1","role":"assistant","model":"sonnet","content":[{"type":"tool_use","id":"a","name":"Bash","input":{"command":"PRIVATE"}}]}}),
        json!({"type":"user","uuid":"three","sessionId":"s","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"a","is_error":true,"content":"PRIVATE"}]}}),
    ];
    let result = capture(
        SourceKind::ClaudeCode,
        &rows,
        &mut Default::default(),
        false,
    );
    assert_eq!(result.boundaries.len(), 1);
    assert_eq!(result.boundaries[0].status, "failed");
    assert_eq!(result.boundaries[0].action, "command");
    assert!(!serde_json::to_string(&result.boundaries)
        .unwrap()
        .contains("PRIVATE"));
}

#[test]
fn claude_transcript_links_are_not_child_runs() {
    let mut root = json!({
        "type":"assistant","uuid":"response","sessionId":"s","requestId":"req",
        "timestamp":"2026-12-15T12:00:00Z","parentUuid":"attachment","isSidechain":false,
        "message":{"role":"assistant","id":"msg","model":"sonnet","stop_reason":"end_turn",
            "content":[{"type":"text","text":"PRIVATE"}],
            "usage":{"input_tokens":2,"output_tokens":11,"cache_read_input_tokens":0,
                "cache_creation_input_tokens":648,
                "cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":648},
                "output_tokens_details":{"thinking_tokens":0}}}
    });
    let one = |v: &Value| {
        let rows = read(SourceKind::ClaudeCode, std::slice::from_ref(v));
        assert_eq!(rows.len(), 1);
        rows.into_iter().next().unwrap()
    };
    let row = one(&root);
    assert_eq!(row.parent_id, None);
    assert_eq!(row.run_id, None);
    assert_eq!(row.coverage, Coverage::Complete);
    assert_eq!(row.tokens.total_tokens, Some(661));
    assert_eq!(row.tokens.cache_write1h_tokens, Some(648));
    assert_eq!(row.message_id.as_deref(), Some("msg"));

    // Missing or ambiguous sidechain evidence must never promote a child.
    for (field, value) in [
        ("isSidechain", json!(true)),
        ("isSidechain", Value::Null),
        ("agentId", json!("child")),
        ("parent_tool_use_id", json!("tool")),
        ("parentToolUseId", json!("tool")),
    ] {
        let mut v = root.clone();
        v[field] = value;
        assert!(one(&v).parent_id.is_some(), "{field}");
    }
    root["parentUuid"] = Value::Null;
    root["isSidechain"] = json!(true);
    assert_eq!(one(&root).reason, Some(CoverageReason::AmbiguousScope));
    root["agentId"] = json!("child");
    assert_eq!(one(&root).run_id.as_deref(), Some("child"));
}

#[test]
fn claude_thinking_is_an_output_subset_even_when_explicitly_zero() {
    let mut message: Value = serde_json::from_str(
        include_str!("fixtures/claude-usage.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let usage = &mut message["message"]["usage"];
    usage
        .as_object_mut()
        .unwrap()
        .remove("reasoning_output_tokens");
    let initial = message.clone();
    message["uuid"] = json!("final-block");
    let mut again = initial.clone();
    again["uuid"] = json!("following-block");
    for thinking in [388, 0] {
        message["message"]["usage"]["output_tokens_details"] = json!({"thinking_tokens":thinking});
        let rows = read(
            SourceKind::ClaudeCode,
            &[initial.clone(), message.clone(), again.clone()],
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].coverage, Coverage::Complete);
        assert_eq!(rows[0].tokens.reasoning_output_tokens, Some(thinking));
        assert_eq!(rows[0].tokens.output_tokens, Some(3042));
        assert_eq!(rows[0].tokens.total_tokens, Some(118232));
    }
}

#[test]
fn parallel_tools_and_resume_without_edits() {
    let input = include_str!("fixtures/claude-usage.jsonl")
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect::<Vec<_>>();
    let result = capture(
        SourceKind::ClaudeCode,
        &input,
        &mut Default::default(),
        true,
    );
    let rows = result.observations;
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].tokens.input_tokens, Some(115190));
    assert_eq!(rows[0].tokens.total_tokens, Some(118232));
    assert_eq!(rows[0].tokens.cache_write1h_tokens, Some(26963));
    assert_eq!(rows[0].tokens.reasoning_output_tokens, Some(388));
    assert_eq!(rows[0].message_id.as_deref(), Some("m1"));
    assert_eq!(rows[0].request_id.as_deref(), Some("req1"));
    assert_eq!(rows[0].coverage, Coverage::Complete);
    assert_eq!(rows[1].reason, Some(CoverageReason::MissingCounters));
    assert_eq!(rows[1].resolved_model.as_deref(), Some("opus"));
    assert_eq!(rows[2].outcome, Some(Outcome::Failed));
    assert_eq!(rows[2].coverage, Coverage::Unavailable);
    assert_eq!(rows[3].reason, Some(CoverageReason::AmbiguousScope));
    assert_eq!(result.boundaries.len(), 3);
    assert!(!serde_json::to_string(&result.boundaries)
        .unwrap()
        .contains("PRIVATE"));
    let twice = [rows.clone(), read(SourceKind::ClaudeCode, &input)].concat();
    assert_eq!(select_usage(&twice).unwrap().len(), 4);
}

fn snapshot(ts: u64, n: u64, last: u64) -> Value {
    json!({"timestamp":ts,"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":n,"input_tokens":n/2,"output_tokens":n/2,"cached_input_tokens":n/4,"reasoning_output_tokens":n/4},"last_token_usage":{"total_tokens":last}}}})
}
fn meta() -> Value {
    json!({"type":"session_meta","payload":{"id":"t","cli_version":"0.177.1"}})
}
#[test]
fn repeated_claude_request_with_a_missing_message_id_still_counts_once() {
    let mut block: Value = serde_json::from_str(
        include_str!("fixtures/claude-usage.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let first = block.clone();
    block["uuid"] = json!("another");
    block["message"]["id"] = Value::Null;
    let rows = read(SourceKind::ClaudeCode, &[first, block]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].tokens.total_tokens, Some(118232));
}

#[test]
fn codex_resume_replay_and_reset() {
    let mut cp = CodexCheckpoints::default();
    let first = capture(
        SourceKind::Codex,
        &[meta(), snapshot(100, 100, 100)],
        &mut cp,
        true,
    );
    assert_eq!(
        first.observations[0].reason,
        Some(CoverageReason::MissingBaseline)
    );
    assert_eq!(first.observations[0].finality, Finality::Provisional);
    let mut restored = serde_json::from_str(&serde_json::to_string(&cp).unwrap()).unwrap();
    let values = [
        meta(),
        snapshot(100, 100, 100),
        json!({"type":"turn_context","payload":{"turn_id":"tu","model":"gpt-5","effort":"high"}}),
        json!({"type":"event_msg","payload":{"type":"context_compacted"}}),
        snapshot(102, 140, 40),
        snapshot(103, 140, 40),
        snapshot(101, 125, 25),
    ];
    let result = capture(SourceKind::Codex, &values, &mut restored, true);
    assert_eq!(result.boundaries.len(), 1);
    let rows = result.observations;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].tokens.total_tokens, Some(40));
    assert_eq!(rows[0].tokens.cached_input_tokens, Some(10));
    assert_eq!(rows[0].tokens.reasoning_output_tokens, Some(10));
    assert_eq!(rows[0].resolved_model.as_deref(), Some("gpt-5"));
    assert_eq!(rows[0].effort.as_deref(), Some("high"));
    assert!(rows[0].source.adapter_version.ends_with("0.177.1"));
    assert!(capture(SourceKind::Codex, &values, &mut restored, true)
        .observations
        .is_empty());
    let reset = capture(
        SourceKind::Codex,
        &[meta(), snapshot(104, 10, 10), snapshot(105, 20, 10)],
        &mut restored,
        true,
    )
    .observations;
    assert_eq!(reset[0].reason, Some(CoverageReason::MissingBaseline));
    assert_ne!(reset[0].segment_id, "t");
    assert_eq!(reset[1].tokens.total_tokens, Some(10));
}
#[test]
fn codex_sdk_and_rollout_share_a_baseline() {
    let rows = read(
        SourceKind::Codex,
        &[
            meta(),
            snapshot(100, 100, 100),
            json!({"type":"turn_context","payload":{"turn_id":"tu","model":"prior","effort":"high"}}),
            json!({"method":"model/rerouted","params":{"threadId":"t","turnId":"tu","fromModel":"prior","toModel":"next"}}),
            json!({"method":"thread/tokenUsage/updated","params":{"threadId":"t","turnId":"tu","tokenUsage":{"total":{"totalTokens":140},"last":{"totalTokens":40}}}}),
            json!({"type":"turn_context","payload":{"model":"rerouted"}}),
            snapshot(103, 160, 1),
            json!({"method":"thread/tokenUsage/updated","params":{"threadId":"child","turnId":"c","tokenUsage":{"total":{"totalTokens":90}}}}),
        ],
    );
    assert_eq!(rows[1].tokens.total_tokens, Some(40));
    assert_eq!(rows[1].resolved_model.as_deref(), Some("next"));
    assert_eq!(rows[1].effort, None);
    assert_eq!(rows[3].resolved_model, None);
    assert_eq!(rows[1].reason, Some(CoverageReason::MissingCounters));
    assert_eq!(rows[2].reason, Some(CoverageReason::MixedModels));
    assert_eq!(rows[3].reason, Some(CoverageReason::AmbiguousScope));
}
#[test]
fn other_harnesses_keep_explicit_evidence_and_gaps() {
    use SourceKind::*;
    for (kind, extra, total) in [
        (
            Gemini,
            json!({"type":"gemini","tokens":{"input":10,"output":2,"thoughts":3,"tool":1,"cached":4,"total":16}}),
            Some(16),
        ),
        (
            OpenCode,
            json!({"tokens":{"input":10,"output":2,"reasoning":3,"cache":{"read":4,"write":1},"total":20}}),
            Some(20),
        ),
        (
            Cursor,
            json!({"usage":{"input_tokens":10,"output_tokens":2}}),
            Some(12),
        ),
        (Copilot, json!({"usage":{"input":10,"output":2}}), Some(12)),
        (VsCode, json!({"usage":{"input":10,"output":2}}), Some(12)),
        (Windsurf, json!({"usage":{"input":10,"output":2}}), Some(12)),
        (
            Hermes,
            json!({"kind":"session_start","usage":{"input_tokens":10,"output_tokens":2,"cache_read_tokens":1}}),
            None,
        ),
        (
            Zed,
            json!({"kind":"session_start","cumulative_token_usage":{"input_tokens":10,"output_tokens":2,"cache_read_input_tokens":1,"cache_creation_input_tokens":2}}),
            Some(15),
        ),
        (
            Otel,
            json!({"gen_ai.operation.name":"chat","gen_ai.usage.input_tokens":10,"gen_ai.usage.output_tokens":2,"gen_ai.conversation.id":"s","spanId":"span","gen_ai.output.messages":[{"role":"assistant","content":"PRIVATE"},{"role":"assistant","content":"PRIVATE"}]}),
            Some(12),
        ),
    ] {
        let mut v = json!({"id":"a","sessionId":"s","role":"assistant","text":"PRIVATE","content":"PRIVATE"});
        let mut missing = v.clone();
        if kind == Otel {
            missing["gen_ai.operation.name"] = json!("chat");
        }
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let rows = read(kind, &[v]);
        assert_eq!(rows.len(), 1, "{kind}");
        assert_eq!(rows[0].tokens.total_tokens, total, "{kind}");
        assert_eq!(
            rows[0].raw.input_tokens,
            Some(if kind == Gemini { 11 } else { 10 }),
            "{kind}"
        );
        let gaps = read(kind, &[missing]);
        assert_eq!(gaps.len(), 1, "{kind}");
        assert_eq!(gaps[0].coverage, Coverage::Unavailable, "{kind}");
    }
}
#[test]
fn vscode_debug_log_counts_request_spans_only() {
    let span = json!({"ts":1773200231010_u64,"type":"llm_request","sid":"s","spanId":"req","parentSpanId":"a","attrs":{"model":"m","inputTokens":25,"outputTokens":6,"userRequest":"PRIVATE","maxTokens":32000}});
    let rows = read(
        SourceKind::VsCode,
        &[
            span.clone(),
            span,
            json!({"type":"agent_response","sid":"s","attrs":{"outputTokens":6}}),
        ],
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].tokens.total_tokens, Some(31));
    assert_eq!(rows[0].request_id.as_deref(), Some("req"));
    assert_eq!(rows[0].observed_at_ms, 1773200231010);
}

#[test]
fn native_cli_results_and_copilot_shutdown_replace_overlapping_turns() {
    let rows = read(
        SourceKind::Copilot,
        &[
            json!({"type":"session.start","data":{"sessionId":"sid"}}),
            json!({"type":"assistant.usage","id":"msg","data":{"model":"a","inputTokens":3,"outputTokens":2}}),
            json!({"type":"session.shutdown","data":{"modelMetrics":{"a":{"usage":{"inputTokens":3,"outputTokens":2,"cacheReadTokens":2}}}}}),
            json!({"type":"session.shutdown","data":{"modelMetrics":{"a":{"usage":{"inputTokens":8,"outputTokens":2,"cacheReadTokens":5}},"b":{"usage":{"inputTokens":1,"outputTokens":2}}}}}),
        ],
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].session_id, "sid");
    assert_eq!(rows[0].tokens.total_tokens, Some(10));
    assert_eq!(rows[0].tokens.cached_input_tokens, Some(5));
    assert_eq!(rows[1].tokens.total_tokens, Some(3));
    let rows = read(
        SourceKind::Cursor,
        &[
            json!({"type":"result","session_id":"cli","usage":{"inputTokens":7,"cacheReadTokens":147695,"cacheWriteTokens":39331,"outputTokens":10}}),
        ],
    );
    assert_eq!(rows[0].session_id, "cli");
    assert_eq!(rows[0].tokens.input_tokens, Some(187033));
}

#[test]
fn copilot_effort_belongs_to_the_selected_model_and_request_only() {
    let rows = read(
        SourceKind::Copilot,
        &[
            json!({"type":"session.start","data":{"sessionId":"sid","selectedModel":"a","reasoningEffort":"high"}}),
            json!({"type":"assistant.usage","id":"one","data":{"model":"a","inputTokens":3,"outputTokens":2}}),
            json!({"type":"session.model_change","data":{"newModel":"b","reasoningEffort":"max"}}),
            json!({"type":"assistant.usage","id":"two","data":{"model":"b","inputTokens":4,"outputTokens":2}}),
            json!({"type":"assistant.usage","id":"three","data":{"model":"c","inputTokens":7,"outputTokens":2}}),
        ],
    );
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].effort.as_deref(), Some("high"));
    assert_eq!(rows[1].effort.as_deref(), Some("max"));
    assert_eq!(rows[2].requested_model.as_deref(), Some("b"));
    assert_eq!(rows[2].resolved_model.as_deref(), Some("c"));
    assert!(rows[2].effort.is_none());
}

#[test]
fn copilot_live_and_otlp_without_content() {
    let rows = read(
        SourceKind::Copilot,
        &[
            json!({"id":"x","type":"assistant.usage","sessionId":"s","data":{"model":"m","inputTokens":4,"outputTokens":6,"cost":2}}),
        ],
    );
    assert_eq!(rows[0].tokens.total_tokens, Some(10));
    assert!(rows[0].reported_fee.is_none());
    let rows = read(
        SourceKind::Otel,
        &[
            json!({"spanId":"foo","attributes":[{"key":"gen_ai.operation.name","value":{"stringValue":"chat"}},{"key":"gen_ai.usage.input_tokens","value":{"intValue":"42"}}]}),
        ],
    );
    assert_eq!(rows[0].tokens.input_tokens, Some(42));
}
