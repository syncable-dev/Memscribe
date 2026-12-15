use super::*;

fn count(v: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| v.get(k)?.as_u64())
}

pub(super) fn counters(v: &Value) -> TokenCounters {
    TokenCounters {
        input_tokens: count(
            v,
            &[
                "input_tokens",
                "inputTokens",
                "input",
                "promptTokens",
                "prompt",
            ],
        ),
        output_tokens: count(
            v,
            &[
                "output_tokens",
                "outputTokens",
                "output",
                "completionTokens",
                "completion",
            ],
        ),
        cached_input_tokens: count(
            v,
            &[
                "cache_read_input_tokens",
                "cached_input_tokens",
                "cachedInputTokens",
                "cache_read_tokens",
                "cacheReadTokens",
                "cacheRead",
                "cached",
                "cachedContentTokens",
            ],
        )
        .or_else(|| v["cache"]["read"].as_u64()),
        cache_creation_input_tokens: count(
            v,
            &[
                "cache_creation_input_tokens",
                "cache_write_input_tokens",
                "cacheWriteInputTokens",
                "cache_write_tokens",
                "cacheWriteTokens",
                "cacheCreation",
                "cacheWrite",
            ],
        )
        .or_else(|| v["cache"]["write"].as_u64()),
        cache_write5m_tokens: v["cache_creation"]["ephemeral_5m_input_tokens"].as_u64(),
        cache_write1h_tokens: v["cache_creation"]["ephemeral_1h_input_tokens"].as_u64(),
        reasoning_output_tokens: count(
            v,
            &[
                "reasoning_output_tokens",
                "reasoningOutputTokens",
                "reasoning_tokens",
                "reasoningTokens",
                "reasoning",
                "thoughts",
            ],
        ),
        total_tokens: count(v, &["total_tokens", "totalTokens", "total"]),
    }
}

/// Copy only supported numeric fields out of opaque native-store blobs.
#[cfg(any(
    feature = "zed",
    feature = "cursor",
    feature = "opencode",
    feature = "vscode"
))]
pub(crate) fn numeric_fields(v: &Value) -> Option<Value> {
    let c = counters(v);
    if c == TokenCounters::default() {
        return None;
    }
    let mut result = serde_json::json!({});
    for (name, value) in [
        ("input", c.input_tokens),
        ("output", c.output_tokens),
        ("cached", c.cached_input_tokens),
        ("cacheWrite", c.cache_creation_input_tokens),
        ("reasoning", c.reasoning_output_tokens),
        ("total", c.total_tokens),
    ] {
        if let Some(n) = value {
            result[name] = Value::from(n);
        }
    }
    Some(result)
}

fn claude(
    event: &CaptureEvent,
    scope: &UsageContext,
    v: &Value,
) -> Result<UsageObservation, UsageError> {
    let msg = &v["message"];
    let mut raw = counters(&msg["usage"]);
    // Anthropic reports the reasoning subset on the final message update.
    // output_tokens already includes it. Preserve an explicit zero.
    if let Some(thinking) = msg["usage"]["output_tokens_details"]["thinking_tokens"].as_u64() {
        raw.reasoning_output_tokens = Some(thinking);
    }
    if raw.cache_creation_input_tokens.is_none() {
        raw.cache_creation_input_tokens = raw
            .cache_write5m_tokens
            .zip(raw.cache_write1h_tokens)
            .and_then(|(a, b)| a.checked_add(b));
    }
    let mut row = project(
        event,
        scope,
        field(msg, "model").or_else(|| field(v, "model")),
        raw,
        InputBasis::Fresh,
    )?;
    row.message_id = field(msg, "id");
    row.request_id = field(v, "requestId").or_else(|| field(v, "request_id"));
    row.scope = UsageScope::Request;
    row.run_id = field(v, "agentId");
    // CaptureEvent.parent_id is the preceding transcript UUID, even on a
    // normal main-thread reply. Usage matching reserves parent_id for nested
    // work. Only clear the transcript link when the source confirms a root.
    let parent_tool = !v["parent_tool_use_id"].is_null() || !v["parentToolUseId"].is_null();
    if v["isSidechain"] == false && v["agentId"].is_null() && !parent_tool {
        row.parent_id = None;
    } else if (v["isSidechain"] == true || parent_tool || !v["agentId"].is_null())
        && row.run_id.is_none()
        && row.parent_id.is_none()
    {
        flag(&mut row, CoverageReason::AmbiguousScope);
    }
    row.outcome =
        if v["isApiErrorMessage"] == true || v["is_error"] == true || msg["stop_reason"] == "error"
        {
            Some(Outcome::Failed)
        } else if msg["stop_reason"].is_string() {
            Some(Outcome::Completed)
        } else {
            None
        };
    if let Some(key) = row.message_id.as_ref().or(row.request_id.as_ref()) {
        row.interval_id = key.clone();
        row.event_id = key.clone();
    } else if row.coverage != Coverage::Unavailable {
        flag(&mut row, CoverageReason::AmbiguousScope);
    }
    if row.coverage == Coverage::Complete
        && raw.cache_creation_input_tokens.unwrap_or_default()
            > raw
                .cache_write5m_tokens
                .unwrap_or_default()
                .saturating_add(raw.cache_write1h_tokens.unwrap_or_default())
    {
        flag(&mut row, CoverageReason::MissingCounters);
    }
    Ok(row)
}

#[cfg(feature = "otel")]
fn otel(
    event: &CaptureEvent,
    scope: &UsageContext,
    v: &Value,
) -> Result<Vec<UsageObservation>, UsageError> {
    let a = crate::otel::Attrs::from_record(v);
    if !matches!(
        a.str("gen_ai.operation.name"),
        Some("chat" | "generate_content" | "text_completion" | "embeddings") | None
    ) {
        return Ok(vec![]);
    }
    let raw = TokenCounters {
        input_tokens: a.u64("gen_ai.usage.input_tokens"),
        output_tokens: a.u64("gen_ai.usage.output_tokens"),
        cached_input_tokens: a
            .u64("gen_ai.usage.cache_read.input_tokens")
            .or_else(|| a.u64("gen_ai.usage.cache_read_tokens")),
        cache_creation_input_tokens: a.u64("gen_ai.usage.cache_creation.input_tokens"),
        reasoning_output_tokens: a.u64("gen_ai.usage.reasoning.output_tokens"),
        ..Default::default()
    };
    if raw == TokenCounters::default() && a.str("gen_ai.operation.name").is_none() {
        return Ok(vec![]);
    }
    let mut row = project(
        event,
        scope,
        a.str("gen_ai.response.model").map(id),
        raw,
        InputBasis::Inclusive,
    )?;
    row.requested_model = a.str("gen_ai.request.model").map(id);
    row.source.provider = a.str("gen_ai.provider.name").map(id);
    row.scope = UsageScope::Request;
    if let Some(session) = a.str("gen_ai.conversation.id") {
        row.session_id = id(session);
        row.segment_id = id(session);
    }
    row.request_id = a
        .str("gen_ai.response.id")
        .map(id)
        .or_else(|| field(v, "spanId"))
        .or_else(|| field(v, "span_id"));
    if let Some(key) = &row.request_id {
        row.event_id = key.clone();
        row.interval_id = key.clone();
    } else if row.coverage != Coverage::Unavailable {
        flag(&mut row, CoverageReason::AmbiguousScope);
    }
    Ok(vec![row])
}

pub(super) fn read(
    events: &[CaptureEvent],
    v: &Value,
    scope: &UsageContext,
) -> Result<Vec<UsageObservation>, UsageError> {
    let event = &events[0];
    match event.source {
        #[cfg(feature = "otel")]
        SourceKind::Otel => return otel(event, scope, v),
        SourceKind::VsCode if v["type"] == "llm_request" => {
            // Copilot Chat's debug log attaches usage to a request span.
            // attrs.userRequest and file references stay in the source log.
            let attrs = &v["attrs"];
            let mut row = project(
                event,
                scope,
                field(attrs, "model"),
                TokenCounters {
                    input_tokens: attrs["inputTokens"].as_u64(),
                    output_tokens: attrs["outputTokens"].as_u64(),
                    ..Default::default()
                },
                InputBasis::Inclusive,
            )?;
            row.scope = UsageScope::Request;
            if let Some(sid) = field(v, "sid") {
                row.session_id = sid.clone();
                row.segment_id = sid;
            }
            row.request_id = field(v, "spanId");
            row.parent_id = field(v, "parentSpanId");
            if let Some(span) = &row.request_id {
                row.event_id = span.clone();
                row.interval_id = span.clone();
            } else if row.coverage != Coverage::Unavailable {
                flag(&mut row, CoverageReason::AmbiguousScope);
            }
            if v["status"] == "error" {
                row.outcome = Some(Outcome::Failed);
            }
            return Ok(vec![row]);
        }
        SourceKind::Cursor if v["type"] == "result" && v["usage"].is_object() => {
            // CLI --output-format json. Unlike hosted run metrics, these
            // three CLI input buckets are disjoint.
            let raw = counters(&v["usage"]);
            let mut row = project(event, scope, field(v, "model"), raw, InputBasis::Fresh)?;
            if let Some(sid) = field(v, "session_id") {
                row.session_id = sid.clone();
                row.segment_id = sid;
            }
            return Ok(vec![row]);
        }
        SourceKind::Copilot if v["type"] == "session.shutdown" => {
            let mut rows = vec![];
            if let Some(metrics) = v["data"]["modelMetrics"].as_object() {
                for (model, metric) in metrics {
                    let mut row = project(
                        event,
                        scope,
                        Some(id(model)),
                        counters(&metric["usage"]),
                        InputBasis::Inclusive,
                    )?;
                    if row.coverage == Coverage::Unavailable {
                        continue;
                    }
                    row.mode = CounterMode::Cumulative;
                    row.scope = UsageScope::Session;
                    row.interval_id = content_id(model.as_bytes());
                    rows.push(row);
                }
            }
            return Ok(rows);
        }
        SourceKind::Copilot if v["type"] == "assistant.usage" => {
            let data = &v["data"];
            let mut row = project(
                event,
                scope,
                field(data, "model"),
                counters(data),
                InputBasis::Inclusive,
            )?;
            row.scope = UsageScope::Request;
            if let Some(key) = field(v, "id") {
                row.interval_id = key.clone();
                row.event_id = key;
            }
            return Ok(vec![row]);
        }
        SourceKind::Zed | SourceKind::Hermes
            if v["cumulative_token_usage"].is_object()
                || v["kind"] == "session_start" && v["usage"].is_object() =>
        {
            let (raw, basis) = if event.source == SourceKind::Zed {
                (counters(&v["cumulative_token_usage"]), InputBasis::Fresh)
            } else {
                (counters(&v["usage"]), InputBasis::Unknown)
            };
            if raw != TokenCounters::default() {
                let mut row = project(event, scope, field(v, "model"), raw, basis)?;
                row.scope = UsageScope::Session;
                row.mode = CounterMode::Cumulative;
                row.interval_id = row.session_id.clone();
                row.event_id =
                    content_id(&serde_json::to_vec(&raw).map_err(|_| UsageError::Invalid)?);
                return Ok(vec![row]);
            }
        }
        _ => {}
    }
    let mut out = vec![];
    for (i, event) in events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::AssistantTurn { .. }))
        .enumerate()
    {
        let EventKind::AssistantTurn { model, .. } = &event.kind else {
            continue;
        };
        if event.source == SourceKind::ClaudeCode {
            out.push(claude(event, scope, v)?);
            continue;
        }
        let message = if event.source == SourceKind::VsCode && v["requests"].is_array() {
            &v["requests"][i]
        } else {
            v
        };
        let usage = if matches!(event.source, SourceKind::OpenCode | SourceKind::Gemini)
            && message["tokens"].is_object()
        {
            &message["tokens"]
        } else {
            &message["usage"]
        };
        let mut raw = counters(usage);
        let mut basis = InputBasis::Inclusive;
        match event.source {
            SourceKind::OpenCode if message["tokens"].is_object() => {
                // OpenCode excludes both cache buckets and reasoning from base counts.
                basis = InputBasis::Fresh;
                raw.output_tokens = raw
                    .output_tokens
                    .zip(raw.reasoning_output_tokens)
                    .and_then(|(a, b)| a.checked_add(b));
            }
            SourceKind::Gemini => {
                if raw == TokenCounters::default() {
                    raw.total_tokens = message["tokenCount"].as_u64();
                } else {
                    // CLI usageMetadata tracks tool-result prompt input and
                    // thought output separately from the other components.
                    raw.input_tokens = raw
                        .input_tokens
                        .and_then(|n| n.checked_add(usage["tool"].as_u64().unwrap_or(0)));
                    raw.output_tokens = raw
                        .output_tokens
                        .and_then(|n| n.checked_add(raw.reasoning_output_tokens.unwrap_or(0)));
                }
            }
            _ if raw.cached_input_tokens.unwrap_or(0) > 0
                || raw.cache_creation_input_tokens.unwrap_or(0) > 0 =>
            {
                basis = InputBasis::Unknown;
            }
            _ => {}
        }
        let mut row = project(
            event,
            scope,
            field(message, "modelID").or_else(|| model.clone()),
            raw,
            basis,
        )?;
        row.source.provider = field(message, "providerID");
        row.request_id = field(message, "requestId");
        row.message_id = field(message, "id");
        out.push(row);
    }
    Ok(out)
}
