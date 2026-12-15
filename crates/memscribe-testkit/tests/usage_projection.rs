//! Exercise the real transcript readers, including inputs without decisions.
use memscribe_core::usage::{Coverage, UsageContext, UsageObservation};
use memscribe_core::{EventKind, SourceKind};
use memscribe_testkit::{golden::discover_cases, parse_events};
use std::collections::BTreeMap;

#[test]
fn native_usage_corpus_replays_without_text_or_invalid_observations() {
    use memscribe_adapters::usage::capture_usage;
    let context = UsageContext {
        workspace_id: "fixture".into(),
        ..Default::default()
    };
    let mut sources = BTreeMap::new();
    for case in discover_cases() {
        let kind = SourceKind::parse(&case.tool).unwrap();
        let adapter = memscribe_adapters::adapter_for(kind).unwrap();
        let input =
            memscribe_testkit::records_for(kind, &case.read_input().unwrap(), &case.input_path());
        let read = || {
            capture_usage(
                adapter.as_ref(),
                &input,
                &context,
                &mut Default::default(),
                false,
            )
            .unwrap()
            .observations
        };
        let rows = read();
        assert_eq!(rows, read());
        for row in rows {
            let wire = serde_json::to_string(&row).unwrap();
            assert_eq!(UsageObservation::decode(&wire).unwrap(), row);
            let counts = sources.entry(row.source.harness).or_insert([0usize; 3]);
            counts[match row.coverage {
                Coverage::Complete => 0,
                Coverage::Partial => 1,
                Coverage::Unavailable => 2,
            }] += 1;
        }
    }
    assert!(sources.values().any(|c| c[0] > 0));
    assert!(sources.values().any(|c| c[2] > 0));
    eprintln!("Native complete, partial and unavailable by adapter {sources:?}");
}

#[test]
fn every_assistant_in_the_golden_corpus_projects_to_valid_usage() {
    let context = UsageContext {
        workspace_id: "fixture".into(),
        ..Default::default()
    };
    let mut sources = BTreeMap::new();
    for case in discover_cases() {
        let kind = SourceKind::parse(&case.tool).unwrap();
        for event in parse_events(kind, &case.read_input().unwrap(), &case.input_path()) {
            let result = UsageObservation::from_capture(&event, context.clone())
                .unwrap_or_else(|e| panic!("{case:?}, event {}: {e}", event.seq));
            assert_eq!(
                result.is_some(),
                matches!(event.kind, EventKind::AssistantTurn { .. })
            );
            if let Some(row) = result {
                let wire = serde_json::to_string(&row).unwrap();
                assert_eq!(UsageObservation::decode(&wire).unwrap(), row);
                let counts = sources.entry(row.source.harness).or_insert([0usize; 3]);
                counts[match row.coverage {
                    Coverage::Complete => 0,
                    Coverage::Partial => 1,
                    Coverage::Unavailable => 2,
                }] += 1;
            }
        }
    }
    assert!(sources.values().any(|c| c[0] > 0));
    assert!(sources.values().any(|c| c[2] > 0));
    eprintln!("Complete, partial and unavailable by adapter: {sources:?}");
}
