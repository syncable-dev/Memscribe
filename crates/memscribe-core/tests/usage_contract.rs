use memscribe_core::usage::*;
use memscribe_core::{CaptureEvent, EventKind, ProjectRef, SourceKind, SourceLocation, Usage};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Fixtures {
    observations: BTreeMap<String, Value>,
    scenarios: Vec<Scenario>,
    invalid: Vec<Invalid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scenario {
    name: String,
    rows: Vec<String>,
    expected: Option<Vec<String>>,
    complete_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct Invalid {
    name: String,
    patch: serde_json::Map<String, Value>,
    error: String,
}

fn cases() -> Fixtures {
    serde_json::from_str(include_str!("../contracts/usage/v1/fixtures.json")).unwrap()
}

#[test]
fn shared_observations_round_trip_and_select_once_in_both_orders() {
    let schema: Value = serde_json::from_str(USAGE_SCHEMA).unwrap();
    assert_eq!(
        schema["properties"]["schemaVersion"]["const"],
        USAGE_SCHEMA_VERSION
    );
    assert_eq!(
        schema["properties"]["normalizerVersion"]["const"],
        NORMALIZER_VERSION
    );
    let fixtures = cases();
    let mut observations = BTreeMap::new();
    for (name, value) in fixtures.observations {
        let row =
            UsageObservation::decode(&value.to_string()).unwrap_or_else(|e| panic!("{name}: {e}"));
        let wire = serde_json::to_string(&row).unwrap();
        assert_eq!(UsageObservation::decode(&wire).unwrap(), row, "{name}");
        observations.insert(name, row);
    }
    for case in fixtures.scenarios {
        let mut rows: Vec<_> = case.rows.iter().map(|k| observations[k].clone()).collect();
        for _ in 0..2 {
            rows.reverse();
            let result = select_usage(&rows);
            if let Some(expected) = &case.expected {
                let selected = result.unwrap();
                assert_eq!(selected.len(), expected.len(), "{}", case.name);
                for k in expected {
                    assert!(selected.contains(&&observations[k]), "{}", case.name);
                }
                let totals: Vec<_> = selected
                    .iter()
                    .filter(|r| r.coverage == Coverage::Complete)
                    .map(|r| r.tokens.total_tokens.unwrap())
                    .collect();
                let sum = (!totals.is_empty()).then(|| totals.iter().sum::<u64>());
                assert_eq!(sum, case.complete_tokens, "{}", case.name);
            } else {
                assert_eq!(result, Err(UsageError::Conflict), "{}", case.name);
            }
        }
    }
}

#[test]
fn shared_invalid_observations_fail_closed() {
    let fixtures = cases();
    for case in fixtures.invalid {
        let mut row = fixtures.observations["ordinary"].clone();
        row.as_object_mut().unwrap().extend(case.patch);
        let error = match case.error.as_str() {
            "invalid" => UsageError::Invalid,
            "unsupported_version" => UsageError::UnsupportedVersion,
            other => panic!("unexpected error code {other}"),
        };
        assert_eq!(
            UsageObservation::decode(&row.to_string()),
            Err(error),
            "{}",
            case.name
        );
    }
}

#[test]
fn projection_is_scoped_numeric_and_independent_of_decisions() {
    let mut event = CaptureEvent {
        schema_version: 1,
        source: SourceKind::ClaudeCode,
        session_id: "session".into(),
        seq: 1,
        event_id: "event".into(),
        parent_id: None,
        timestamp: time::OffsetDateTime::UNIX_EPOCH,
        project: ProjectRef::from_cwd("private-path"),
        provenance: SourceLocation::new("private-file", 1, 1),
        kind: EventKind::AssistantTurn {
            text: "private-body".into(),
            thinking: Some("private-reasoning".into()),
            model: Some("model-a".into()),
            usage: Some(Usage {
                input_tokens: Some(10),
                output_tokens: Some(2),
                cache_read_tokens: Some(7),
                cache_creation_tokens: Some(1),
            }),
            parts: vec![],
        },
    };
    let context = UsageContext {
        workspace_id: "workspace".into(),
        ..Default::default()
    };
    let project = |e: &CaptureEvent| {
        UsageObservation::from_capture(e, context.clone())
            .unwrap()
            .unwrap()
    };
    let row = project(&event);
    assert_eq!(row.tokens.total_tokens, Some(20));
    assert!(!serde_json::to_string(&row).unwrap().contains("private"));
    event.source = SourceKind::Gemini;
    let ambiguous = project(&event);
    assert_eq!(ambiguous.reason, Some(CoverageReason::UnknownBasis));
    assert_eq!(ambiguous.tokens.total_tokens, None);
    if let EventKind::AssistantTurn { usage, .. } = &mut event.kind {
        *usage = None;
    }
    assert_eq!(project(&event).coverage, Coverage::Unavailable);
}
