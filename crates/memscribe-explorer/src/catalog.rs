//! The catalog: every captured node under a stable id, the session it belongs
//! to, and the links bindings draw between decisions, conversations and edits.

use memscribe_core::{BindingEdge, CodeEpisode, ConversationSpan, DecisionRecord, PreparedNode};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use time::OffsetDateTime;

/// The session a node is filed under when nothing names one.
pub const UNKNOWN_SESSION: &str = "unknown";

/// A decision and where it sits.
#[derive(Debug)]
pub struct DecisionEntry {
    /// The id bindings use for it (`decision:<session>:<seq>`).
    pub id: String,
    /// The session it was made in.
    pub session: String,
    /// Its index in the store's node stream.
    pub position: usize,
    /// The record itself.
    pub record: DecisionRecord,
}

/// A gated conversation span and where it sits.
#[derive(Debug)]
pub struct ConversationEntry {
    /// The id bindings use for it (`conversation:<session>:<seq>`).
    pub id: String,
    /// Its index in the store's node stream.
    pub position: usize,
    /// The span itself.
    pub span: ConversationSpan,
}

/// A code edit and where it sits.
#[derive(Debug)]
pub struct EpisodeEntry {
    /// The id bindings use for it (`episode:<episode_id>`).
    pub id: String,
    /// The session that generated it.
    pub session: String,
    /// When it was generated, from the earliest binding that produced it.
    pub generated_at: Option<OffsetDateTime>,
    /// Its index in the store's node stream.
    pub position: usize,
    /// The episode itself.
    pub episode: CodeEpisode,
}

/// Whether a session is an agent conversation or a mined git commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    /// An AI coding agent's transcript.
    Agent,
    /// A commit `memscribe git` mined.
    GitCommit,
}

/// One session's footprint in the store.
#[derive(Debug)]
pub struct SessionEntry {
    /// The tool-native session id.
    pub id: String,
    /// Agent transcript or git commit.
    pub kind: SessionKind,
    /// The first words of the session: its first conversation, or a commit's decision.
    pub title: Option<String>,
    /// The transcript file its first conversation came from.
    pub transcript: Option<PathBuf>,
    /// The earliest known time in the session.
    pub started_at: Option<OffsetDateTime>,
    /// The latest known time in the session.
    pub ended_at: Option<OffsetDateTime>,
    /// The stream index of its last node.
    pub last_position: usize,
    /// How many conversation spans it holds.
    pub conversations: usize,
    /// How many decisions it holds.
    pub decisions: usize,
    /// How many edits it holds.
    pub episodes: usize,
}

/// Every node of a store, indexed.
///
/// Prepared nodes carry no ids of their own; bindings name them by the ids the
/// segmenter assigned (`decision:<session>:<seq>`, `conversation:<session>:<seq>`,
/// `episode:<episode_id>`). The catalog rebuilds those ids so every binding
/// resolves to the node it names. A node re-emitted verbatim (an NDJSON store
/// written twice) is listed once.
#[derive(Debug, Default)]
pub struct Catalog {
    decisions: Vec<DecisionEntry>,
    conversations: Vec<ConversationEntry>,
    episodes: Vec<EpisodeEntry>,
    bindings: Vec<BindingEdge>,
    sessions: Vec<SessionEntry>,
    by_id: HashMap<String, NodeRef>,
    bindings_from: HashMap<String, Vec<usize>>,
}

/// Where an id points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeRef {
    /// An index into [`Catalog::decisions`].
    Decision(usize),
    /// An index into [`Catalog::conversations`].
    Conversation(usize),
    /// An index into [`Catalog::episodes`].
    Episode(usize),
}

impl Catalog {
    /// Index a store's node stream.
    #[must_use]
    pub fn build(nodes: Vec<PreparedNode>) -> Catalog {
        let (bindings, others): (Vec<_>, Vec<_>) = nodes
            .into_iter()
            .enumerate()
            .partition(|(_, node)| matches!(node, PreparedNode::Binding(_)));
        let bindings = distinct_bindings(bindings.into_iter().map(|(_, node)| node));

        let mut builder = CatalogBuilder::new(&bindings);
        for (position, node) in others {
            builder.add(position, node);
        }
        builder.finish(bindings)
    }

    /// Every decision, in stream order.
    #[must_use]
    pub fn decisions(&self) -> &[DecisionEntry] {
        &self.decisions
    }

    /// Every conversation span, in stream order.
    #[must_use]
    pub fn conversations(&self) -> &[ConversationEntry] {
        &self.conversations
    }

    /// Every edit, in stream order.
    #[must_use]
    pub fn episodes(&self) -> &[EpisodeEntry] {
        &self.episodes
    }

    /// Every distinct binding.
    #[must_use]
    pub fn bindings(&self) -> &[BindingEdge] {
        &self.bindings
    }

    /// Every session, most recent first.
    #[must_use]
    pub fn sessions(&self) -> &[SessionEntry] {
        &self.sessions
    }

    /// What an id points to.
    #[must_use]
    pub fn find(&self, id: &str) -> Option<NodeRef> {
        self.by_id.get(id).copied()
    }

    /// The decision with this id.
    #[must_use]
    pub fn decision(&self, id: &str) -> Option<&DecisionEntry> {
        match self.find(id)? {
            NodeRef::Decision(i) => self.decisions.get(i),
            _ => None,
        }
    }

    /// The conversation span with this id.
    #[must_use]
    pub fn conversation(&self, id: &str) -> Option<&ConversationEntry> {
        match self.find(id)? {
            NodeRef::Conversation(i) => self.conversations.get(i),
            _ => None,
        }
    }

    /// The edit with this id.
    #[must_use]
    pub fn episode(&self, id: &str) -> Option<&EpisodeEntry> {
        match self.find(id)? {
            NodeRef::Episode(i) => self.episodes.get(i),
            _ => None,
        }
    }

    /// The session with this id.
    #[must_use]
    pub fn session(&self, id: &str) -> Option<&SessionEntry> {
        self.sessions.iter().find(|s| s.id == id)
    }

    /// The bindings that lead into an edit.
    pub fn bindings_into<'a>(
        &'a self,
        episode_id: &'a str,
    ) -> impl Iterator<Item = &'a BindingEdge> {
        self.bindings
            .iter()
            .filter(move |b| b.to.as_str() == episode_id)
    }

    /// The edits a decision or conversation produced, in stream order.
    #[must_use]
    pub fn edits_of(&self, source_id: &str) -> Vec<&EpisodeEntry> {
        let mut edits: Vec<&EpisodeEntry> = self
            .bindings_from
            .get(source_id)
            .into_iter()
            .flatten()
            .filter_map(|&i| self.episode(self.bindings[i].to.as_str()))
            .collect();
        edits.sort_by_key(|e| e.position);
        edits.dedup_by_key(|e| e.position);
        edits
    }

    /// The conversation span a decision was parsed from.
    #[must_use]
    pub fn source_conversation(&self, decision: &DecisionEntry) -> Option<&ConversationEntry> {
        let start = decision.record.source_span.start;
        self.conversation(&format!("conversation:{}:{start}", decision.session))
    }
}

/// The first binding of each `(from, to, relation)`: the identity the SQLite
/// sink keys bindings by.
fn distinct_bindings(nodes: impl Iterator<Item = PreparedNode>) -> Vec<BindingEdge> {
    let mut seen = HashSet::new();
    nodes
        .filter_map(|node| match node {
            PreparedNode::Binding(b) => Some(b),
            _ => None,
        })
        .filter(|b| seen.insert((b.from.clone(), b.to.clone(), format!("{:?}", b.relation))))
        .collect()
}

/// A `<kind>:<session>:<seq>[:a<n>]` id, split.
struct TurnId<'a> {
    session: &'a str,
    seq: u64,
}

impl<'a> TurnId<'a> {
    fn parse(id: &'a str, kind: &str) -> Option<TurnId<'a>> {
        let rest = id.strip_prefix(kind)?.strip_prefix(':')?;
        let (session, seq) = without_answer_suffix(rest).rsplit_once(':')?;
        Some(TurnId {
            session,
            seq: seq.parse().ok()?,
        })
    }
}

/// Drop the `:a<n>` the segmenter gives a turn's second and later decisions.
fn without_answer_suffix(rest: &str) -> &str {
    match rest.rsplit_once(':') {
        Some((head, tail)) if is_answer_ordinal(tail) => head,
        _ => rest,
    }
}

fn is_answer_ordinal(tail: &str) -> bool {
    tail.strip_prefix('a')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The sessions bindings name for each decision turn, keyed by the decision's
/// `(seq, time)`: a binding's `t_use` is the decision's own timestamp.
#[derive(Default)]
struct DecisionSessions(HashMap<(u64, OffsetDateTime), BTreeSet<String>>);

impl DecisionSessions {
    fn from_bindings(bindings: &[BindingEdge]) -> DecisionSessions {
        let mut sessions = DecisionSessions::default();
        for b in bindings {
            if let Some(turn) = TurnId::parse(b.from.as_str(), "decision") {
                sessions
                    .0
                    .entry((turn.seq, b.prov.t_use))
                    .or_default()
                    .insert(turn.session.to_string());
            }
        }
        sessions
    }

    /// The session a decision belongs to: the one its bindings name, else the
    /// session of the stream around it.
    fn resolve(&self, record: &DecisionRecord, context: Option<&str>) -> Option<String> {
        let named = self.0.get(&(record.source_span.start, record.timestamp));
        match named {
            Some(sessions) if sessions.len() == 1 => sessions.first().cloned(),
            Some(sessions) => context
                .filter(|c| sessions.contains(*c))
                .map(str::to_string)
                .or_else(|| sessions.first().cloned()),
            None => context.map(str::to_string),
        }
    }
}

/// Who generated an edit and when, per the earliest binding into it.
struct EpisodeOrigin {
    session: String,
    generated_at: OffsetDateTime,
}

fn episode_origins(bindings: &[BindingEdge]) -> HashMap<String, EpisodeOrigin> {
    let mut origins: HashMap<String, EpisodeOrigin> = HashMap::new();
    for b in bindings
        .iter()
        .filter(|b| b.to.as_str().starts_with("episode:"))
    {
        let earlier = origins
            .get(b.to.as_str())
            .is_none_or(|o| b.prov.t_gen < o.generated_at);
        if earlier {
            let origin = EpisodeOrigin {
                session: b.prov.was_generated_by_session.clone(),
                generated_at: b.prov.t_gen,
            };
            origins.insert(b.to.to_string(), origin);
        }
    }
    origins
}

struct CatalogBuilder {
    decision_sessions: DecisionSessions,
    episode_origins: HashMap<String, EpisodeOrigin>,
    stream_session: Option<String>,
    catalog: Catalog,
}

impl CatalogBuilder {
    fn new(bindings: &[BindingEdge]) -> CatalogBuilder {
        CatalogBuilder {
            decision_sessions: DecisionSessions::from_bindings(bindings),
            episode_origins: episode_origins(bindings),
            stream_session: None,
            catalog: Catalog::default(),
        }
    }

    fn add(&mut self, position: usize, node: PreparedNode) {
        match node {
            PreparedNode::Conversation(span) => self.add_conversation(position, span),
            PreparedNode::Decision(record) => self.add_decision(position, record),
            PreparedNode::Episode(episode) => self.add_episode(position, episode),
            PreparedNode::Binding(_) => {}
        }
    }

    fn add_conversation(&mut self, position: usize, span: ConversationSpan) {
        self.stream_session = Some(span.session_id.clone());
        let base = format!("conversation:{}:{}", span.session_id, span.turn_range.start);
        let catalog = &self.catalog;
        let claimed = claim_id(
            &catalog.by_id,
            base,
            |found| matches!(found, NodeRef::Conversation(i) if catalog.conversations[i].span == span),
        );
        if let Some(id) = claimed {
            let index = NodeRef::Conversation(self.catalog.conversations.len());
            self.catalog.by_id.insert(id.clone(), index);
            self.catalog
                .conversations
                .push(ConversationEntry { id, position, span });
        }
    }

    fn add_decision(&mut self, position: usize, record: DecisionRecord) {
        let resolved = self
            .decision_sessions
            .resolve(&record, self.stream_session.as_deref());
        if resolved.is_some() {
            self.stream_session.clone_from(&resolved);
        }
        let session = resolved.unwrap_or_else(|| UNKNOWN_SESSION.to_string());
        let base = format!("decision:{session}:{}", record.source_span.start);
        let catalog = &self.catalog;
        let claimed = claim_id(
            &catalog.by_id,
            base,
            |found| matches!(found, NodeRef::Decision(i) if catalog.decisions[i].record == record),
        );
        if let Some(id) = claimed {
            let index = NodeRef::Decision(self.catalog.decisions.len());
            self.catalog.by_id.insert(id.clone(), index);
            let entry = DecisionEntry {
                id,
                session,
                position,
                record,
            };
            self.catalog.decisions.push(entry);
        }
    }

    fn add_episode(&mut self, position: usize, episode: CodeEpisode) {
        let base = format!("episode:{}", episode.episode_id);
        let origin = self.episode_origins.get(&base);
        let session = origin
            .map(|o| o.session.clone())
            .or_else(|| self.stream_session.clone())
            .unwrap_or_else(|| UNKNOWN_SESSION.to_string());
        let generated_at = origin.map(|o| o.generated_at);
        let catalog = &self.catalog;
        let claimed = claim_id(
            &catalog.by_id,
            base,
            |found| matches!(found, NodeRef::Episode(i) if catalog.episodes[i].episode == episode),
        );
        if let Some(id) = claimed {
            let index = NodeRef::Episode(self.catalog.episodes.len());
            self.catalog.by_id.insert(id.clone(), index);
            let entry = EpisodeEntry {
                id,
                session,
                generated_at,
                position,
                episode,
            };
            self.catalog.episodes.push(entry);
        }
    }

    fn finish(mut self, bindings: Vec<BindingEdge>) -> Catalog {
        for (i, b) in bindings.iter().enumerate() {
            self.catalog
                .bindings_from
                .entry(b.from.to_string())
                .or_default()
                .push(i);
        }
        self.catalog.bindings = bindings;
        self.catalog.sessions = summarize_sessions(&self.catalog);
        self.catalog
    }
}

/// The first free id of `base`, `base:a1`, `base:a2`, … — or `None` when one
/// of them already holds this very node (a verbatim re-emit).
fn claim_id(
    by_id: &HashMap<String, NodeRef>,
    base: String,
    holds_same_node: impl Fn(NodeRef) -> bool,
) -> Option<String> {
    for ordinal in 0.. {
        let candidate = match ordinal {
            0 => base.clone(),
            n => format!("{base}:a{n}"),
        };
        match by_id.get(&candidate) {
            None => return Some(candidate),
            Some(&found) if holds_same_node(found) => return None,
            Some(_) => {}
        }
    }
    None
}

/// A decision timestamp of the Unix epoch is the documented "unknown" fallback.
#[must_use]
pub fn known_time(t: OffsetDateTime) -> Option<OffsetDateTime> {
    (t != OffsetDateTime::UNIX_EPOCH).then_some(t)
}

fn summarize_sessions(catalog: &Catalog) -> Vec<SessionEntry> {
    let mut sessions: BTreeMap<&str, SessionEntry> = BTreeMap::new();
    for c in &catalog.conversations {
        let s = session_slot(&mut sessions, &c.span.session_id, c.position);
        s.conversations += 1;
        if s.title.is_none() {
            s.title = Some(c.span.text.clone());
        }
        if s.transcript.is_none() {
            s.transcript = c.span.provenance.first().map(|p| p.file.clone());
        }
    }
    for d in &catalog.decisions {
        let s = session_slot(&mut sessions, &d.session, d.position);
        s.decisions += 1;
        if s.kind == SessionKind::GitCommit && s.title.is_none() {
            s.title = Some(d.record.epitome.clone());
        }
        widen_span(s, known_time(d.record.timestamp));
    }
    for e in &catalog.episodes {
        let s = session_slot(&mut sessions, &e.session, e.position);
        s.episodes += 1;
        widen_span(s, e.generated_at);
    }
    let mut sessions: Vec<SessionEntry> = sessions.into_values().collect();
    sessions.sort_by(|a, b| {
        b.ended_at
            .cmp(&a.ended_at)
            .then(b.last_position.cmp(&a.last_position))
    });
    sessions
}

fn session_slot<'a, 'c>(
    sessions: &'a mut BTreeMap<&'c str, SessionEntry>,
    id: &'c str,
    position: usize,
) -> &'a mut SessionEntry {
    let slot = sessions.entry(id).or_insert_with(|| SessionEntry {
        id: id.to_string(),
        kind: session_kind(id),
        title: None,
        transcript: None,
        started_at: None,
        ended_at: None,
        last_position: position,
        conversations: 0,
        decisions: 0,
        episodes: 0,
    });
    slot.last_position = slot.last_position.max(position);
    slot
}

/// `memscribe git` files every commit under a `git:<sha>` session.
fn session_kind(id: &str) -> SessionKind {
    if id.starts_with("git:") {
        SessionKind::GitCommit
    } else {
        SessionKind::Agent
    }
}

fn widen_span(session: &mut SessionEntry, time: Option<OffsetDateTime>) {
    let Some(time) = time else { return };
    session.started_at = Some(session.started_at.map_or(time, |t| t.min(time)));
    session.ended_at = Some(session.ended_at.map_or(time, |t| t.max(time)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::{binding, conversation, decision, episode, DECIDED_AT, EDITED_AT};

    fn ids<'a>(entries: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
        entries.into_iter().collect()
    }

    #[test]
    fn a_decision_takes_the_session_its_binding_names() {
        let catalog = Catalog::build(vec![
            decision(1000, "use sqlite for the cache"),
            episode("git:ep:abc:0", "src/cache.rs"),
            binding("decision:git:abc:1000", "episode:git:ep:abc:0", "git:abc"),
        ]);

        let entry = &catalog.decisions()[0];
        assert_eq!(entry.id, "decision:git:abc:1000");
        assert_eq!(entry.session, "git:abc");
    }

    #[test]
    fn an_unbound_decision_takes_the_session_of_the_conversation_before_it() {
        let catalog = Catalog::build(vec![
            conversation("sess-1", 4, "never use unwrap in the parser"),
            decision(4, "never use unwrap in the parser"),
        ]);

        assert_eq!(catalog.decisions()[0].id, "decision:sess-1:4");
        assert_eq!(catalog.decisions()[0].session, "sess-1");
    }

    #[test]
    fn a_second_decision_on_one_turn_gets_the_answer_suffix() {
        let catalog = Catalog::build(vec![
            conversation("sess-1", 2, "use axum, and use sqlx"),
            decision(2, "use axum"),
            decision(2, "use sqlx"),
        ]);

        let found = ids(catalog.decisions().iter().map(|d| d.id.as_str()));
        assert_eq!(found, ["decision:sess-1:2", "decision:sess-1:2:a1"]);
    }

    #[test]
    fn re_emitted_nodes_are_listed_once() {
        let nodes = [
            conversation("sess-1", 1, "use postgres"),
            decision(1, "use postgres"),
            episode("ep-1", "src/db.rs"),
            binding("decision:sess-1:1", "episode:ep-1", "sess-1"),
        ];
        let twice = nodes.iter().chain(nodes.iter()).cloned().collect();

        let catalog = Catalog::build(twice);

        assert_eq!(catalog.conversations().len(), 1);
        assert_eq!(catalog.decisions().len(), 1);
        assert_eq!(catalog.episodes().len(), 1);
        assert_eq!(catalog.bindings().len(), 1);
    }

    #[test]
    fn a_decision_lists_the_edits_its_bindings_produced() {
        let catalog = Catalog::build(vec![
            conversation("sess-1", 1, "use postgres"),
            decision(1, "use postgres"),
            episode("ep-1", "src/db.rs"),
            episode("ep-2", "src/schema.rs"),
            episode("ep-3", "README.md"),
            binding("decision:sess-1:1", "episode:ep-2", "sess-1"),
            binding("decision:sess-1:1", "episode:ep-1", "sess-1"),
        ]);

        let edits = ids(catalog
            .edits_of("decision:sess-1:1")
            .into_iter()
            .map(|e| e.id.as_str()));
        assert_eq!(edits, ["episode:ep-1", "episode:ep-2"]);
    }

    #[test]
    fn an_edit_takes_its_session_and_time_from_its_binding() {
        let catalog = Catalog::build(vec![
            conversation("sess-other", 9, "unrelated"),
            episode("ep-1", "src/db.rs"),
            binding("decision:sess-1:1", "episode:ep-1", "sess-1"),
        ]);

        let edit = &catalog.episodes()[0];
        assert_eq!(edit.session, "sess-1");
        assert_eq!(edit.generated_at, Some(EDITED_AT));
    }

    #[test]
    fn an_unbound_edit_takes_the_session_of_the_stream_around_it() {
        let catalog = Catalog::build(vec![
            conversation("sess-1", 1, "tidy the readme"),
            episode("ep-1", "README.md"),
        ]);

        assert_eq!(catalog.episodes()[0].session, "sess-1");
        assert_eq!(catalog.episodes()[0].generated_at, None);
    }

    #[test]
    fn a_node_with_no_session_anywhere_is_filed_under_unknown() {
        let catalog = Catalog::build(vec![episode("ep-1", "README.md")]);

        assert_eq!(catalog.episodes()[0].session, UNKNOWN_SESSION);
    }

    #[test]
    fn a_decision_resolves_the_conversation_it_was_parsed_from() {
        let catalog = Catalog::build(vec![
            conversation("sess-1", 3, "let's use postgres"),
            decision(3, "let's use postgres"),
        ]);

        let found = catalog.decision("decision:sess-1:3").unwrap();
        let source = catalog.source_conversation(found).unwrap();
        assert_eq!(source.id, "conversation:sess-1:3");
    }

    #[test]
    fn sessions_count_their_nodes_and_take_their_first_words_as_title() {
        let catalog = Catalog::build(vec![
            conversation("sess-1", 1, "use postgres"),
            decision(1, "use postgres"),
            episode("ep-1", "src/db.rs"),
            binding("decision:sess-1:1", "episode:ep-1", "sess-1"),
            decision(1000, "adopt conventional commits"),
            binding("decision:git:abc:1000", "episode:ep-1", "git:abc"),
        ]);

        let agent = catalog
            .sessions()
            .iter()
            .find(|s| s.id == "sess-1")
            .unwrap();
        assert_eq!(agent.kind, SessionKind::Agent);
        assert_eq!(agent.title.as_deref(), Some("use postgres"));
        assert_eq!(agent.transcript, Some(PathBuf::from("/t/sess-1.jsonl")));
        assert_eq!(
            (agent.conversations, agent.decisions, agent.episodes),
            (1, 1, 1)
        );
        assert_eq!(agent.started_at, Some(DECIDED_AT));
        assert_eq!(agent.ended_at, Some(EDITED_AT));

        let commit = catalog
            .sessions()
            .iter()
            .find(|s| s.id == "git:abc")
            .unwrap();
        assert_eq!(commit.kind, SessionKind::GitCommit);
        assert_eq!(commit.title.as_deref(), Some("adopt conventional commits"));
    }
}
