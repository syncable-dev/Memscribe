use memscribe_adapters::all_adapters;
use memscribe_core::usage::{Collector, Coverage, UsageContext, UsageObservation};
use memscribe_core::{CaptureEvent, EventKind, ProjectRef, SourceLocation, Usage};
use std::collections::BTreeSet;

#[test]
fn every_enabled_adapter_has_a_shared_example_and_a_missing_usage_path() {
    let fixtures: serde_json::Value = serde_json::from_str(include_str!(
        "../../memscribe-core/contracts/usage/v1/fixtures.json"
    ))
    .unwrap();
    let sources: BTreeSet<_> = fixtures["observations"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| UsageObservation::decode(&v.to_string()).unwrap().source)
        .filter(|s| s.collector == Collector::Memscribe)
        .map(|s| s.harness)
        .collect();
    for adapter in all_adapters() {
        let kind = adapter.source_kind();
        assert!(
            sources.contains(kind.as_str()),
            "missing fixture for {kind}"
        );
        let mut event = CaptureEvent {
            schema_version: 1,
            source: kind,
            session_id: "s".into(),
            seq: 1,
            event_id: "e".into(),
            parent_id: None,
            timestamp: time::OffsetDateTime::UNIX_EPOCH,
            project: ProjectRef::from_cwd("."),
            provenance: SourceLocation::new("test", 0, 1),
            kind: EventKind::AssistantTurn {
                text: String::new(),
                thinking: None,
                model: None,
                usage: None,
                parts: vec![],
            },
        };
        let row = UsageObservation::from_capture(
            &event,
            UsageContext {
                workspace_id: "workspace".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(row.source.harness, kind.as_str());
        assert_eq!(row.coverage, Coverage::Unavailable);
        assert!(row.tokens.total_tokens.is_none());

        // A contract test with synthetic counters, independent of whether the
        // installed harness version actually reports them.
        if let EventKind::AssistantTurn { usage, .. } = &mut event.kind {
            *usage = Some(Usage {
                input_tokens: Some(11),
                output_tokens: Some(2),
                cache_read_tokens: Some(0),
                cache_creation_tokens: Some(0),
            });
        }
        let measured = UsageObservation::from_capture(&event, row.context)
            .unwrap()
            .unwrap();
        assert_eq!(measured.source.harness, kind.as_str());
        assert_eq!(measured.coverage, Coverage::Complete);
        assert_eq!(measured.tokens.total_tokens, Some(13));
    }
}
