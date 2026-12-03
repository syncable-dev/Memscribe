//! Split a conversation's text into plain and marked runs, so the UI can show
//! which words tripped the commitment gate.

use memscribe_core::{CommitmentMarker, MarkerCategory};
use serde::Serialize;
use std::cmp::Reverse;
use std::ops::Range;

/// A run of conversation text, marked when a commitment marker matched it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Segment {
    /// The verbatim text of the run.
    pub text: String,
    /// The marker category that matched, for a marked run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<MarkerCategory>,
    /// The gate rule that matched, for a marked run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
}

/// Cut `text` into runs at its markers. Overlapping markers keep the one that
/// starts first (the longer, on a tie).
#[must_use]
pub fn segments(text: &str, markers: &[CommitmentMarker]) -> Vec<Segment> {
    let mut runs = Vec::new();
    let mut cursor = 0;
    for (range, marker) in marked_ranges(text, markers) {
        if range.start > cursor {
            runs.push(plain(&text[cursor..range.start]));
        }
        runs.push(Segment {
            text: text[range.clone()].to_string(),
            category: Some(marker.category),
            rule_id: Some(marker.rule_id.clone()),
        });
        cursor = range.end;
    }
    if cursor < text.len() || runs.is_empty() {
        runs.push(plain(&text[cursor..]));
    }
    runs
}

fn plain(text: &str) -> Segment {
    Segment {
        text: text.to_string(),
        category: None,
        rule_id: None,
    }
}

/// Each marker's byte range in `text`, sorted and with overlaps dropped.
fn marked_ranges<'m>(
    text: &str,
    markers: &'m [CommitmentMarker],
) -> Vec<(Range<usize>, &'m CommitmentMarker)> {
    let mut located: Vec<_> = markers
        .iter()
        .filter_map(|m| locate(text, m).map(|range| (range, m)))
        .collect();
    located.sort_by_key(|(range, _)| (range.start, Reverse(range.end)));

    let mut kept: Vec<(Range<usize>, &CommitmentMarker)> = Vec::new();
    for (range, marker) in located {
        let clear = kept.last().is_none_or(|(last, _)| range.start >= last.end);
        if clear {
            kept.push((range, marker));
        }
    }
    kept
}

/// Where a marker sits: at its recorded byte offset when the text there still
/// matches, else at the first place its words appear (an earlier redaction can
/// shift offsets).
fn locate(text: &str, marker: &CommitmentMarker) -> Option<Range<usize>> {
    let needle = marker.matched_text.as_str();
    if needle.is_empty() {
        return None;
    }
    let recorded = marker.offset..marker.offset + needle.len();
    if text.get(recorded.clone()) == Some(needle) {
        return Some(recorded);
    }
    text.find(needle).map(|start| start..start + needle.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(
        rule_id: &str,
        category: MarkerCategory,
        matched: &str,
        offset: usize,
    ) -> CommitmentMarker {
        CommitmentMarker {
            rule_id: rule_id.into(),
            category,
            matched_text: matched.into(),
            offset,
        }
    }

    fn plain(text: &str) -> Segment {
        Segment {
            text: text.into(),
            category: None,
            rule_id: None,
        }
    }

    fn marked(text: &str, category: MarkerCategory, rule_id: &str) -> Segment {
        Segment {
            text: text.into(),
            category: Some(category),
            rule_id: Some(rule_id.into()),
        }
    }

    #[test]
    fn text_without_markers_is_one_plain_run() {
        assert_eq!(
            segments("tidy the readme", &[]),
            vec![plain("tidy the readme")]
        );
    }

    #[test]
    fn each_marker_is_cut_out_at_its_offset() {
        let text = "Let's use Postgres instead of MySQL.";
        let markers = [
            marker(
                "rejection.instead_of",
                MarkerCategory::Rejection,
                "instead of",
                19,
            ),
            marker(
                "decision_verb.polite_select",
                MarkerCategory::DecisionVerb,
                "Let's use",
                0,
            ),
        ];

        assert_eq!(
            segments(text, &markers),
            vec![
                marked(
                    "Let's use",
                    MarkerCategory::DecisionVerb,
                    "decision_verb.polite_select"
                ),
                plain(" Postgres "),
                marked(
                    "instead of",
                    MarkerCategory::Rejection,
                    "rejection.instead_of"
                ),
                plain(" MySQL."),
            ]
        );
    }

    #[test]
    fn overlapping_markers_keep_the_one_that_starts_first() {
        let text = "Let's use Postgres";
        let markers = [
            marker("decision_verb.use", MarkerCategory::DecisionVerb, "use", 6),
            marker(
                "decision_verb.polite_select",
                MarkerCategory::DecisionVerb,
                "Let's use",
                0,
            ),
        ];

        assert_eq!(
            segments(text, &markers),
            vec![
                marked(
                    "Let's use",
                    MarkerCategory::DecisionVerb,
                    "decision_verb.polite_select"
                ),
                plain(" Postgres"),
            ]
        );
    }

    #[test]
    fn a_marker_whose_offset_drifted_is_found_by_its_text() {
        let text = "[REDACTED] — never use unwrap here";
        let markers = [marker(
            "ban.never_use",
            MarkerCategory::Ban,
            "never use",
            40,
        )];

        assert_eq!(
            segments(text, &markers),
            vec![
                plain("[REDACTED] — "),
                marked("never use", MarkerCategory::Ban, "ban.never_use"),
                plain(" unwrap here"),
            ]
        );
    }

    #[test]
    fn byte_offsets_into_multibyte_text_cut_on_the_right_characters() {
        let text = "Ça — always run fmt";
        let offset = text.find("always").unwrap();
        let markers = [marker(
            "imperative.always",
            MarkerCategory::Imperative,
            "always",
            offset,
        )];

        assert_eq!(
            segments(text, &markers),
            vec![
                plain("Ça — "),
                marked("always", MarkerCategory::Imperative, "imperative.always"),
                plain(" run fmt"),
            ]
        );
    }

    #[test]
    fn a_marker_absent_from_the_text_is_ignored() {
        let markers = [marker("ban.never", MarkerCategory::Ban, "never", 0)];

        assert_eq!(segments("ship it", &markers), vec![plain("ship it")]);
    }
}
