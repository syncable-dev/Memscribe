use super::*;
use std::collections::BTreeMap;

impl UsageObservation {
    /// Only exact intervals may be compared. A run binding can be learned later
    /// and is not required for a transcript and a native report to match.
    fn interval_key(&self) -> (&UsageContext, &str, &str, &str, &str, Option<&str>) {
        (
            &self.context,
            &self.source.harness,
            &self.session_id,
            &self.segment_id,
            &self.interval_id,
            self.resolved_model.as_deref(),
        )
    }

    fn rank(&self) -> (bool, bool, bool, bool) {
        (
            self.coverage == Coverage::Complete,
            self.coverage != Coverage::Unavailable,
            self.finality == Finality::Final,
            self.source.collector == Collector::Formation,
        )
    }

    fn common_counts(&self, other: &Self) -> impl Iterator<Item = (u64, u64)> {
        self.tokens
            .values()
            .into_iter()
            .zip(other.tokens.values())
            .filter_map(|(a, b)| a.zip(b))
    }
}

/// Select one observation per explicitly matched, per-model interval. Never add
/// cumulative samples or infer an overlap from timestamps. Callers must supply
/// disjoint intervals or a common interval ID for equivalent provider evidence.
pub fn select_usage(rows: &[UsageObservation]) -> Result<Vec<&UsageObservation>, UsageError> {
    let mut events = BTreeMap::new();
    let mut streams = BTreeMap::new();
    let mut ordered: Vec<_> = rows.iter().collect();
    ordered.sort_by_key(|row| row.sequence);
    for row in ordered {
        row.validate()?;
        let source = &row.source;
        let key = (
            &row.context,
            &source.harness,
            &row.session_id,
            &row.segment_id,
            source.collector,
            &source.adapter,
            &row.event_id,
            &row.resolved_model,
        );
        if let Some(previous) = events.insert(key, row) {
            if previous != row {
                return Err(UsageError::Conflict);
            }
            continue;
        }
        let stream = (row.interval_key(), source.collector, &source.adapter);
        if let Some(previous) = streams.insert(stream, row) {
            if previous.mode != CounterMode::Cumulative
                || row.mode != CounterMode::Cumulative
                || previous.sequence == row.sequence
                || previous.scope != row.scope
                || previous.common_counts(row).any(|(a, b)| a > b)
            {
                return Err(UsageError::Conflict);
            }
        }
    }

    let mut selected = BTreeMap::new();
    for row in streams.into_values() {
        let key = row.interval_key();
        if let Some(previous) = selected.insert(key, row) {
            if previous.scope != row.scope
                || (previous.coverage == Coverage::Complete
                    && row.coverage == Coverage::Complete
                    && previous.common_counts(row).any(|(a, b)| a != b))
            {
                return Err(UsageError::Conflict);
            }
            if previous.rank() >= row.rank() {
                selected.insert(key, previous);
            }
        }
    }
    Ok(selected.into_values().collect())
}
