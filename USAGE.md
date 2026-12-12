# Local usage observations

Use `memscribe usage` on an approved transcript or native store. The command writes one [v1 observation](crates/memscribe-core/contracts/usage/v1/README.md) per line to stdout. It processes the entire supplied file. Only pass a store whose sessions belong to the supplied workspace. The workspace ID is a binding supplied by the caller. It does not discover a project or grant access.

```sh
memscribe usage crates/memscribe-adapters/tests/fixtures/claude-usage.jsonl --as claude_code --workspace-id demo
memscribe usage rollout.jsonl --as codex --workspace-id demo --checkpoint ./codex-checkpoint.json
memscribe usage resume.jsonl --as codex --workspace-id demo --checkpoint ./codex-checkpoint.json --resumed
```

The first command produces four rows. The first request appears in two assistant blocks. Its 10 fresh tokens, 88,217 cache reads and 26,963 writes yield 115,190 input tokens. Output includes 388 reasoning tokens out of 3,042. The total is 118,232. The remaining rows illustrate missing cache lifetime, a failed response and a missing provider identity.

## Bind a Formation attempt

Formation checks local Nest observations automatically when a compatible MemCortex reader and an authorized store are available. No user action is required. The command below is a developer diagnostic for an approved numeric export. Supply the actual workspace, project, run, provider session and first and last event IDs. A single event uses the same boundary twice. Do not select by recency when the transcript spans retries.

```sh
memscribe usage transcript.jsonl --as claude_code --workspace-id WORKSPACE --project-id PROJECT --run-id RUN --session-id SESSION --first-event-id FIRST --last-event-id LAST --include-steps > run.ndjson
```

The optional `--include-steps` flag requires a bound run. It appends one `usage_steps` v1 record for that interval after the ordinary observations. Each entry contains a sequence number, a broad action category and an outcome. The export omits tool IDs, commands, arguments, file paths and outputs. Missing results stay unknown. Up to 4,096 entries are exported, with a truncation flag for longer histories. Omit the flag for consumers that expect only usage observations.

Formation counts one model request and two parallel tool calls as three steps. Only usage observations carry tokens. Tool results update their original actions. Context compactions are exported as metadata and excluded from the count. Aggregate usage alone cannot supply an exact request count.

The local reconciliation API accepts the UTF-8 NDJSON records. The command rejects an absent, repeated or reversed boundary and only binds the selected session. The caller must establish that the range covers the attempt. For Codex, supply a trusted checkpoint and `--resumed` where applicable. A filtered export reads a checkpoint without advancing it past excluded records. The ordinary unfiltered command still advances the checkpoint after a successful flush.

Model, configured reasoning effort and measured reasoning output tokens are separate evidence. A Codex rollout can supply the model and effort in its turn context. An app-server [model reroute](https://github.com/openai/codex/blob/main/codex-rs/app-server-protocol/schema/typescript/v2/ModelReroutedNotification.ts) supplies the new model without a new effort. Copilot [session events](https://github.com/github/copilot-sdk/blob/main/nodejs/src/generated/session-events.ts) apply a setting to matching root requests only. A shutdown total can include several settings. Neither an effort level nor hidden thinking text is converted into tokens.

The library entry point is [capture_usage](crates/memscribe-adapters/src/usage/mod.rs). It exposes tool and compaction boundaries separately. It reads raw records before the decision gate, including conversations that produced no edits. Existing capture events, prepared nodes and the default watcher stay unchanged. Session, request and model identifiers are device-local. The reader copies no messages, paths, tool arguments, system prompts or reasoning text. No pricing, upload or account-wide reconciliation runs here.

## Counting rules

- For Codex use **final deltas**. A provisional cumulative row is evidence of a gap. Never charge the lifetime total of a resumed session. Pass `--resumed` for a continuation, including a partial rollout that still has its header. A trusted baseline of 100 followed by 100, 140, 140 yields one delta of 40. An uncorroborated decrease leaves the prior high-water mark intact. A newer reset confirmed by the last snapshot establishes a new segment. Compaction alone preserves the baseline.
- Use one writer per checkpoint file. The CLI atomically replaces the file after flushing stdout. An integrating sink should persist checkpoints only once its own writes have succeeded. Checkpoints include numeric baselines, session segments, model and version metadata. Guard them like the observations.
- Within one store, session totals supersede overlapping messages. For the same interval use the v1 selector to deduplicate exact replay. Multiple independent sources require an explicit interval binding before combining them. A session aggregate and its individual requests overlap.
- A missing split, identity, lifetime or baseline can make a row partial. Unavailable evidence stays unknown. A failed response can still have measured usage. Token counters alone do not establish an invoice amount.

## Evidence by adapter

| Adapter | Evidence and limits |
| --- | --- |
| Claude Code | [SDK streaming and request identity](https://code.claude.com/docs/en/agent-sdk/cost-tracking) and [cache lifetimes](https://platform.claude.com/docs/en/build-with-claude/prompt-caching). Deduplicate by message or request, include cache reads and writes once. [Reported thinking](https://platform.claude.com/docs/en/build-with-claude/thinking-steering-and-cost) comes from `usage.output_tokens_details.thinking_tokens` and is a subset of output. |
| Codex | [Rollout protocol](https://github.com/openai/codex/blob/main/codex-rs/protocol/src/protocol.rs) and [app-server notifications](https://developers.openai.com/codex/app-server/). Read snake-case rollout counters and camel-case SDK totals. Check the last request without adding it. The CLI version from session metadata travels in the adapter version. |
| Cursor | Existing assistant exports and explicit SQLite bubble usage. The [CLI result example](https://forum.cursor.com/t/discrepancies-between-cursor-cli-usage-and-billing/164471/7) uses disjoint input buckets. This mapping applies only to the CLI result shape. Missing categories remain unknown. |
| GitHub Copilot | [SDK events](https://docs.github.com/en/copilot/how-tos/copilot-sdk/features/usage-and-billing) and [shutdown metrics](https://github.com/github/copilot-sdk/blob/main/nodejs/src/generated/session-events.ts). Handle live assistant usage, saved per-model summaries and exported turns. Ignore context size and AI credits. |
| Gemini CLI | [Chat recorder](https://github.com/google-gemini/gemini-cli/blob/main/packages/core/src/services/chatRecordingService.ts) and [usage metadata](https://ai.google.dev/api/generate-content#UsageMetadata). Cache is included in prompt input. Tool prompt and thought counters contribute once. A lone tokenCount provides a total only. |
| Hermes | [Session storage](https://github.com/NousResearch/hermes-agent/blob/main/website/docs/developer-guide/session-storage.md). Select available SQLite session columns, including databases with real-valued timestamps. Default-only zeros do not prove usage. Cache inclusion remains unverified across routes, so the aggregate stays partial. |
| OpenCode | [Token schema](https://github.com/anomalyco/opencode/blob/dev/packages/schema/src/token-usage.ts). Preserve SQLite message model and provider. Include separate read, write and reasoning counters in the correct totals. |
| OpenTelemetry | [GenAI attributes](https://opentelemetry.io/docs/specs/semconv/registry/attributes/gen-ai/). One request per span, including records without message content. Accept flat and OTLP attribute lists. Ignore agent wrapper spans. |
| VS Code | [Copilot Chat logger](https://github.com/microsoft/vscode-copilot-chat/blob/main/src/extension/chat/vscode-node/chatDebugFileLoggerService.ts) and [OTel guide](https://code.visualstudio.com/docs/agents/guides/monitoring-agents). Read llm_request attributes, span identity and explicit usage in supported request exports. |
| Windsurf | The existing export adapter accepts explicit numeric assistant usage. [Plan usage](https://docs.devin.ai/desktop/accounts/usage) does not establish a per-conversation split. No verified live local counter was found. |
| Zed | [Thread storage](https://github.com/zed-industries/zed/blob/main/crates/agent/src/db.rs) and [language-model counters](https://github.com/zed-industries/zed/blob/main/crates/language_model_core/src/language_model_core.rs). Prefer cumulative thread usage over individual messages. Retain the legacy assistant export fallback. |

## Verification

Run `cargo test --locked --workspace --all-features`. The [adapter tests](crates/memscribe-adapters/tests/native_usage.rs) include all eleven adapters, duplicate requests, a model switch, missing counters and counter resets. The [CLI tests](crates/memscribe-cli/tests/usage.rs) exercise a native database and restart the executable with a saved checkpoint. The [corpus test](crates/memscribe-testkit/tests/usage_projection.rs) checks deterministic replay against the existing fixtures. These tests do not certify every vendor installation or a live invoice.
