# Changelog

All notable changes to Memscribe are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/), and the project adheres to
[Semantic Versioning](https://semver.org/). The event schema additionally
carries its own `schema_version` so the consumer layer (MemCortex) can refuse
or adapt to an incompatible event schema independently of the crate version.

## [Unreleased]

### Added
- **M1 — Core contract.** The frozen thin-waist: `CaptureEvent` / `EventKind`
  normalized event model, `PreparedNode` output contract with `FactStatus`,
  the `TranscriptAdapter` and `Sink` traits, and the deterministic pipeline
  (Gate → Segmenter → Binder → NodePrep).
- **Adapters.** Claude Code, Codex CLI, Gemini CLI, OTel GenAI, plus
  VS Code / Copilot / Cursor / Windsurf / Zed, each version-tolerant and
  routing unknowns to `EventKind::Unknown`.
- **Sinks.** NDJSON (canonical default), SQLite, and a feature-gated MemDB sink.
- **IO sources.** notify-based file tailer with persisted byte-offset resume,
  hook server, and an optional OTLP receiver.
- **CLI.** `watch`, `hook`, `parse`, `replay`, `verify`, `redact`.
- **Testkit.** Golden-file harness, cross-tool conformance suite, synthetic
  generators, property tests, and fuzz targets.
- **Structured answers.** `Part::Answer { question, options, answers }`: what
  the human answered when the agent asked through the tool's question dialog.
  Claude Code (`AskUserQuestion` results) and Codex (wrapped
  `request_user_input` replies) emit one extra `UserTurn` per answered
  question. The segmenter records a pick between offered options as a
  human-attributed decision with its options, and sends a free-form answer
  through the ordinary gate. Additive: no existing event or node changes shape.
- **Messages typed while the agent works (Claude Code).** A `queued_command`
  attachment with a human origin is now a `UserTurn`. These messages never
  appear as `user` records and were routed to `Unknown`.
- **The human turn behind each edit (`humanlink`).** Every episode is linked
  to the human message it was made under (`produced`), plus up to two more
  turns of the same stretch as context (`governs`, always from a
  `conversation:` node). A context turn the gate did not elevate becomes a
  marker-less `Conversation`. `Segmentation` gains
  `human_links` and `linked_sessions`; `ProseFilter::clean_words` /
  `CommitmentGate::human_words` give the human's words with no substance bar.
  On a frozen exam of 122 human-decided changes the link names the right
  message 79% of the time, and the context set holds it 86%.
- **The human's governance record (`HumanStand`).** The message an edit was
  made under is stored as a decision attributed to the human, `Observed`,
  with `DecisionRecord::stand`: the kind by rule (`request`, `approval`,
  `answer`, `rule`), the human's words (up to 4,000 characters), and the end
  of the agent message it replied to (`replying_to`, up to 1,500 characters;
  for an approval, what was approved). A turn that already
  seeded a human decision gains the stand and keeps its epitome; any other
  governing turn (a short "ok go", a request no marker fired on) seeds one.
  The `produced` binding always comes from `decision:<session>:<seq>`. The
  redactor covers the stand's text. Additive (`serde(default)`, skipped when
  absent). On the 22 whole sessions of the fresh exam: 998 records (767
  requests, 104 approvals, 104 answers, 23 rules); of the 96 right links, 11
  pointed at a message that was no decision at all before.
- **An edit keeps what the agent said when it made it.** `CodeEpisode`
  gains `narration`: the start (up to 1,500 characters) of the agent's latest
  message before the edit, verbatim, unless the human spoke in between. Not
  part of the episode's identity; redacted like the diff. Additive
  (`serde(default)`, skipped when absent).
- **A git-mined decision keeps its commit message.** `DecisionRecord` gains
  `commit_message`: the subject, a blank line and the body
  (`gitcommit::commit_message`, up to 2,000 characters), set on every decision
  mined from the commit. The decision sentence is one line of it; MemCortex's
  learned filter reads the rest (on the 800-item Aletheia 2 test set, commits
  precision / recall 74% / 62% without it, 80% / 77% with it). Not part of the
  decision's identity; redacted like the epitome. Additive (`serde(default)`,
  skipped when absent).
- **`memscribe explore <STORE>`: browse a capture store in the browser.** A new
  `memscribe-explorer` crate serves a read-only web UI over a store `watch` or
  `git` wrote (SQLite or NDJSON): an overview, every session as a timeline,
  decisions with the options weighed and the edits they produced, the marked
  conversation spans, and every edit with its diff and the turns behind it,
  plus one search box over all of it (⌘K). It re-reads the store when a writer
  appends, so new captures show up while it runs. Binds to `127.0.0.1:7878` by
  default and answers only requests addressed to a loopback name; `--host`
  opens it to the network, with a warning. No new output: it only reads.

### Changed
- **The decision binder links the agent's decisions only** in sessions the
  human-turn link covers. It linked each edit to the newest decision of
  anyone, so the agent's narration ("we should use an LRU policy") beat the
  human's request in most changes: 22% of human-decided changes were linked
  to the right message. Git-mined segmentations are unchanged.
- **An unmarked request now links its edit.** The `no_commitment_marker`
  conformance contract forbids any gated decision; the human's request
  becomes the one governance record (a decision carrying a stand) and is
  linked to the edit it caused instead of leaving the edit unbound.

### Fixed
- **Greetings, questions and holds are no longer recorded as approvals.** "Good
  morning.", "Confirm whether the migration has already run." or "Looks good,
  but do not implement this yet." became a human approval when an edit
  followed. A reply is now read past its first word. A go-ahead that leaves a
  step out ("yes, but don't push") stays an approval, unless that step was all
  the agent asked for. A reply that answers the agent's plan links to the edit
  whatever its label, so a hold the agent ignored stays visible on the edit.
- **Codex edits from current builds were never recorded.** Current Codex runs
  `apply_patch` inside its `exec` tool and records each applied patch as an
  `event_msg` `item_completed` with a `FileChange` item, not
  `patch_apply_end`. The adapter now reads these: one `FileEdit` per changed
  file (update diffs, added and deleted file bodies), with a failed item
  marking the edit failed. In 34 real sessions: 9,336 such records, 0 read
  before.
- **Harness text was gated as the human's words.** A line filter cannot see
  that the lines between `<system-reminder>` and `</system-reminder>` belong to
  the block, so the body of every injected block passed as human prose. The
  prose projection now removes whole harness blocks first
  (`prose::default_block_rejects`) and keeps the body of blocks that wrap typed
  text (`<command-args>`). Claude Code `user` records flagged `isMeta` or
  `isCompactSummary` (skill bodies, hook feedback, compaction summaries) are
  routed to `Unknown` (`raw_type` `user_meta` / `user_compact_summary`) instead
  of `UserTurn`. Measured on 151 real sessions: decisions attributed to the
  human but seeded from injected text went from 663 of 1,422 to 0.
- **Golden snapshots on Windows.** Fixtures are pinned to LF
  (`.gitattributes`) and the golden test builds its provenance path with `/`;
  a CRLF checkout or a backslash path could not match the recorded snapshots.
- `cargo fmt --all --check` on `governance_doc.rs` (two assertions).
