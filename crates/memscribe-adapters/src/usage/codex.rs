use super::*;
use serde::Deserialize;
use std::collections::BTreeMap;

/// Persist locally and independently of transcript text or prepared nodes.
/// Keys include the workspace, tenant, project, repo and native thread.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CodexCheckpoints(BTreeMap<String, Baseline>);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Baseline {
    at: u64,
    segment: String,
    counts: TokenCounters,
    model: Option<String>,
    version: Option<String>,
}

pub(super) struct Reader<'a> {
    checkpoints: &'a mut CodexCheckpoints,
    scope: &'a UsageContext,
    resumed: bool,
    thread: Option<String>,
    turn: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    reroute: Option<(String, String, String)>,
    version: Option<String>,
    child: bool,
    fresh: bool,
}

fn difference(a: TokenCounters, b: TokenCounters) -> Option<TokenCounters> {
    fn sub(a: Option<u64>, b: Option<u64>) -> Option<Option<u64>> {
        match (a, b) {
            (Some(current), Some(previous)) => current.checked_sub(previous).map(Some),
            _ => Some(None),
        }
    }
    Some(TokenCounters {
        input_tokens: sub(a.input_tokens, b.input_tokens)?,
        output_tokens: sub(a.output_tokens, b.output_tokens)?,
        cached_input_tokens: sub(a.cached_input_tokens, b.cached_input_tokens)?,
        cache_creation_input_tokens: sub(
            a.cache_creation_input_tokens,
            b.cache_creation_input_tokens,
        )?,
        reasoning_output_tokens: sub(a.reasoning_output_tokens, b.reasoning_output_tokens)?,
        total_tokens: sub(a.total_tokens, b.total_tokens)?,
        ..Default::default()
    })
}

fn agrees(delta: TokenCounters, last: TokenCounters) -> bool {
    [
        (delta.input_tokens, last.input_tokens),
        (delta.output_tokens, last.output_tokens),
        (delta.cached_input_tokens, last.cached_input_tokens),
        (
            delta.cache_creation_input_tokens,
            last.cache_creation_input_tokens,
        ),
        (delta.reasoning_output_tokens, last.reasoning_output_tokens),
        (delta.total_tokens, last.total_tokens),
    ]
    .into_iter()
    .all(|(a, b)| a.zip(b).is_none_or(|(x, y)| x == y))
}

impl<'a> Reader<'a> {
    pub(super) fn new(
        checkpoints: &'a mut CodexCheckpoints,
        scope: &'a UsageContext,
        resumed: bool,
    ) -> Self {
        Self {
            checkpoints,
            scope,
            resumed,
            thread: None,
            turn: None,
            model: None,
            effort: None,
            reroute: None,
            version: None,
            child: false,
            fresh: false,
        }
    }

    pub(super) fn rerouted(&mut self, p: &Value) {
        self.reroute = field(p, "threadId")
            .zip(field(p, "turnId"))
            .zip(field(p, "toModel"))
            .map(|((thread, turn), model)| (thread, turn, model));
    }

    pub(super) fn read(
        &mut self,
        event: &CaptureEvent,
        v: &Value,
    ) -> Result<Option<UsageObservation>, UsageError> {
        let p = &v["payload"];
        let params = &v["params"];
        let sdk = v["method"] == "thread/tokenUsage/updated";
        let (thread, turn, total, last) = if sdk {
            (
                field(params, "threadId"),
                field(params, "turnId"),
                &params["tokenUsage"]["total"],
                &params["tokenUsage"]["last"],
            )
        } else {
            match v["type"].as_str() {
                Some("session_meta") => {
                    self.thread = field(p, "id");
                    self.version = field(p, "cli_version");
                    self.child = p["source"].get("subagent").is_some() || p["source"] == "subagent";
                    self.fresh =
                        !self.resumed && p["forked_from_id"].is_null() && p["resumed"] != true;
                    self.model = None;
                    self.turn = None;
                    self.effort = None;
                    self.reroute = None;
                    return Ok(None);
                }
                Some("turn_context") => {
                    self.turn = field(p, "turn_id");
                    self.model = field(p, "model");
                    self.effort = super::effort(&p["effort"]);
                    return Ok(None);
                }
                Some("event_msg") if p["type"] == "token_count" => (
                    self.thread.clone().or_else(|| field(p, "thread_id")),
                    self.turn.clone(),
                    &p["info"]["total_token_usage"],
                    &p["info"]["last_token_usage"],
                ),
                _ => return Ok(None),
            }
        };
        let ambiguous = thread.is_none()
            || self.child
            || self
                .thread
                .as_ref()
                .is_some_and(|t| Some(t) != thread.as_ref())
            || (!sdk && field(p, "thread_id").is_some_and(|id| Some(id) != thread));
        let sid = thread.unwrap_or_else(|| "unknown".into());
        let key =
            content_id(&serde_json::to_vec(&(self.scope, &sid)).map_err(|_| UsageError::Invalid)?);
        let previous = self.checkpoints.0.get(&key);
        let mut row = project(
            event,
            self.scope,
            self.model.clone(),
            TokenCounters::default(),
            InputBasis::Inclusive,
        )?;
        row.session_id = sid.clone();
        row.segment_id = previous.map_or_else(|| sid.clone(), |b| b.segment.clone());
        row.turn_id = turn;
        row.effort = self.effort.clone();
        if sdk {
            if self.thread.as_ref() != Some(&sid) || self.turn.is_none() || self.turn != row.turn_id
            {
                row.resolved_model = None;
                row.effort = None;
            }
            if let Some((thread, turn, model)) = &self.reroute {
                if thread == &sid && row.turn_id.as_ref() == Some(turn) {
                    row.resolved_model = Some(model.clone());
                    // The reroute event has no effort for the new model.
                    row.effort = None;
                }
            }
        }
        let version = self
            .version
            .clone()
            .or_else(|| previous.and_then(|b| b.version.clone()));
        if let Some(ref version) = version {
            row.source.adapter_version =
                id(&format!("{}+codex.{version}", row.source.adapter_version));
        }
        let at = row.observed_at_ms;
        if previous.is_some_and(|b| at != 0 && at < b.at) {
            return Ok(None);
        }
        let raw = native::counters(total);
        let Ok(current) = raw.normalize(InputBasis::Inclusive) else {
            flag(&mut row, CoverageReason::Conflict);
            return Ok(Some(row));
        };
        let Some(n) = current.total_tokens else {
            // Missing snapshots never erase a trusted baseline.
            if raw != TokenCounters::default() {
                row.raw = raw;
                row.tokens = current;
                row.mode = CounterMode::Cumulative;
                row.finality = Finality::Provisional;
                flag(&mut row, CoverageReason::MissingCounters);
            }
            return Ok(Some(row));
        };
        if ambiguous {
            row.raw = raw;
            row.tokens = current;
            row.mode = CounterMode::Cumulative;
            row.finality = Finality::Provisional;
            flag(&mut row, CoverageReason::AmbiguousScope);
            return Ok(Some(row));
        }
        let reported_last = native::counters(last);
        let prev_total = previous.and_then(|b| b.counts.total_tokens);
        // An undated replay of an app-server stream cannot establish a
        // new segment. Keep the high-water mark across process restarts.
        if prev_total == Some(n) || (at == 0 && prev_total.is_some_and(|prev| prev > n)) {
            return Ok(None);
        }
        let mut reason = None;
        let delta = if let Some(base) = previous {
            let Some(d) = difference(current, base.counts) else {
                // Older/undated decreases cannot establish a reset. Only a
                // newer snapshot with a corroborating last count starts a segment.
                if at <= base.at
                    || reported_last.total_tokens != Some(n)
                    || !agrees(current, reported_last)
                {
                    flag(&mut row, CoverageReason::Conflict);
                    return Ok(Some(row));
                }
                row.segment_id = content_id(format!("{}:{at}:{n}", row.segment_id).as_bytes());
                return self.save_gap(key, row, current, version);
            };
            if !agrees(d, reported_last) {
                reason = Some(if base.model != row.resolved_model {
                    CoverageReason::MixedModels
                } else {
                    CoverageReason::Conflict
                });
            }
            d
        } else if self.fresh && !sdk && agrees(current, reported_last) {
            current
        } else {
            return self.save_gap(key, row, current, version);
        };
        let Ok(normalized) = delta.normalize(InputBasis::Inclusive) else {
            flag(&mut row, CoverageReason::Conflict);
            return Ok(Some(row));
        };
        row.raw = delta;
        row.tokens = normalized;
        row.interval_id = format!("tokens-{}-{n}", prev_total.unwrap_or(0));
        row.event_id = row.interval_id.clone();
        row.coverage = Coverage::Complete;
        row.reason = None;
        if delta.input_tokens.is_none() || delta.output_tokens.is_none() {
            flag(&mut row, CoverageReason::MissingCounters);
        }
        if let Some(reason) = reason {
            flag(&mut row, reason);
        }
        self.checkpoints.0.insert(
            key,
            Baseline {
                at: at.max(previous.map_or(0, |b| b.at)),
                segment: row.segment_id.clone(),
                counts: current,
                model: row.resolved_model.clone(),
                version,
            },
        );
        Ok(Some(row))
    }

    fn save_gap(
        &mut self,
        key: String,
        mut row: UsageObservation,
        current: TokenCounters,
        version: Option<String>,
    ) -> Result<Option<UsageObservation>, UsageError> {
        // Retain the snapshot as diagnostic evidence only. Only final deltas
        // contribute new Codex usage, never the resumed lifetime total.
        row.raw = current;
        row.tokens = current;
        row.mode = CounterMode::Cumulative;
        row.finality = Finality::Provisional;
        row.scope = UsageScope::Session;
        flag(&mut row, CoverageReason::MissingBaseline);
        self.checkpoints.0.insert(
            key,
            Baseline {
                at: row.observed_at_ms,
                segment: row.segment_id.clone(),
                counts: current,
                model: row.resolved_model.clone(),
                version,
            },
        );
        Ok(Some(row))
    }
}
