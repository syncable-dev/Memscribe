# UsageObservation v1

A device-local observation describes one measured interval or one explicit gap. The canonical files are [schema.json](schema.json) and [fixtures.json](fixtures.json) in memscribe-core. The standalone Formation checkout vendors these two files and validates them offline. The crate exports the schema as `memscribe_core::usage::USAGE_SCHEMA`.

## Where to use it

After consent and workspace resolution, call `UsageObservation::from_capture(event, context)` on assistant events before running the decision gate. It copies only existing numeric evidence and local references. Missing counters produce an unavailable observation. Other events return `None`. For native snapshot formats, construct an observation directly and call `validate()`. Use `UsageObservation::decode` for JSON input. The existing `CaptureEvent` and `PreparedNode` wire formats stay unchanged.

In Formation, `workerUsageObservation` projects a local worker snapshot with caller-supplied identity and time. `readUsageObservation` validates wire input. The worker bridge accepts the existing measurement sources and an explicit harness-specific native source. A source must match the launched harness. Only use native sources for measured counters with known semantics. Context-window capacity, remaining balance and model choice cannot supply a token count.

The record is local. Assign opaque scoped identifiers at the capture boundary. Keep account tokens, environment variables, content, arguments, file paths and custom labels out of ID fields. No raw event objects, transcript bodies, decisions or code travel in the record. A provider-reported fee is an exact decimal string in major currency units. Calculated prices belong to a separate cost record with its rate reference. Shared task summaries need their own allowlist and must omit local identifiers.

## Harness coverage

| Canonical identifier | MemScribe adapter | Formation harness |
| --- | --- | --- |
| claude_code | Claude Code | claude |
| codex | Codex | codex |
| cursor | Cursor | cursor |
| copilot | GitHub Copilot | copilot |
| gemini | Gemini CLI | — |
| hermes | Hermes | — |
| opencode | OpenCode | — |
| otel | OpenTelemetry GenAI | — |
| vscode | VS Code | — |
| windsurf | Windsurf | — |
| zed | Zed | — |
| dsh | — | DeepSeek Harness |
| antigravity | — | Antigravity |
| freehand | — | Freehand |
| warp | — | Warp |

This table describes the data model. Availability of native fields varies by installed version and transport. For example, an ACP session may provide a model with no token counts. A collector can carry an unfamiliar harness ID without enabling execution of that harness. The Rust registry test and the Formation harness test require examples for all enabled sources. Add an example, an identity mapping and tests for measured and missing data when adding a harness.

## Counting rules

- All times use Unix milliseconds. Counters, sequence and timestamps are integers between 0 and 2^53 − 1. An omitted or null counter is unknown. A measured zero is evidence.
- `raw` holds numeric counters at the collector boundary. `tokens` holds normalized counters. Use `inputBasis = fresh` only when reads and writes are additional input. Both must be known to calculate inclusive input. Use `inclusive` when the source has already included them. With `unknown`, leave normalized input unknown. Cache write lifetimes are parts of the aggregate. Reasoning is part of output. Total equals inclusive input plus output when both are known.
- `complete` requires consistent normalized input and output and no gap reason. It describes the stated scope only. An unknown price or cache split may still prevent pricing. `partial` requires some numeric evidence and a reason. `unavailable` requires empty counters and a reason. The schema checks shape and bounds. Both readers also check arithmetic, coverage and versions.
- `delta` describes one interval. A `cumulative` stream supplies successive snapshots for a fixed interval. Give each snapshot a unique event ID and a monotonically increasing sequence. Start a new segment at a known reset. A resumed count without a trusted starting point remains partial with `missing_baseline`. Never sum overlapping segments or charge a lifetime total as a new delta.
- Bind exact intervals explicitly. Key an event by tenant, workspace, project, repository, harness, session, segment, resolved model, collector, adapter and event ID. The interval key uses the same binding through resolved model plus interval ID. Assign distinct interval IDs for different requests. Supply the same session, segment, model and interval for two collectors observing identical work. A timestamp match alone is insufficient.
- `select_usage` and `selectUsage` deduplicate exact replay, select the latest cumulative sample per collector and adapter, and choose one record per interval. Prefer complete over partial over unavailable, then final over provisional, then Formation native over transcript evidence. Ties use lexical adapter order. Conflicting replays and incompatible scopes must be reconciled before totaling. Count only eligible complete intervals. Keep partial and unavailable counts visible.
- A whole attempt, its main loop and its individual requests can overlap. Select a single scope for aggregation. The selector only compares intervals already matched by the caller. A mixed-model aggregate must stay partial until split. A terminal failure can still have complete usage. An exit never establishes human acceptance.

## Upgrade and verification

Keep schema and normalizer version numbers independent of crate versions. Readers report `UnsupportedVersion` or `unsupported_version` before applying unknown rules. Quarantine or recapture those records, report coverage gaps, and retain prior readers when a new version ships. Never silently reinterpret past receipts. A changed wire shape needs a versioned schema. Changes to numeric semantics need a new normalizer version and replay tests.

Run the following from the MemScribe root.

```sh
cargo test --locked -p memscribe-core --test usage_contract
cargo test --locked -p memscribe-adapters --all-features --test usage_coverage
cargo test --locked -p memscribe-testkit --test usage_projection
```

From Formation, set `MEMSCRIBE_ROOT` to the reviewed MemScribe checkout if it is outside the default sibling location. Refresh the two vendored files with `node scripts/sync-usage-contract.mjs`, inspect the diff, then run the checks below. The Rust dependency pins in downstream Nest components should advance to a published MemScribe revision when the ingestion work lands.

```sh
node scripts/sync-usage-contract.mjs --check
node --import tsx --test tests/usage-observation.test.ts
npm run typecheck
```
