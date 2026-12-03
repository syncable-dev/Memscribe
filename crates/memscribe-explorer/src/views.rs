//! What the JSON API returns: compact summaries for lists, and full detail
//! with every link resolved for a single node.

use crate::catalog::{
    known_time, Catalog, ConversationEntry, DecisionEntry, EpisodeEntry, SessionEntry, SessionKind,
};
use crate::highlight::{segments, Segment};
use memscribe_core::{
    BindingEdge, CorrelationTuple, DecisionOrigin, DecisionRecord, MarkerCategory, Opt, Relation,
    StandKind,
};
use serde::Serialize;
use std::collections::BTreeMap;
use time::OffsetDateTime;

/// How much of a conversation a list shows.
const CONVERSATION_PREVIEW_CHARS: usize = 600;
/// How much of an agent's narration a list shows.
const NARRATION_PREVIEW_CHARS: usize = 280;
/// How much of a session's first words its title shows.
const TITLE_CHARS: usize = 160;
/// The most lines a synthesized new-file diff shows.
const NEW_FILE_DIFF_LINES: usize = 2_000;

/// A decision, as a list shows it.
#[derive(Debug, Serialize)]
pub struct DecisionSummary<'a> {
    pub id: &'a str,
    pub session: &'a str,
    pub epitome: &'a str,
    #[serde(with = "time::serde::rfc3339::option")]
    pub timestamp: Option<OffsetDateTime>,
    pub origin: DecisionOrigin,
    pub is_ban: bool,
    pub stand: Option<StandKind>,
    pub decided_by: Option<&'a str>,
    pub options: &'a [Opt],
    pub edit_count: usize,
    pub doc_state: Option<&'a str>,
}

impl<'a> DecisionSummary<'a> {
    #[must_use]
    pub fn of(catalog: &'a Catalog, entry: &'a DecisionEntry) -> DecisionSummary<'a> {
        let record = &entry.record;
        DecisionSummary {
            id: &entry.id,
            session: &entry.session,
            epitome: &record.epitome,
            timestamp: known_time(record.timestamp),
            origin: record.origin,
            is_ban: record.is_ban,
            stand: record.stand.as_ref().map(|s| s.kind),
            decided_by: record.decided_by.as_deref(),
            options: &record.considered_options,
            edit_count: catalog.edits_of(&entry.id).len(),
            doc_state: record.governance.as_ref().map(|g| g.doc_state.as_str()),
        }
    }
}

/// A decision with what it changed and where it was said.
#[derive(Debug, Serialize)]
pub struct DecisionDetail<'a> {
    #[serde(flatten)]
    pub summary: DecisionSummary<'a>,
    pub record: &'a DecisionRecord,
    pub edits: Vec<EpisodeSummary<'a>>,
    pub conversation: Option<ConversationView<'a>>,
}

impl<'a> DecisionDetail<'a> {
    #[must_use]
    pub fn of(catalog: &'a Catalog, entry: &'a DecisionEntry) -> DecisionDetail<'a> {
        DecisionDetail {
            summary: DecisionSummary::of(catalog, entry),
            record: &entry.record,
            edits: catalog
                .edits_of(&entry.id)
                .into_iter()
                .map(|e| EpisodeSummary::of(catalog, e))
                .collect(),
            conversation: catalog
                .source_conversation(entry)
                .map(|c| ConversationView::full(catalog, c)),
        }
    }
}

/// A conversation span, cut into marked runs.
#[derive(Debug, Serialize)]
pub struct ConversationView<'a> {
    pub id: &'a str,
    pub session: &'a str,
    pub turn_start: u64,
    pub turn_end: u64,
    pub segments: Vec<Segment>,
    pub categories: Vec<MarkerCategory>,
    pub truncated: bool,
    pub transcript: Option<String>,
    pub edit_count: usize,
}

impl<'a> ConversationView<'a> {
    /// The whole span.
    #[must_use]
    pub fn full(catalog: &'a Catalog, entry: &'a ConversationEntry) -> ConversationView<'a> {
        Self::cut(catalog, entry, usize::MAX)
    }

    /// The span's opening, for a list.
    #[must_use]
    pub fn preview(catalog: &'a Catalog, entry: &'a ConversationEntry) -> ConversationView<'a> {
        Self::cut(catalog, entry, CONVERSATION_PREVIEW_CHARS)
    }

    fn cut(catalog: &'a Catalog, entry: &'a ConversationEntry, max_chars: usize) -> Self {
        let span = &entry.span;
        let (text, truncated) = excerpt(&span.text, max_chars);
        ConversationView {
            id: &entry.id,
            session: &span.session_id,
            turn_start: span.turn_range.start,
            turn_end: span.turn_range.end,
            segments: segments(text, &span.markers),
            categories: distinct_categories(&span.markers),
            truncated,
            transcript: span
                .provenance
                .first()
                .map(|p| format!("{}:{}", p.file.display(), p.line_no)),
            edit_count: catalog.edits_of(&entry.id).len(),
        }
    }
}

fn distinct_categories(markers: &[memscribe_core::CommitmentMarker]) -> Vec<MarkerCategory> {
    let mut categories: Vec<MarkerCategory> = Vec::new();
    for m in markers {
        if !categories.contains(&m.category) {
            categories.push(m.category);
        }
    }
    categories
}

/// An edit, as a list shows it.
#[derive(Debug, Serialize)]
pub struct EpisodeSummary<'a> {
    pub id: &'a str,
    pub session: &'a str,
    pub path: String,
    pub added: u32,
    pub removed: u32,
    pub sha: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub narration: Option<&'a str>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub generated_at: Option<OffsetDateTime>,
    pub source_count: usize,
    pub has_diff: bool,
}

impl<'a> EpisodeSummary<'a> {
    #[must_use]
    pub fn of(catalog: &'a Catalog, entry: &'a EpisodeEntry) -> EpisodeSummary<'a> {
        let episode = &entry.episode;
        let git = episode.git.as_ref();
        EpisodeSummary {
            id: &entry.id,
            session: &entry.session,
            path: episode.path.display().to_string(),
            added: episode.diff.added_lines,
            removed: episode.diff.removed_lines,
            sha: git.map(|g| g.sha.as_str()),
            branch: git.and_then(|g| g.branch.as_deref()),
            narration: episode
                .narration
                .as_deref()
                .map(|n| excerpt(n, NARRATION_PREVIEW_CHARS).0),
            generated_at: entry.generated_at,
            source_count: catalog.bindings_into(&entry.id).count(),
            has_diff: episode.diff.unified.is_some() || episode.diff.new.is_some(),
        }
    }
}

/// An edit with its diff and the decisions and words behind it.
#[derive(Debug, Serialize)]
pub struct EpisodeDetail<'a> {
    #[serde(flatten)]
    pub summary: EpisodeSummary<'a>,
    pub narration_full: Option<&'a str>,
    pub diff: Option<String>,
    pub sources: Vec<SourceLink<'a>>,
}

impl<'a> EpisodeDetail<'a> {
    #[must_use]
    pub fn of(catalog: &'a Catalog, entry: &'a EpisodeEntry) -> EpisodeDetail<'a> {
        EpisodeDetail {
            summary: EpisodeSummary::of(catalog, entry),
            narration_full: entry.episode.narration.as_deref(),
            diff: displayable_diff(entry),
            sources: catalog
                .bindings_into(&entry.id)
                .map(|b| SourceLink::of(catalog, b))
                .collect(),
        }
    }
}

/// The unified diff as captured, or, for a file written whole, its lines as
/// additions.
fn displayable_diff(entry: &EpisodeEntry) -> Option<String> {
    let diff = &entry.episode.diff;
    if let Some(unified) = &diff.unified {
        return Some(unified.clone());
    }
    let written = diff.new.as_deref()?;
    let lines: Vec<String> = written
        .lines()
        .take(NEW_FILE_DIFF_LINES)
        .map(|line| format!("+{line}"))
        .collect();
    Some(lines.join("\n"))
}

/// One binding into an edit, with the node it comes from.
#[derive(Debug, Serialize)]
pub struct SourceLink<'a> {
    pub from: &'a str,
    pub relation: Relation,
    #[serde(with = "time::serde::rfc3339")]
    pub t_use: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub t_gen: OffsetDateTime,
    pub correlation: Option<&'a CorrelationTuple>,
    pub decision: Option<DecisionSummary<'a>>,
    pub conversation: Option<ConversationView<'a>>,
}

impl<'a> SourceLink<'a> {
    fn of(catalog: &'a Catalog, binding: &'a BindingEdge) -> SourceLink<'a> {
        let from = binding.from.as_str();
        SourceLink {
            from,
            relation: binding.relation,
            t_use: binding.prov.t_use,
            t_gen: binding.prov.t_gen,
            correlation: binding.correlation.as_ref(),
            decision: catalog
                .decision(from)
                .map(|d| DecisionSummary::of(catalog, d)),
            conversation: catalog
                .conversation(from)
                .map(|c| ConversationView::preview(catalog, c)),
        }
    }
}

/// Every edit to one path, summed.
#[derive(Debug, Serialize)]
pub struct FileSummary {
    pub path: String,
    pub edits: usize,
    pub added: u64,
    pub removed: u64,
    pub decisions: usize,
    pub sessions: usize,
    #[serde(skip)]
    pub last_position: usize,
}

/// Sum every edit by the path it touched, most-edited first.
#[must_use]
pub fn files_of(catalog: &Catalog) -> Vec<FileSummary> {
    let mut by_path: BTreeMap<String, FileTally> = BTreeMap::new();
    for entry in catalog.episodes() {
        let path = entry.episode.path.display().to_string();
        by_path.entry(path).or_default().count(catalog, entry);
    }
    let mut files: Vec<FileSummary> = by_path
        .into_iter()
        .map(|(path, tally)| tally.into_summary(path))
        .collect();
    files.sort_by(|a, b| b.edits.cmp(&a.edits).then_with(|| a.path.cmp(&b.path)));
    files
}

#[derive(Default)]
struct FileTally {
    edits: usize,
    added: u64,
    removed: u64,
    decisions: std::collections::BTreeSet<String>,
    sessions: std::collections::BTreeSet<String>,
    last_position: usize,
}

impl FileTally {
    fn count(&mut self, catalog: &Catalog, entry: &EpisodeEntry) {
        self.edits += 1;
        self.added += u64::from(entry.episode.diff.added_lines);
        self.removed += u64::from(entry.episode.diff.removed_lines);
        self.sessions.insert(entry.session.clone());
        self.last_position = self.last_position.max(entry.position);
        let deciders = catalog
            .bindings_into(&entry.id)
            .filter(|b| catalog.decision(b.from.as_str()).is_some())
            .map(|b| b.from.to_string());
        self.decisions.extend(deciders);
    }

    fn into_summary(self, path: String) -> FileSummary {
        FileSummary {
            path,
            edits: self.edits,
            added: self.added,
            removed: self.removed,
            decisions: self.decisions.len(),
            sessions: self.sessions.len(),
            last_position: self.last_position,
        }
    }
}

/// A session, as a list shows it.
#[derive(Debug, Serialize)]
pub struct SessionSummary<'a> {
    pub id: &'a str,
    pub kind: SessionKind,
    pub title: Option<&'a str>,
    pub transcript: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub started_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub ended_at: Option<OffsetDateTime>,
    pub conversations: usize,
    pub decisions: usize,
    pub episodes: usize,
}

impl<'a> SessionSummary<'a> {
    #[must_use]
    pub fn of(entry: &'a SessionEntry) -> SessionSummary<'a> {
        SessionSummary {
            id: &entry.id,
            kind: entry.kind,
            title: entry.title.as_deref().map(|t| excerpt(t, TITLE_CHARS).0),
            transcript: entry.transcript.as_ref().map(|p| p.display().to_string()),
            started_at: entry.started_at,
            ended_at: entry.ended_at,
            conversations: entry.conversations,
            decisions: entry.decisions,
            episodes: entry.episodes,
        }
    }
}

/// One step of a session's story.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimelineItem<'a> {
    Conversation(ConversationView<'a>),
    Decision(DecisionSummary<'a>),
    Episode(EpisodeSummary<'a>),
}

/// A session with everything it holds, in the order it was captured.
#[derive(Debug, Serialize)]
pub struct SessionDetail<'a> {
    #[serde(flatten)]
    pub summary: SessionSummary<'a>,
    pub timeline: Vec<TimelineItem<'a>>,
    pub timeline_total: usize,
}

impl<'a> SessionDetail<'a> {
    #[must_use]
    pub fn of(catalog: &'a Catalog, entry: &'a SessionEntry, max_items: usize) -> Self {
        let mut steps: Vec<(usize, TimelineItem<'a>)> = Vec::new();
        let in_session = |session: &str| session == entry.id;
        for c in catalog
            .conversations()
            .iter()
            .filter(|c| in_session(&c.span.session_id))
        {
            steps.push((
                c.position,
                TimelineItem::Conversation(ConversationView::full(catalog, c)),
            ));
        }
        for d in catalog
            .decisions()
            .iter()
            .filter(|d| in_session(&d.session))
        {
            steps.push((
                d.position,
                TimelineItem::Decision(DecisionSummary::of(catalog, d)),
            ));
        }
        for e in catalog.episodes().iter().filter(|e| in_session(&e.session)) {
            steps.push((
                e.position,
                TimelineItem::Episode(EpisodeSummary::of(catalog, e)),
            ));
        }
        steps.sort_by_key(|(position, _)| *position);
        let timeline_total = steps.len();
        SessionDetail {
            summary: SessionSummary::of(entry),
            timeline: steps
                .into_iter()
                .take(max_items)
                .map(|(_, item)| item)
                .collect(),
            timeline_total,
        }
    }
}

/// At most `max_chars` characters of `text`, and whether any were dropped.
#[must_use]
pub fn excerpt(text: &str, max_chars: usize) -> (&str, bool) {
    match text.char_indices().nth(max_chars) {
        Some((cut, _)) => (&text[..cut], true),
        None => (text, false),
    }
}

#[cfg(test)]
mod tests {
    use super::excerpt;

    #[test]
    fn an_excerpt_cuts_on_a_character_boundary() {
        assert_eq!(excerpt("Ça va", 2), ("Ça", true));
        assert_eq!(excerpt("short", 10), ("short", false));
    }
}
