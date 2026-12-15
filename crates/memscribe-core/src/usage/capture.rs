use super::*;
use crate::{content_id, CaptureEvent, EventKind, SourceKind};

fn local_id(value: &str) -> String {
    if valid_id(value) {
        value.to_owned()
    } else {
        content_id(value.as_bytes())
    }
}

impl UsageObservation {
    /// Project the numeric evidence already exposed by any transcript adapter.
    /// Call after consent/workspace resolution and before the decision gate.
    /// Transcript text, parts, filesystem paths and tool arguments never cross this seam.
    pub fn from_capture(
        event: &CaptureEvent,
        context: UsageContext,
    ) -> Result<Option<Self>, UsageError> {
        let EventKind::AssistantTurn { model, usage, .. } = &event.kind else {
            return Ok(None);
        };
        let raw = usage
            .as_ref()
            .map(|u| TokenCounters {
                input_tokens: u.input_tokens,
                output_tokens: u.output_tokens,
                cached_input_tokens: u.cache_read_tokens,
                cache_creation_input_tokens: u.cache_creation_tokens,
                ..Default::default()
            })
            .unwrap_or_default();
        // Legacy Usage doesn't describe how providers count cache input.
        // Never silently price an ambiguous split as fresh input.
        let input_basis = if event.source == SourceKind::ClaudeCode {
            InputBasis::Fresh
        } else if raw.cached_input_tokens.unwrap_or(0) > 0
            || raw.cache_creation_input_tokens.unwrap_or(0) > 0
        {
            InputBasis::Unknown
        } else {
            InputBasis::Inclusive
        };
        Self::from_counters(event, context, model.clone(), raw, input_basis).map(Some)
    }

    /// Project native evidence even when the record carries no assistant text.
    pub fn from_counters(
        event: &CaptureEvent,
        context: UsageContext,
        model: Option<String>,
        raw: TokenCounters,
        input_basis: InputBasis,
    ) -> Result<Self, UsageError> {
        require(!event.session_id.trim().is_empty() && !event.event_id.trim().is_empty())?;
        let harness = event.source.as_str();
        let tokens = raw.normalize(input_basis)?;
        let (coverage, reason) = if raw == TokenCounters::default() {
            (Coverage::Unavailable, Some(CoverageReason::NotReported))
        } else if input_basis == InputBasis::Unknown {
            (Coverage::Partial, Some(CoverageReason::UnknownBasis))
        } else if tokens.input_tokens.is_none() || tokens.output_tokens.is_none() {
            (Coverage::Partial, Some(CoverageReason::MissingCounters))
        } else {
            (Coverage::Complete, None)
        };
        let session = local_id(&event.session_id);
        let id = local_id(&event.event_id);
        let row = Self {
            schema_version: USAGE_SCHEMA_VERSION,
            normalizer_version: NORMALIZER_VERSION,
            context,
            source: UsageSource {
                harness: harness.to_owned(),
                collector: Collector::Memscribe,
                adapter: harness.to_owned(),
                adapter_version: env!("CARGO_PKG_VERSION").to_owned(),
                provider: None,
            },
            observed_at_ms: (event.timestamp.unix_timestamp_nanos() / 1_000_000)
                .try_into()
                .map_err(|_| UsageError::Invalid)?,
            session_id: session.clone(),
            segment_id: session,
            sequence: event.seq,
            event_id: id.clone(),
            interval_id: id,
            parent_id: event.parent_id.as_deref().map(local_id),
            turn_id: None,
            message_id: None,
            request_id: None,
            run_id: None,
            requested_model: None,
            resolved_model: model.filter(|s| valid_id(s)),
            effort: None,
            scope: UsageScope::Turn,
            mode: CounterMode::Delta,
            finality: Finality::Final,
            outcome: None,
            input_basis,
            raw,
            tokens,
            coverage,
            reason,
            reported_fee: None,
            rate_ref: None,
        };
        row.validate()?;
        Ok(row)
    }
}
