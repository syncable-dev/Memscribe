//! The JSON API: one handler per endpoint, each reading one snapshot.

use crate::catalog::{
    known_time, Catalog, ConversationEntry, DecisionEntry, EpisodeEntry, SessionEntry, SessionKind,
};
use crate::live::{Snapshot, StoreInfo};
use crate::overview::overview;
use crate::query::{Page, Params, TextQuery};
use crate::views::{
    files_of, ConversationView, DecisionDetail, DecisionSummary, EpisodeDetail, EpisodeSummary,
    FileSummary, SessionDetail, SessionSummary,
};
use memscribe_core::{DecisionOrigin, MarkerCategory, StandKind};
use serde::Serialize;
use time::OffsetDateTime;

/// The most steps a session's timeline returns.
const TIMELINE_LIMIT: usize = 400;
/// How many hits of each kind a search returns.
const SEARCH_HITS: usize = 5;

/// Why a request got no answer.
#[derive(Debug, PartialEq, Eq)]
pub enum ApiError {
    /// The endpoint or the node it names does not exist.
    NotFound(String),
    /// The request is missing something it needs.
    BadRequest(String),
    /// The answer could not be written.
    Internal(String),
}

impl ApiError {
    /// The HTTP status this error answers with.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            ApiError::NotFound(_) => 404,
            ApiError::BadRequest(_) => 400,
            ApiError::Internal(_) => 500,
        }
    }

    /// What went wrong, for a person.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            ApiError::NotFound(m) | ApiError::BadRequest(m) | ApiError::Internal(m) => m,
        }
    }
}

/// Answer `GET /api/<endpoint>?<params>` with a JSON body.
///
/// # Errors
/// [`ApiError::NotFound`] for an unknown endpoint or id,
/// [`ApiError::BadRequest`] for a detail request without an `id`.
pub fn respond(snapshot: &Snapshot, endpoint: &str, params: &Params) -> Result<Vec<u8>, ApiError> {
    let catalog = &snapshot.catalog;
    match endpoint {
        "overview" => json(&overview(catalog, &snapshot.info)),
        "version" => json(&Version::of(&snapshot.info)),
        "decisions" => json(&decisions(catalog, params)),
        "decision" => {
            let entry = lookup(params, |id| catalog.decision(id))?;
            json(&DecisionDetail::of(catalog, entry))
        }
        "conversations" => json(&conversations(catalog, params)),
        "conversation" => {
            let entry = lookup(params, |id| catalog.conversation(id))?;
            json(&ConversationView::full(catalog, entry))
        }
        "episodes" => json(&episodes(catalog, params)),
        "episode" => {
            let entry = lookup(params, |id| catalog.episode(id))?;
            json(&EpisodeDetail::of(catalog, entry))
        }
        "files" => json(&files(catalog, params)),
        "sessions" => json(&sessions(catalog, params)),
        "session" => {
            let entry = lookup(params, |id| catalog.session(id))?;
            json(&SessionDetail::of(catalog, entry, TIMELINE_LIMIT))
        }
        "search" => json(&search(catalog, params)),
        unknown => Err(ApiError::NotFound(format!("no endpoint `{unknown}`"))),
    }
}

fn json<T: Serialize>(value: &T) -> Result<Vec<u8>, ApiError> {
    serde_json::to_vec(value).map_err(|e| ApiError::Internal(e.to_string()))
}

/// The node a detail request's `id` names.
fn lookup<'a, T>(
    params: &Params,
    find: impl FnOnce(&str) -> Option<&'a T>,
) -> Result<&'a T, ApiError> {
    let id = params
        .get("id")
        .ok_or_else(|| ApiError::BadRequest("this endpoint needs an `id`".into()))?;
    find(id).ok_or_else(|| ApiError::NotFound(format!("nothing captured has the id `{id}`")))
}

/// Which reading of the store is being served.
#[derive(Serialize)]
struct Version {
    version: u64,
    #[serde(with = "time::serde::rfc3339")]
    loaded_at: OffsetDateTime,
}

impl Version {
    fn of(info: &StoreInfo) -> Version {
        Version {
            version: info.version,
            loaded_at: info.loaded_at,
        }
    }
}

// --- decisions -------------------------------------------------------------

struct DecisionFilter {
    words: TextQuery,
    origin: Option<DecisionOrigin>,
    stand: Option<StandKind>,
    bans_only: bool,
    session: Option<String>,
}

impl DecisionFilter {
    fn from_params(params: &Params) -> DecisionFilter {
        DecisionFilter {
            words: params.text(),
            origin: params.choice("origin"),
            stand: params.choice("stand"),
            bans_only: params.flag("ban"),
            session: params.get("session").map(str::to_string),
        }
    }

    fn admits(&self, entry: &DecisionEntry) -> bool {
        let record = &entry.record;
        self.origin.is_none_or(|o| record.origin == o)
            && self
                .stand
                .is_none_or(|kind| record.stand.as_ref().is_some_and(|s| s.kind == kind))
            && (!self.bans_only || record.is_ban)
            && self.session.as_deref().is_none_or(|s| entry.session == s)
            && self.words.matches(decision_words(entry))
    }
}

fn decision_words(entry: &DecisionEntry) -> impl Iterator<Item = &str> {
    let record = &entry.record;
    [
        Some(record.epitome.as_str()),
        record.stand.as_ref().map(|s| s.words.as_str()),
        record.commit_message.as_deref(),
        record.decided_by.as_deref(),
        Some(entry.session.as_str()),
    ]
    .into_iter()
    .flatten()
    .chain(record.considered_options.iter().map(|o| o.text.as_str()))
}

fn decisions<'a>(catalog: &'a Catalog, params: &Params) -> Page<DecisionSummary<'a>> {
    let filter = DecisionFilter::from_params(params);
    let mut found: Vec<&DecisionEntry> = catalog
        .decisions()
        .iter()
        .filter(|d| filter.admits(d))
        .collect();
    found.sort_by(|a, b| {
        known_time(b.record.timestamp)
            .cmp(&known_time(a.record.timestamp))
            .then(b.position.cmp(&a.position))
    });
    params
        .paging()
        .page(found)
        .map(|d| DecisionSummary::of(catalog, d))
}

// --- conversations ---------------------------------------------------------

struct ConversationFilter {
    words: TextQuery,
    category: Option<MarkerCategory>,
    session: Option<String>,
}

impl ConversationFilter {
    fn from_params(params: &Params) -> ConversationFilter {
        ConversationFilter {
            words: params.text(),
            category: params.choice("marker"),
            session: params.get("session").map(str::to_string),
        }
    }

    fn admits(&self, entry: &ConversationEntry) -> bool {
        let span = &entry.span;
        self.category
            .is_none_or(|c| span.markers.iter().any(|m| m.category == c))
            && self.session.as_deref().is_none_or(|s| span.session_id == s)
            && self
                .words
                .matches([span.text.as_str(), span.session_id.as_str()])
    }
}

fn conversations<'a>(catalog: &'a Catalog, params: &Params) -> Page<ConversationView<'a>> {
    let filter = ConversationFilter::from_params(params);
    let found: Vec<&ConversationEntry> = catalog
        .conversations()
        .iter()
        .rev()
        .filter(|c| filter.admits(c))
        .collect();
    params
        .paging()
        .page(found)
        .map(|c| ConversationView::preview(catalog, c))
}

// --- edits -----------------------------------------------------------------

struct EpisodeFilter {
    words: TextQuery,
    path: Option<String>,
    session: Option<String>,
}

impl EpisodeFilter {
    fn from_params(params: &Params) -> EpisodeFilter {
        EpisodeFilter {
            words: params.text(),
            path: params.get("path").map(str::to_string),
            session: params.get("session").map(str::to_string),
        }
    }

    fn admits(&self, entry: &EpisodeEntry) -> bool {
        let episode = &entry.episode;
        let path = episode.path.to_string_lossy();
        self.path.as_deref().is_none_or(|p| path == p)
            && self.session.as_deref().is_none_or(|s| entry.session == s)
            && self.words.matches([
                path.as_ref(),
                episode.narration.as_deref().unwrap_or_default(),
            ])
    }
}

fn episodes<'a>(catalog: &'a Catalog, params: &Params) -> Page<EpisodeSummary<'a>> {
    let filter = EpisodeFilter::from_params(params);
    let found: Vec<&EpisodeEntry> = catalog
        .episodes()
        .iter()
        .rev()
        .filter(|e| filter.admits(e))
        .collect();
    params
        .paging()
        .page(found)
        .map(|e| EpisodeSummary::of(catalog, e))
}

fn files(catalog: &Catalog, params: &Params) -> Page<FileSummary> {
    let words = params.text();
    let found: Vec<FileSummary> = files_of(catalog)
        .into_iter()
        .filter(|f| words.matches([f.path.as_str()]))
        .collect();
    params.paging().page(found)
}

// --- sessions --------------------------------------------------------------

struct SessionFilter {
    words: TextQuery,
    kind: Option<SessionKind>,
}

impl SessionFilter {
    fn from_params(params: &Params) -> SessionFilter {
        SessionFilter {
            words: params.text(),
            kind: params.choice("kind"),
        }
    }

    fn admits(&self, entry: &SessionEntry) -> bool {
        let transcript = entry
            .transcript
            .as_ref()
            .map(|p| p.to_string_lossy())
            .unwrap_or_default();
        self.kind.is_none_or(|k| entry.kind == k)
            && self.words.matches([
                entry.id.as_str(),
                entry.title.as_deref().unwrap_or_default(),
                transcript.as_ref(),
            ])
    }
}

fn sessions<'a>(catalog: &'a Catalog, params: &Params) -> Page<SessionSummary<'a>> {
    let filter = SessionFilter::from_params(params);
    let found: Vec<&SessionEntry> = catalog
        .sessions()
        .iter()
        .filter(|s| filter.admits(s))
        .collect();
    params.paging().page(found).map(SessionSummary::of)
}

// --- search ----------------------------------------------------------------

/// The best few hits of every kind, for the command palette.
#[derive(Serialize)]
struct SearchHits<'a> {
    decisions: Page<DecisionSummary<'a>>,
    conversations: Page<ConversationView<'a>>,
    episodes: Page<EpisodeSummary<'a>>,
    files: Page<FileSummary>,
    sessions: Page<SessionSummary<'a>>,
}

fn search<'a>(catalog: &'a Catalog, params: &Params) -> SearchHits<'a> {
    let limit = SEARCH_HITS.to_string();
    let words_only = Params::from_pairs([
        ("q", params.get("q").unwrap_or_default()),
        ("limit", &limit),
    ]);
    SearchHits {
        decisions: decisions(catalog, &words_only),
        conversations: conversations(catalog, &words_only),
        episodes: episodes(catalog, &words_only),
        files: files(catalog, &words_only),
        sessions: sessions(catalog, &words_only),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Catalog;
    use crate::live::StoreInfo;
    use crate::sample::*;
    use crate::store::StoreFormat;
    use memscribe_core::PreparedNode;
    use serde_json::Value;
    use time::macros::datetime;

    fn snapshot(nodes: Vec<PreparedNode>) -> Snapshot {
        let info = StoreInfo {
            path: "memory.db".into(),
            format: StoreFormat::Sqlite,
            nodes: nodes.len(),
            unreadable: 0,
            loaded_at: EDITED_AT,
            version: 7,
        };
        Snapshot {
            catalog: Catalog::build(nodes),
            info,
        }
    }

    /// One agent session that decided on Postgres and edited two files, one
    /// ban, and one mined commit.
    fn store() -> Snapshot {
        snapshot(vec![
            marked_conversation("sess-1", 1, "Let's use Postgres for orders.", "use"),
            decision(1, "Let's use Postgres for orders."),
            one_line_edit("ep-1", "src/db/config.rs", "Switching the DSN."),
            one_line_edit("ep-2", "src/db/schema.rs", "Swapping the driver."),
            binding("decision:sess-1:1", "episode:ep-1", "sess-1"),
            binding("decision:sess-1:1", "episode:ep-2", "sess-1"),
            conversation("sess-1", 5, "Never use unwrap in the parser."),
            ban(5, "Never use unwrap in the parser."),
            git_decision(
                1000,
                "adopt conventional commits",
                datetime!(2026-07-01 09:00 UTC),
            ),
            episode("git:ep:abc:0", "src/db/config.rs"),
            binding_at(
                "decision:git:abc:1000",
                "episode:git:ep:abc:0",
                "git:abc",
                datetime!(2026-07-01 09:00 UTC),
            ),
        ])
    }

    fn get(snapshot: &Snapshot, endpoint: &str, query: &str) -> Value {
        let body = respond(snapshot, endpoint, &Params::parse(query)).unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    fn strings<'a>(items: &'a Value, field: &str) -> Vec<&'a str> {
        items
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item[field].as_str().unwrap())
            .collect()
    }

    #[test]
    fn decisions_are_listed_newest_first() {
        let page = get(&store(), "decisions", "");

        assert_eq!(page["total"], 3);
        assert_eq!(
            strings(&page["items"], "id"),
            [
                "decision:git:abc:1000",
                "decision:sess-1:5",
                "decision:sess-1:1"
            ]
        );
    }

    #[test]
    fn decisions_filter_by_origin_ban_and_words() {
        let store = store();

        let mined = get(&store, "decisions", "origin=git_commit");
        let bans = get(&store, "decisions", "ban=1");
        let worded = get(&store, "decisions", "q=postgres+ORDERS");

        assert_eq!(strings(&mined["items"], "id"), ["decision:git:abc:1000"]);
        assert_eq!(strings(&bans["items"], "id"), ["decision:sess-1:5"]);
        assert_eq!(strings(&worded["items"], "id"), ["decision:sess-1:1"]);
    }

    #[test]
    fn a_decision_comes_with_its_edits_and_the_words_it_was_parsed_from() {
        let detail = get(&store(), "decision", "id=decision%3Asess-1%3A1");

        assert_eq!(detail["edit_count"], 2);
        assert_eq!(
            strings(&detail["edits"], "path"),
            ["src/db/config.rs", "src/db/schema.rs"]
        );
        let marked = &detail["conversation"]["segments"][1];
        assert_eq!(
            (marked["text"].as_str(), marked["category"].as_str()),
            (Some("use"), Some("decision_verb"))
        );
    }

    #[test]
    fn a_detail_request_needs_an_id_that_exists() {
        let store = store();

        let missing = respond(&store, "decision", &Params::parse(""));
        let unknown = respond(&store, "episode", &Params::parse("id=episode%3Anope"));

        assert!(matches!(missing, Err(ApiError::BadRequest(_))));
        assert!(matches!(unknown, Err(ApiError::NotFound(_))));
    }

    #[test]
    fn an_edit_names_the_decision_behind_it_and_shows_its_diff() {
        let detail = get(&store(), "episode", "id=episode%3Aep-1");

        assert_eq!(detail["diff"], "-old line\n+new line");
        assert_eq!(detail["narration_full"], "Switching the DSN.");
        assert_eq!(detail["sources"][0]["decision"]["id"], "decision:sess-1:1");
    }

    #[test]
    fn files_sum_every_edit_to_a_path() {
        let page = get(&store(), "files", "");

        let config = &page["items"][0];
        assert_eq!(config["path"], "src/db/config.rs");
        assert_eq!(
            (config["edits"].as_u64(), config["decisions"].as_u64()),
            (Some(2), Some(2))
        );
        assert_eq!(config["sessions"], 2);
    }

    #[test]
    fn edits_filter_to_one_path() {
        let page = get(&store(), "episodes", "path=src%2Fdb%2Fconfig.rs");

        assert_eq!(
            strings(&page["items"], "id"),
            ["episode:git:ep:abc:0", "episode:ep-1"]
        );
    }

    #[test]
    fn conversations_filter_by_marker_category() {
        let page = get(&store(), "conversations", "marker=decision_verb");

        assert_eq!(strings(&page["items"], "id"), ["conversation:sess-1:1"]);
    }

    #[test]
    fn sessions_split_agents_from_mined_commits() {
        let store = store();

        let agents = get(&store, "sessions", "kind=agent");
        let commits = get(&store, "sessions", "kind=git_commit");

        assert_eq!(strings(&agents["items"], "id"), ["sess-1"]);
        assert_eq!(strings(&commits["items"], "id"), ["git:abc"]);
    }

    #[test]
    fn a_session_tells_its_story_in_capture_order() {
        let detail = get(&store(), "session", "id=sess-1");

        assert_eq!(
            strings(&detail["timeline"], "kind"),
            [
                "conversation",
                "decision",
                "episode",
                "episode",
                "conversation",
                "decision"
            ]
        );
        assert_eq!(detail["timeline_total"], 6);
    }

    #[test]
    fn search_groups_its_hits_by_kind() {
        let hits = get(&store(), "search", "q=config");

        assert_eq!(hits["files"]["total"], 1);
        assert_eq!(hits["episodes"]["total"], 2);
        assert_eq!(hits["decisions"]["total"], 0);
    }

    #[test]
    fn the_overview_counts_what_was_captured() {
        let overview = get(&store(), "overview", "");

        let totals = &overview["totals"];
        assert_eq!(
            (totals["decisions"].as_u64(), totals["bans"].as_u64()),
            (Some(3), Some(1))
        );
        assert_eq!(
            (totals["episodes"].as_u64(), totals["files"].as_u64()),
            (Some(3), Some(2))
        );
        assert_eq!(
            (
                totals["agent_sessions"].as_u64(),
                totals["git_commits"].as_u64()
            ),
            (Some(1), Some(1))
        );
        assert_eq!(overview["store"]["version"], 7);
        assert_eq!(overview["origins"][0]["key"], "conversation");
    }

    #[test]
    fn the_version_says_which_reading_is_served() {
        assert_eq!(get(&store(), "version", "")["version"], 7);
    }

    #[test]
    fn an_unknown_endpoint_is_not_found() {
        let answer = respond(&store(), "secrets", &Params::parse(""));

        assert_eq!(answer.unwrap_err().status(), 404);
    }
}
