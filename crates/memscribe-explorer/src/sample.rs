//! Prepared nodes for tests, shaped like the pipeline's own output.

use memscribe_core::{
    BindingEdge, CodeEpisode, CommitmentMarker, ConversationSpan, DecisionOrigin, DecisionRecord,
    Diff, FactStatus, MarkerCategory, NodeId, PreparedNode, ProvRecord, Relation, SourceLocation,
};
use time::macros::datetime;
use time::OffsetDateTime;

pub const DECIDED_AT: OffsetDateTime = datetime!(2026-06-22 10:00 UTC);
pub const EDITED_AT: OffsetDateTime = datetime!(2026-06-22 10:00:03 UTC);

pub fn conversation(session: &str, seq: u64, text: &str) -> PreparedNode {
    PreparedNode::Conversation(ConversationSpan {
        session_id: session.into(),
        turn_range: seq..seq + 1,
        text: text.into(),
        markers: Vec::new(),
        fact_status: FactStatus::Observed,
        provenance: vec![SourceLocation::new(format!("/t/{session}.jsonl"), 0, 1)],
    })
}

/// A conversation whose `marked` words tripped a decision-verb marker.
pub fn marked_conversation(session: &str, seq: u64, text: &str, marked: &str) -> PreparedNode {
    let mut node = conversation(session, seq, text);
    if let PreparedNode::Conversation(span) = &mut node {
        span.markers.push(CommitmentMarker {
            rule_id: "decision_verb.use".into(),
            category: MarkerCategory::DecisionVerb,
            matched_text: marked.into(),
            offset: text.find(marked).unwrap_or(0),
        });
    }
    node
}

pub fn decision(seq: u64, epitome: &str) -> PreparedNode {
    decision_record(seq, epitome, |_| {})
}

pub fn ban(seq: u64, epitome: &str) -> PreparedNode {
    decision_record(seq, epitome, |r| r.is_ban = true)
}

/// A decision `memscribe git` mined from a commit.
pub fn git_decision(seq: u64, epitome: &str, at: OffsetDateTime) -> PreparedNode {
    decision_record(seq, epitome, |r| {
        r.origin = DecisionOrigin::GitCommit;
        r.timestamp = at;
        r.decided_by = Some("Ada <ada@example.com>".into());
    })
}

fn decision_record(
    seq: u64,
    epitome: &str,
    shape: impl FnOnce(&mut DecisionRecord),
) -> PreparedNode {
    let mut record = DecisionRecord {
        epitome: epitome.into(),
        considered_options: Vec::new(),
        is_ban: false,
        superseded_by: None,
        confirmation: None,
        source_span: seq..seq + 1,
        fact_status: FactStatus::Observed,
        timestamp: DECIDED_AT,
        decided_by: None,
        origin: DecisionOrigin::default(),
        repo_identity: None,
        adr_key: None,
        governance: None,
        stand: None,
        commit_message: None,
    };
    shape(&mut record);
    PreparedNode::Decision(record)
}

pub fn episode(episode_id: &str, path: &str) -> PreparedNode {
    PreparedNode::Episode(CodeEpisode {
        path: path.into(),
        diff: Diff::for_path(path),
        git: None,
        episode_id: episode_id.into(),
        narration: None,
    })
}

/// An edit that replaced one line.
pub fn one_line_edit(episode_id: &str, path: &str, narration: &str) -> PreparedNode {
    let mut node = episode(episode_id, path);
    if let PreparedNode::Episode(e) = &mut node {
        e.diff.unified = Some("-old line\n+new line".into());
        e.diff.added_lines = 1;
        e.diff.removed_lines = 1;
        e.narration = Some(narration.into());
    }
    node
}

pub fn binding(from: &str, to: &str, session: &str) -> PreparedNode {
    binding_at(from, to, session, DECIDED_AT)
}

/// A binding whose decision was made at `t_use`.
pub fn binding_at(from: &str, to: &str, session: &str, t_use: OffsetDateTime) -> PreparedNode {
    PreparedNode::Binding(BindingEdge {
        from: NodeId::new(from),
        to: NodeId::new(to),
        relation: Relation::Produced,
        prov: ProvRecord {
            used_session: session.into(),
            used_decision: Some(NodeId::new(from)),
            was_generated_by_session: session.into(),
            t_use,
            t_gen: EDITED_AT.max(t_use),
        },
        fact_status: FactStatus::DeterministicallyDerived,
        correlation: None,
    })
}
