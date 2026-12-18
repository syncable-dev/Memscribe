//! The segmenter: arc / turn-span bounds (whitepaper §3).
//!
//! Given the normalized event stream and the gate, the segmenter bounds
//! turn-spans, elevates gated turns to [`ConversationSpan`]s, seeds candidate
//! [`DecisionRecord`]s by parsing the turn text deterministically, and collects
//! the file edits as [`crate::node::CodeEpisode`]s. It performs no inference —
//! every field is a verbatim span or a deterministic function of one.

use crate::gate::{CommitmentGate, Tier};
use crate::humanlink::{self, LinkEdit, LinkTurn};
use crate::model::{content_id, CaptureEvent, EventKind, Part, SourceLocation};
use crate::node::{
    CodeEpisode, CommitmentMarker, ConversationSpan, DecisionOrigin, DecisionRecord, FactStatus,
    MarkerCategory, NodeId, Opt,
};
use std::collections::{BTreeSet, HashMap, HashSet};
use time::OffsetDateTime;

/// A candidate decision seeded from a gated turn, with the metadata the binder
/// needs to wire PROV edges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionCandidate {
    /// The parsed decision record.
    pub record: DecisionRecord,
    /// The deterministic node id.
    pub node_id: NodeId,
    /// The turn seq this decision was parsed from.
    pub turn_seq: u64,
    /// The decision's timestamp (used as `t_use`).
    pub timestamp: OffsetDateTime,
    /// The session the decision belongs to.
    pub session_id: String,
}

/// A code edit episode with the metadata the binder needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpisodeRecord {
    /// The prepared episode.
    pub episode: CodeEpisode,
    /// The deterministic node id.
    pub node_id: NodeId,
    /// The seq of the originating edit event.
    pub seq: u64,
    /// The episode timestamp (used as `t_gen`).
    pub timestamp: OffsetDateTime,
    /// The session the episode belongs to.
    pub session_id: String,
}

/// The result of segmentation: conversations, decision candidates, episodes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Segmentation {
    /// Gated, verbatim dialogue spans.
    pub conversations: Vec<ConversationSpan>,
    /// Candidate decisions seeded from gated turns.
    pub decisions: Vec<DecisionCandidate>,
    /// Code edit episodes.
    pub episodes: Vec<EpisodeRecord>,
    /// For each episode, the human turn that governs it and its context set
    /// ([`crate::humanlink`]). Empty for a segmentation built without a turn
    /// stream (git mining, hand-built tests).
    pub human_links: Vec<HumanLink>,
    /// The sessions the human-turn link ran over. In these sessions the
    /// decision binder links episodes to the agent's decisions only; the
    /// human's side comes from [`Self::human_links`].
    pub linked_sessions: BTreeSet<String>,
}

/// A human turn an episode is linked to, and the node the link points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedTurn {
    /// `decision:<session>:<seq>` when the turn seeded a human decision,
    /// otherwise `conversation:<session>:<seq>` (the turn is elevated to a
    /// [`ConversationSpan`] if the gate did not elevate it).
    pub node_id: NodeId,
    /// Whether `node_id` names a decision.
    pub is_decision: bool,
    /// The turn's event seq.
    pub seq: u64,
    /// The turn's timestamp.
    pub timestamp: OffsetDateTime,
}

/// The human side of one episode's provenance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HumanLink {
    /// The episode node.
    pub episode: NodeId,
    /// The episode's session.
    pub session_id: String,
    /// The episode's timestamp.
    pub episode_timestamp: OffsetDateTime,
    /// The human turn the change was made under.
    pub governing: LinkedTurn,
    /// The other turns of the context set (the governing epoch's last kept
    /// turns), oldest first, always named by their conversation span. Never
    /// contains `governing`.
    pub context: Vec<LinkedTurn>,
}

/// The segmenter stage.
pub trait Segmenter {
    /// Segment a per-session event stream (sorted by `seq`) into spans.
    fn segment(&self, events: &[CaptureEvent], gate: &CommitmentGate) -> Segmentation;
}

/// The default deterministic segmenter.
#[derive(Debug, Default)]
pub struct DefaultSegmenter;

impl Segmenter for DefaultSegmenter {
    fn segment(&self, events: &[CaptureEvent], gate: &CommitmentGate) -> Segmentation {
        let mut seg = Segmentation::default();

        // A FileEdit whose tool call failed (ToolResult.ok == false) must not
        // become an episode — "a tool failure → no spurious episode" (§8.2).
        let mut call_ok: HashMap<String, bool> = HashMap::new();
        for ev in events {
            if let EventKind::ToolResult { call_id, ok, .. } = &ev.kind {
                call_ok.insert(call_id.clone(), *ok);
            }
        }

        // Which sessions produced at least one *successful* edit. A Soft marker
        // (action request, demoted bare modal, soft rejection) seeds a candidate
        // Decision only when an edit in the same session confirms the intent —
        // this is the precision lever that lets high-recall action verbs in
        // without manufacturing phantom decisions from chatter (§ gate Tier).
        let mut sessions_with_edits: HashSet<String> = HashSet::new();
        for ev in events {
            if let EventKind::FileEdit { call_id, .. } = &ev.kind {
                if let Some(cid) = call_id {
                    if call_ok.get(cid) == Some(&false) {
                        continue; // a failed edit is no edit
                    }
                }
                sessions_with_edits.insert(ev.session_id.clone());
            }
        }

        // Rewind / Compaction supersede markers (§8.2): the verbatim history of
        // the affected turns is still emitted, but in the *current view* any
        // decision whose source turn falls in a rewound-away region or inside a
        // Compaction.replaced range no longer governs current edits. We resolve
        // those regions here, keyed by `(session_id, turn_seq)`, so each parsed
        // decision can be stamped with `superseded_by` deterministically.
        let supersedes = resolve_supersede_markers(events);

        // The turn stream the human-turn link reads (crate::humanlink), with
        // each turn's source location for the span it may elevate.
        let mut link_turns: Vec<LinkTurn> = Vec::new();
        let mut link_provenance: Vec<SourceLocation> = Vec::new();
        let mut last_agent: HashMap<String, String> = HashMap::new();
        // What the agent said last in each session, until the human speaks:
        // an edit keeps it as its narration.
        let mut narration: HashMap<String, String> = HashMap::new();

        for ev in events {
            match &ev.kind {
                EventKind::UserTurn { text, parts } => {
                    collect_human_turn(
                        ev,
                        text,
                        parts,
                        gate,
                        supersedes.contains_key(&(ev.session_id.clone(), ev.seq)),
                        &last_agent,
                        &mut link_turns,
                        &mut link_provenance,
                    );
                    if link_turns.last().is_some_and(|t| {
                        t.seq == ev.seq
                            && t.session_id == ev.session_id
                            && t.speaker == humanlink::Speaker::Human
                            && t.starts_message
                    }) {
                        narration.remove(&ev.session_id);
                    }
                    // What the human answered through the tool's question dialog
                    // (`Part::Answer`) is not in the turn text, so it is seeded
                    // here, from the structure, before the lexical gate looks at
                    // `text`. A turn yields at most one Conversation: if this turn
                    // also carries gated prose, it joins the same span below.
                    let (answer_span, answer_decisions) = seed_answers(
                        ev,
                        parts,
                        gate,
                        sessions_with_edits.contains(&ev.session_id),
                        supersedes.get(&(ev.session_id.clone(), ev.seq)),
                        &mut seg,
                    );
                    // Turn-source hygiene: gate only the human-prose PROJECTION of
                    // the turn, so pasted tool plumbing, injected system/skill
                    // text, log lines, and code dumps never elevate to a node. The
                    // verbatim turn is untouched at the event layer (lossless) —
                    // only what we elevate is cleaned, which is also what fixes the
                    // junk-epitome problem (the marker can no longer land on a
                    // plumbing line).
                    let Some(prose) = gate.human_prose(text) else {
                        continue; // no human prose worth gating
                    };
                    let markers = gate.evaluate(&prose);
                    if markers.is_empty() {
                        continue; // retained verbatim at the event layer; no node
                    }
                    let turn_range = ev.seq..ev.seq + 1;
                    match answer_span {
                        Some(i) => {
                            let span = &mut seg.conversations[i];
                            let shift = span.text.len() + 1;
                            span.text.push('\n');
                            span.text.push_str(&prose);
                            span.markers.extend(markers.iter().cloned().map(|mut m| {
                                m.offset += shift;
                                m
                            }));
                        }
                        None => seg.conversations.push(ConversationSpan {
                            session_id: ev.session_id.clone(),
                            turn_range: turn_range.clone(),
                            text: prose.clone(),
                            markers: markers.clone(),
                            fact_status: FactStatus::Observed,
                            provenance: vec![ev.provenance.clone()],
                        }),
                    }

                    // Seed a candidate Decision, SCORED not gated: every committal
                    // turn that anchors on a committal clause is scored (gate tier +
                    // marker category + resolved-choice + edit + hygiene penalties),
                    // then emitted at the FactStatus tier its score earns. Low-
                    // confidence turns survive at a LOWER tier instead of being
                    // dropped — recall recovery, since the old binary gate collapsed
                    // to ~7. Only sub-threshold noise is discarded. The verbatim
                    // Conversation above is kept regardless.
                    let session_has_edit = sessions_with_edits.contains(&ev.session_id);
                    let Some(epi_offset) = best_committal_offset(&prose, &markers, gate) else {
                        continue; // no committal clause to anchor the epitome
                    };
                    // Carry the antecedent when the committal sentence opens with an
                    // unbound pronoun, so the stored epitome is self-contained
                    // ("It must be idempotent." → "We rebuilt the cache. It …").
                    let epitome = epitome_with_antecedent(&prose, epi_offset);
                    // Authoritative reject for context-free pronoun fragments: if
                    // the committal sentence opened with an unbound pronoun AND the
                    // (antecedent-extended) epitome STILL carries no concrete
                    // referent, an agent can't learn from it — seed no Decision (the
                    // verbatim Conversation is still kept). Cross-turn antecedents
                    // are unreachable here by design → left to MemCortex's dreaming.
                    if opens_with_unbound_subject(&epitome_of(&prose, epi_offset))
                        && !antecedent_resolved(&epitome)
                    {
                        continue;
                    }
                    // Polarity (ban) from the scoped negation layer judged on the
                    // EPITOME — consistent with the git oracle and the read layer;
                    // a removal merely mentioned elsewhere, or an "X instead of Y"
                    // substitution, no longer mis-flags a ban. (Marker-based
                    // `gate.is_ban` was over/under-eager.)
                    let is_ban = crate::polarity::analyze_polarity(&epitome).is_ban;
                    let score = score_decision_candidacy(
                        &epitome,
                        &markers,
                        gate,
                        is_ban,
                        session_has_edit,
                    );
                    let Some(fact_status) = tier_for(score) else {
                        continue; // below the keep threshold — genuine noise
                    };
                    // A decision whose source turn was rewound away or compacted
                    // out is superseded in the current view.
                    let superseded_by = supersedes.get(&(ev.session_id.clone(), ev.seq)).cloned();
                    let record = DecisionRecord {
                        epitome,
                        considered_options: parse_options(&prose),
                        is_ban,
                        superseded_by,
                        confirmation: None,
                        source_span: turn_range,
                        // The scored tier: Observed (high-confidence) down through
                        // DeterministicallyDerived to StatisticallyRanked (recovered
                        // low-confidence). Retrieval down-weights the lower tiers.
                        fact_status,
                        // The originating turn's real wall-clock time, carried on
                        // the record so it survives ingest (else it defaults).
                        timestamp: ev.timestamp,
                        // Conversation capture doesn't know the author; the read
                        // layer falls back to the store owner. Git-mined decisions
                        // set this to the commit author (real per-engineer Teams).
                        decided_by: None,
                        origin: DecisionOrigin::Conversation,
                        repo_identity: None,
                        adr_key: None,
                        governance: None,
                        stand: None,
                        commit_message: None,
                    };
                    seg.decisions.push(DecisionCandidate {
                        node_id: decision_node_id(&ev.session_id, ev.seq, answer_decisions),
                        record,
                        turn_seq: ev.seq,
                        timestamp: ev.timestamp,
                        session_id: ev.session_id.clone(),
                    });
                }
                EventKind::AssistantTurn { text, model, .. } => {
                    if let Some(t) =
                        humanlink::agent_turn(&ev.session_id, ev.seq, ev.timestamp, text)
                    {
                        last_agent.insert(ev.session_id.clone(), t.text.clone());
                        narration.insert(
                            ev.session_id.clone(),
                            humanlink::capped(&t.text, NARRATION_CHARS),
                        );
                        link_turns.push(t);
                        link_provenance.push(ev.provenance.clone());
                    }
                    // AI-authored decisions (Q2 "by whom"): the assistant's committal
                    // statements ("switch to X", "use Y") ARE real decisions — capture
                    // them but attribute them to the model via `decided_by`, so the UI
                    // reads "suggested by the assistant", not "you" (the prior bug:
                    // only UserTurn was captured + decided_by hardcoded None, so every
                    // decision fell back to the store owner). Same scored gate + tier;
                    // no Conversation node (that lane is the human's prose context).
                    let Some(prose) = gate.human_prose(text) else {
                        continue;
                    };
                    let markers = gate.evaluate(&prose);
                    if markers.is_empty() {
                        continue;
                    }
                    let session_has_edit = sessions_with_edits.contains(&ev.session_id);
                    let Some(epi_offset) = best_committal_offset(&prose, &markers, gate) else {
                        continue;
                    };
                    let epitome = epitome_with_antecedent(&prose, epi_offset);
                    if opens_with_unbound_subject(&epitome_of(&prose, epi_offset))
                        && !antecedent_resolved(&epitome)
                    {
                        continue;
                    }
                    let is_ban = crate::polarity::analyze_polarity(&epitome).is_ban;
                    let score = score_decision_candidacy(
                        &epitome,
                        &markers,
                        gate,
                        is_ban,
                        session_has_edit,
                    );
                    let Some(fact_status) = tier_for(score) else {
                        continue;
                    };
                    let superseded_by = supersedes.get(&(ev.session_id.clone(), ev.seq)).cloned();
                    let record = DecisionRecord {
                        epitome,
                        considered_options: parse_options(&prose),
                        is_ban,
                        superseded_by,
                        confirmation: None,
                        source_span: ev.seq..ev.seq + 1,
                        fact_status,
                        timestamp: ev.timestamp,
                        // The model that produced the turn — real per-author attribution.
                        decided_by: Some(model.clone().unwrap_or_else(|| "assistant".to_string())),
                        origin: DecisionOrigin::Conversation,
                        repo_identity: None,
                        adr_key: None,
                        governance: None,
                        stand: None,
                        commit_message: None,
                    };
                    seg.decisions.push(DecisionCandidate {
                        node_id: NodeId::new(format!("decision:{}:{}", ev.session_id, ev.seq)),
                        record,
                        turn_seq: ev.seq,
                        timestamp: ev.timestamp,
                        session_id: ev.session_id.clone(),
                    });
                }
                EventKind::FileEdit { call_id, diff } => {
                    // Drop edits from a failed tool call.
                    if let Some(cid) = call_id {
                        if call_ok.get(cid) == Some(&false) {
                            continue;
                        }
                    }
                    let episode_id = content_id(
                        format!("{}:{}:{}", ev.session_id, ev.seq, diff.path.display()).as_bytes(),
                    );
                    let git = ev.project.git.clone();
                    seg.episodes.push(EpisodeRecord {
                        episode: CodeEpisode {
                            path: diff.path.clone(),
                            diff: diff.clone(),
                            git,
                            episode_id: episode_id.clone(),
                            narration: narration.get(&ev.session_id).cloned(),
                        },
                        node_id: NodeId::new(format!("episode:{}", episode_id)),
                        seq: ev.seq,
                        timestamp: ev.timestamp,
                        session_id: ev.session_id.clone(),
                    });
                }
                _ => {}
            }
        }

        link_human_turns(&mut seg, &link_turns, &link_provenance);
        seg
    }
}

/// Add a user turn to the link's turn stream: as a human turn when it carries
/// the human's words or dialog answers (and was not rewound away), otherwise
/// as a harness turn that only counts toward the session's vocabulary.
#[allow(clippy::too_many_arguments)]
fn collect_human_turn(
    ev: &CaptureEvent,
    text: &str,
    parts: &[Part],
    gate: &CommitmentGate,
    superseded: bool,
    last_agent: &HashMap<String, String>,
    link_turns: &mut Vec<LinkTurn>,
    link_provenance: &mut Vec<SourceLocation>,
) {
    let answers: Vec<(String, Vec<String>, Vec<String>)> = parts
        .iter()
        .filter_map(|p| match p {
            Part::Answer {
                question,
                options,
                answers,
            } => Some((question.clone(), options.clone(), answers.clone())),
            _ => None,
        })
        .collect();
    let human = if superseded {
        None
    } else {
        humanlink::human_turn(
            &ev.session_id,
            ev.seq,
            ev.timestamp,
            text,
            gate.human_words(text),
            &answers,
            last_agent.get(&ev.session_id).map(String::as_str),
        )
    };
    let turn =
        human.or_else(|| humanlink::harness_turn(&ev.session_id, ev.seq, ev.timestamp, text));
    if let Some(t) = turn {
        link_turns.push(t);
        link_provenance.push(ev.provenance.clone());
    }
}

/// Characters of the agent's message an edit keeps as its narration (the start).
const NARRATION_CHARS: usize = 1500;

/// Characters of the human's words a governance record that seeds its own
/// decision uses as the epitome (the full words live in the stand).
const STAND_EPITOME_CHARS: usize = 1000;

/// Run the human-turn link over the segmentation's episodes and record, per
/// episode, the governing turn and its context set.
///
/// Every governing turn is the human's governance record: a decision
/// attributed to the human (`decided_by: None`), [`FactStatus::Observed`],
/// carrying the [`crate::node::HumanStand`] (kind, words, what it approved).
/// A turn that already seeded a human decision keeps that decision and its
/// epitome (so its identity downstream does not change) and gains the stand;
/// any other governing turn seeds one from its words. Whether the human
/// decided *how* the change was made is not judged here: the record says what
/// the human asked, approved, answered or ruled, and which changes followed.
///
/// A context turn is elevated to a [`ConversationSpan`] (no markers: it is
/// there because the change was made under it, not because a marker fired).
fn link_human_turns(seg: &mut Segmentation, turns: &[LinkTurn], provenance: &[SourceLocation]) {
    seg.linked_sessions
        .extend(turns.iter().map(|t| t.session_id.clone()));
    let edits: Vec<LinkEdit<'_>> = seg
        .episodes
        .iter()
        .map(|e| LinkEdit {
            session_id: &e.session_id,
            seq: e.seq,
            diff: &e.episode.diff,
        })
        .collect();
    let links = humanlink::link(turns, &edits);
    drop(edits);

    let mut governing: Vec<usize> = links.iter().map(|l| l.governing).collect();
    governing.sort_unstable();
    governing.dedup();
    for i in governing {
        seed_stand(seg, &turns[i]);
    }

    let human_decisions: HashSet<(String, u64)> = seg
        .decisions
        .iter()
        .filter(|d| {
            d.record.decided_by.is_none() && d.record.origin == DecisionOrigin::Conversation
        })
        .map(|d| (d.session_id.clone(), d.turn_seq))
        .collect();
    let mut spans: HashSet<(String, u64)> = seg
        .conversations
        .iter()
        .map(|c| (c.session_id.clone(), c.turn_range.start))
        .collect();

    // The governing turn is named by its decision when it seeded one, so the
    // decision's arc reaches the change. A context turn is always named by its
    // conversation span: it is background to the change, and a consumer must
    // not read it as the decision the change carried out.
    let mut target = |i: usize, as_decision: bool, seg: &mut Segmentation| -> LinkedTurn {
        let t = &turns[i];
        let key = (t.session_id.clone(), t.seq);
        if as_decision && human_decisions.contains(&key) {
            return LinkedTurn {
                node_id: NodeId::new(format!("decision:{}:{}", t.session_id, t.seq)),
                is_decision: true,
                seq: t.seq,
                timestamp: t.timestamp,
            };
        }
        if spans.insert(key) {
            seg.conversations.push(ConversationSpan {
                session_id: t.session_id.clone(),
                turn_range: t.seq..t.seq + 1,
                text: t.text.clone(),
                markers: Vec::new(),
                fact_status: FactStatus::Observed,
                provenance: vec![provenance[i].clone()],
            });
        }
        LinkedTurn {
            node_id: NodeId::new(format!("conversation:{}:{}", t.session_id, t.seq)),
            is_decision: false,
            seq: t.seq,
            timestamp: t.timestamp,
        }
    };

    for l in links {
        let governing = target(l.governing, true, seg);
        let context: Vec<LinkedTurn> = l
            .context
            .iter()
            .filter(|&&i| i != l.governing)
            .map(|&i| target(i, false, seg))
            .collect();
        let ep = &seg.episodes[l.edit];
        seg.human_links.push(HumanLink {
            episode: ep.node_id.clone(),
            session_id: ep.session_id.clone(),
            episode_timestamp: ep.timestamp,
            governing,
            context,
        });
    }
}

/// Make a governing turn the human's governance record (see
/// [`link_human_turns`]).
fn seed_stand(seg: &mut Segmentation, t: &LinkTurn) {
    let Some(stand) = t.stand.clone() else {
        return;
    };
    let mut found = false;
    for d in seg.decisions.iter_mut().filter(|d| {
        d.session_id == t.session_id
            && d.turn_seq == t.seq
            && d.record.decided_by.is_none()
            && d.record.origin == DecisionOrigin::Conversation
    }) {
        d.record.stand = Some(stand.clone());
        d.record.fact_status = FactStatus::Observed;
        found = true;
    }
    if found {
        return;
    }
    let epitome = humanlink::capped(&stand.words, STAND_EPITOME_CHARS);
    if epitome.is_empty() {
        return;
    }
    let is_ban = crate::polarity::analyze_polarity(&stand.words).is_ban;
    seg.decisions.push(DecisionCandidate {
        node_id: NodeId::new(format!("decision:{}:{}", t.session_id, t.seq)),
        record: DecisionRecord {
            epitome,
            considered_options: Vec::new(),
            is_ban,
            superseded_by: None,
            confirmation: None,
            source_span: t.seq..t.seq + 1,
            fact_status: FactStatus::Observed,
            timestamp: t.timestamp,
            decided_by: None,
            origin: DecisionOrigin::Conversation,
            repo_identity: None,
            adr_key: None,
            governance: None,
            stand: Some(stand),
            commit_message: None,
        },
        turn_seq: t.seq,
        timestamp: t.timestamp,
        session_id: t.session_id.clone(),
    });
}

/// The separator between a question and what the human answered, in the
/// conversation text and the epitome built from a [`Part::Answer`].
const ANSWER_ARROW: &str = " \u{2192} ";

/// The rule id of the marker a structured answer carries. Not a lexical rule:
/// it fires on the shape of the record (the agent asked, the human answered).
pub const ANSWER_RULE_ID: &str = "confirmation.question_answer";

/// Seed the nodes for the structured answers in a user turn ([`Part::Answer`]).
///
/// Every answered question joins one [`ConversationSpan`] for the turn, as
/// `question → answer`, with a [`MarkerCategory::Confirmation`] marker on the
/// answer. Decisions:
///
/// - **The agent offered alternatives.** A choice between alternatives, made by
///   the human, is a decision by construction — no lexical marker is needed and
///   none is consulted. It is recorded as question + options + what was chosen,
///   [`FactStatus::Observed`], attributed to the human (`decided_by: None`).
///   An answer the human typed instead of picking counts the same way: they
///   answered a question that put alternatives to them.
/// - **A free-form question** (no options recorded). The answer is ordinary
///   human prose and goes through the same scored lexical gate as any turn.
///
/// Whether a recorded choice *shapes code* is not decided here; that is the
/// consumer's judgement. Returns the index of the conversation span it pushed
/// and how many decisions it seeded.
fn seed_answers(
    ev: &CaptureEvent,
    parts: &[Part],
    gate: &CommitmentGate,
    session_has_edit: bool,
    superseded_by: Option<&NodeId>,
    seg: &mut Segmentation,
) -> (Option<usize>, usize) {
    let mut text = String::new();
    let mut markers: Vec<CommitmentMarker> = Vec::new();
    let mut seeded_count = 0usize;
    for part in parts {
        let Part::Answer {
            question,
            options,
            answers,
        } = part
        else {
            continue;
        };
        let question = question.trim();
        let answers: Vec<&str> = answers
            .iter()
            .map(|a| a.trim())
            .filter(|a| !a.is_empty())
            .collect();
        if question.is_empty() || answers.is_empty() {
            continue;
        }
        let answer_text = answers.join("; ");
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(question);
        text.push_str(ANSWER_ARROW);
        let offset = text.len();
        text.push_str(&answer_text);
        markers.push(CommitmentMarker {
            rule_id: ANSWER_RULE_ID.to_string(),
            category: MarkerCategory::Confirmation,
            matched_text: answer_text.clone(),
            offset,
        });

        let options: Vec<&str> = options
            .iter()
            .map(|o| o.trim())
            .filter(|o| !o.is_empty())
            .collect();
        let seeded = if options.is_empty() {
            typed_answer_decision(&answer_text, gate, session_has_edit)
        } else {
            Some((
                one_line(&answer_text),
                crate::polarity::analyze_polarity(&answer_text).is_ban,
                FactStatus::Observed,
            ))
        };
        let Some((answer_epitome, is_ban, fact_status)) = seeded else {
            continue;
        };
        let record = DecisionRecord {
            epitome: format!(
                "{}{ANSWER_ARROW}{answer_epitome}",
                question_for_epitome(question)
            ),
            considered_options: options
                .iter()
                .map(|o| Opt {
                    text: (*o).to_string(),
                    chosen: answers.contains(o),
                })
                .collect(),
            is_ban,
            superseded_by: superseded_by.cloned(),
            confirmation: None,
            source_span: ev.seq..ev.seq + 1,
            fact_status,
            timestamp: ev.timestamp,
            decided_by: None,
            origin: DecisionOrigin::Conversation,
            repo_identity: None,
            adr_key: None,
            governance: None,
            stand: None,
            commit_message: None,
        };
        seg.decisions.push(DecisionCandidate {
            node_id: decision_node_id(&ev.session_id, ev.seq, seeded_count),
            record,
            turn_seq: ev.seq,
            timestamp: ev.timestamp,
            session_id: ev.session_id.clone(),
        });
        seeded_count += 1;
    }
    if markers.is_empty() {
        return (None, seeded_count);
    }
    seg.conversations.push(ConversationSpan {
        session_id: ev.session_id.clone(),
        turn_range: ev.seq..ev.seq + 1,
        text,
        markers,
        fact_status: FactStatus::Observed,
        provenance: vec![ev.provenance.clone()],
    });
    (Some(seg.conversations.len() - 1), seeded_count)
}

/// The node id of the `nth` decision seeded from one turn.
///
/// The first is `decision:<session>:<seq>` — the id every turn-seeded decision
/// has always had, and the key a consumer resolves a binding's `from` by. A turn
/// seeds one decision in every stream the adapters produce (each answered
/// question is its own turn). Should a turn ever carry more, the later ones get
/// a `:a<n>` suffix so ids stay unique.
fn decision_node_id(session_id: &str, seq: u64, nth: usize) -> NodeId {
    if nth == 0 {
        NodeId::new(format!("decision:{session_id}:{seq}"))
    } else {
        NodeId::new(format!("decision:{session_id}:{seq}:a{nth}"))
    }
}

/// A typed answer to a free-form question, through the same scored gate as any
/// human turn: `(epitome, is_ban, tier)`, or `None` when it carries no
/// commitment. The unbound-pronoun reject is not applied — the question the
/// epitome is prefixed with is the antecedent.
fn typed_answer_decision(
    answer: &str,
    gate: &CommitmentGate,
    session_has_edit: bool,
) -> Option<(String, bool, FactStatus)> {
    let prose = gate.human_prose(answer)?;
    let markers = gate.evaluate(&prose);
    if markers.is_empty() {
        return None;
    }
    let offset = best_committal_offset(&prose, &markers, gate)?;
    let epitome = epitome_with_antecedent(&prose, offset);
    let is_ban = crate::polarity::analyze_polarity(&epitome).is_ban;
    let score = score_decision_candidacy(&epitome, &markers, gate, is_ban, session_has_edit);
    let fact_status = tier_for(score)?;
    Some((one_line(&epitome), is_ban, fact_status))
}

/// `s` on one line: runs of whitespace (newlines included) become one space.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The question as it enters an epitome: whole when it fits
/// [`MAX_EPITOME_CHARS`], otherwise its last sentence (where the question
/// itself is; the lead-in before it is context), cut at the cap if even that is
/// longer. Deterministic.
fn question_for_epitome(question: &str) -> String {
    let whole = one_line(question);
    if whole.chars().count() <= MAX_EPITOME_CHARS {
        return whole;
    }
    let last = one_line(&epitome_of(question, question.len().saturating_sub(1)));
    let last = if last.is_empty() { whole } else { last };
    if last.chars().count() <= MAX_EPITOME_CHARS {
        return last;
    }
    let mut cut: String = last.chars().take(MAX_EPITOME_CHARS).collect();
    cut.push('\u{2026}');
    cut
}

/// Resolve every `(session_id, turn_seq)` that is rewound away or compacted out
/// to a deterministic supersede-marker [`NodeId`] (§8.2).
///
/// Semantics:
/// - **Rewind**: a `Rewind { to_event }` at seq `R` logically truncates the
///   session back to the event whose `event_id == to_event`, at seq `T`. Every
///   turn strictly after the target and up to (and including) the rewind point —
///   the half-open interval `(T, R]` in seq terms — is rewound away. The target
///   turn itself survives (we rewound *to* it). The marker id is
///   `rewind:<session>:<R>`. If `to_event` cannot be resolved to a seq in the
///   same session, the rewind is a flagged no-op (no turns superseded) — never
///   a panic.
/// - **Compaction**: a `Compaction { replaced }` carries a `[start, end)` seq
///   range directly; every turn seq in that range is compacted out. The marker
///   id is `compaction:<session>:<start>-<end>`.
///
/// When a turn is covered by multiple markers, the *last* event in stream order
/// wins (the most recent truncation governs the current view), keeping the
/// result a deterministic function of event order.
fn resolve_supersede_markers(events: &[CaptureEvent]) -> HashMap<(String, u64), NodeId> {
    // event_id → seq, per session, so a Rewind target resolves to a turn seq.
    let mut seq_of: HashMap<(&str, &str), u64> = HashMap::new();
    for ev in events {
        seq_of
            .entry((ev.session_id.as_str(), ev.event_id.as_str()))
            .or_insert(ev.seq);
    }

    let mut out: HashMap<(String, u64), NodeId> = HashMap::new();
    for ev in events {
        match &ev.kind {
            EventKind::Rewind { to_event } => {
                let rewind_seq = ev.seq;
                let Some(&target_seq) = seq_of.get(&(ev.session_id.as_str(), to_event.as_str()))
                else {
                    // Unknown target → flagged no-op, panic-free.
                    continue;
                };
                if target_seq >= rewind_seq {
                    // Target at or after the rewind point: nothing to truncate.
                    continue;
                }
                let marker = NodeId::new(format!("rewind:{}:{}", ev.session_id, rewind_seq));
                for other in events {
                    if other.session_id == ev.session_id
                        && other.seq > target_seq
                        && other.seq <= rewind_seq
                    {
                        out.insert((other.session_id.clone(), other.seq), marker.clone());
                    }
                }
            }
            EventKind::Compaction { replaced } => {
                let marker = NodeId::new(format!(
                    "compaction:{}:{}-{}",
                    ev.session_id, replaced.start, replaced.end
                ));
                for other in events {
                    if other.session_id == ev.session_id && replaced.contains(&other.seq) {
                        out.insert((other.session_id.clone(), other.seq), marker.clone());
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The byte offset of the marker that should anchor the decision epitome:
/// among markers whose containing **sentence** is committal (not a bare
/// question / fragment / third-person analysis clause), the one with the
/// strongest category. Returns `None` when no fired marker sits in a committal
/// sentence — the turn elevates a Conversation but seeds no Decision.
/// Deterministic: among equal-priority committal markers the first in rule
/// order wins.
fn best_committal_offset(
    prose: &str,
    markers: &[CommitmentMarker],
    gate: &CommitmentGate,
) -> Option<usize> {
    markers
        .iter()
        .filter(|m| gate.is_committal(&epitome_of(prose, m.offset)))
        .min_by_key(|m| epitome_priority(m.category))
        .map(|m| m.offset)
}

/// Lower = better anchor for the epitome.
fn epitome_priority(category: MarkerCategory) -> u8 {
    use MarkerCategory::*;
    match category {
        // A ban is the headline of its turn — anchor the epitome on it so a
        // prohibition ("never add X. use Y instead.") is judged on the ban
        // clause, not on the trailing substitution sentence.
        Ban => 0,
        DecisionVerb | ActionRequest | Rejection => 1,
        Memory => 2,
        Imperative => 3,
        Confirmation => 4,
    }
}

/// Whether byte `i` is a sentence break: a newline, or a `.`/`!`/`?` that
/// terminates a sentence (end of text, or followed by whitespace / a closing
/// quote or paren). A period inside an identifier or number — `module.exports`,
/// `v0.11`, `fts.rs` — is **not** a break, so the epitome is never truncated
/// mid-token.
fn is_sentence_break(bytes: &[u8], i: usize) -> bool {
    match bytes[i] {
        b'\n' => true,
        b'.' | b'!' | b'?' => match bytes.get(i + 1) {
            None => true,
            Some(c) => c.is_ascii_whitespace() || matches!(c, b'"' | b'\'' | b')'),
        },
        _ => false,
    }
}

/// Extract the decision sentence containing `offset` — a verbatim span, bounded
/// by sentence terminators. Deterministic.
fn epitome_of(text: &str, offset: usize) -> String {
    let bytes = text.as_bytes();
    let offset = offset.min(text.len());
    // Walk back to the start of the sentence.
    let mut start = 0usize;
    for i in (0..offset).rev() {
        if is_sentence_break(bytes, i) {
            start = i + 1;
            break;
        }
    }
    // Walk forward to the end of the sentence.
    let mut end = text.len();
    for i in offset..bytes.len() {
        if is_sentence_break(bytes, i) {
            end = i + 1;
            break;
        }
    }
    // Snap to char boundaries to stay panic-free on multibyte input.
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    while end < text.len() && !text.is_char_boundary(end) {
        end += 1;
    }
    text[start..end].trim().to_string()
}

/// Max length of an antecedent-extended epitome before we fall back to the bare
/// committal sentence — a runaway turn must never produce a paragraph-long epitome.
const MAX_EPITOME_CHARS: usize = 320;
/// How many preceding sentences (same turn/paragraph) we absorb to resolve a
/// leading unbound pronoun.
const MAX_ANTECEDENT_SENTENCES: usize = 2;

/// The committal sentence, extended to carry its antecedent when it opens with an
/// unbound pronoun ("It must be idempotent." → "We rebuilt the cache. It must be
/// idempotent."). Walks back up to [`MAX_ANTECEDENT_SENTENCES`] within the SAME
/// turn, never across a blank-line/paragraph break, capped at
/// [`MAX_EPITOME_CHARS`]. A cross-turn antecedent is out of reach by design — the
/// segmenter's unit is one turn; resolving across turns is MemCortex's job.
fn epitome_with_antecedent(text: &str, offset: usize) -> String {
    let base = epitome_of(text, offset);
    if !opens_with_unbound_subject(&base) {
        return base;
    }
    let bytes = text.as_bytes();
    let offset = offset.min(text.len());
    // Start of the committal (base) sentence.
    let mut base_start = 0usize;
    for i in (0..offset).rev() {
        if is_sentence_break(bytes, i) {
            base_start = i + 1;
            break;
        }
    }
    // End of the committal sentence.
    let mut end = text.len();
    for i in offset..bytes.len() {
        if is_sentence_break(bytes, i) {
            end = i + 1;
            break;
        }
    }
    // Walk back over preceding sentences within the same paragraph.
    let mut span_start = base_start;
    for _ in 0..MAX_ANTECEDENT_SENTENCES {
        if span_start == 0 {
            break;
        }
        let mut prev_start = 0usize;
        for i in (0..span_start - 1).rev() {
            if is_sentence_break(bytes, i) {
                prev_start = i + 1;
                break;
            }
        }
        // Stop at a paragraph boundary (blank line) between the two sentences.
        let between = &text[prev_start..span_start];
        if between.contains("\n\n") || between.trim().is_empty() {
            break;
        }
        span_start = prev_start;
    }
    while span_start < text.len() && !text.is_char_boundary(span_start) {
        span_start += 1;
    }
    while end < text.len() && !text.is_char_boundary(end) {
        end += 1;
    }
    let extended = text[span_start..end].trim();
    if extended.chars().count() > MAX_EPITOME_CHARS {
        base
    } else {
        extended.to_string()
    }
}

/// The leading run of ASCII-alphabetic chars, lowercased ("that's" → "that",
/// "(it" → "it"). Used for subject/conjunction head detection.
fn lead_alpha(w: &str) -> String {
    w.chars()
        .skip_while(|c| !c.is_ascii_alphabetic())
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_lowercase()
}

fn is_leading_conjunction(w: &str) -> bool {
    matches!(
        lead_alpha(w).as_str(),
        "but"
            | "and"
            | "so"
            | "then"
            | "also"
            | "plus"
            | "yet"
            | "however"
            | "ok"
            | "okay"
            | "well"
    )
}

/// The sentence's grammatical subject is a bare, unbound pronoun / demonstrative
/// ("it has to…", "this should…", "they need…"), optionally after a leading
/// conjunction ("but it…"). Such a sentence can't stand alone — its referent
/// lived elsewhere. Elided-subject imperatives ("Use X") are NOT flagged.
fn opens_with_unbound_subject(s: &str) -> bool {
    let mut words = s.split_whitespace();
    let Some(mut first) = words.next() else {
        return false;
    };
    if is_leading_conjunction(first) {
        let Some(next) = words.next() else {
            return false;
        };
        first = next;
    }
    matches!(
        lead_alpha(first).as_str(),
        // include no-apostrophe contractions ("thats", "theres", "theyre")
        "it" | "its"
            | "this"
            | "that"
            | "thats"
            | "these"
            | "those"
            | "they"
            | "theyre"
            | "them"
            | "their"
            | "there"
            | "theres"
    )
}

/// A concrete referent is present in the span, so a leading pronoun is grounded:
/// a CamelCase/acronym identifier, a quoted term, a code token (`()`/backtick),
/// or a named alternative (`is_name_like`). First/second-person presence does NOT
/// count — "I"/"we" don't resolve what "it" refers to.
fn antecedent_resolved(s: &str) -> bool {
    if s.contains('"') || s.contains('`') || s.contains("()") {
        return true;
    }
    if s.split(|c: char| !c.is_ascii_alphanumeric())
        .any(is_camelcase)
    {
        return true;
    }
    // A named token — but SKIP the first word: sentence-initial capitalization
    // ("But …", "The …", "It …") is grammar, not a proper noun, and would
    // otherwise make every capitalized fragment look "resolved".
    s.split_whitespace()
        .skip(1)
        .any(|w| is_name_like(w.trim_matches(|c: char| !c.is_ascii_alphanumeric())))
}

/// Deterministically parse considered options from decision prose: the chosen
/// option from a use/go-with verb, and the rejected option from "instead of X".
fn parse_options(text: &str) -> Vec<Opt> {
    let mut opts = Vec::new();

    // Rejected: "instead of X" / "rather than X". Keep only NAMED alternatives —
    // a marker that grabbed a bare word ("instead of covering") is dropped.
    for marker in ["instead of", "rather than", "as opposed to"] {
        if let Some(opt) = capture_after(text, marker) {
            if is_name_like(&opt) {
                opts.push(Opt {
                    text: opt,
                    chosen: false,
                });
            }
        }
    }

    // Chosen: "use X" / "go with X" / "switch to X" / "adopt X".
    for marker in ["go with", "switch to", "migrate to", "adopt", "use"] {
        if let Some(opt) = capture_after(text, marker) {
            // Named alternatives only, and avoid double-listing the rejected one.
            if is_name_like(&opt) && !opts.iter().any(|o| o.text.eq_ignore_ascii_case(&opt)) {
                opts.push(Opt {
                    text: opt,
                    chosen: true,
                });
                break;
            }
        }
    }

    opts
}

/// Capture the noun phrase immediately after a marker phrase, up to a clause or
/// sentence boundary. Case-insensitive match, verbatim capture. Deterministic.
fn capture_after(text: &str, marker: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let pos = lower.find(marker)?;
    let after = pos + marker.len();
    // Walk to a char boundary.
    let mut start = after;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    let rest = &text[start..];
    let trimmed_start = rest.len() - rest.trim_start().len();
    let phrase: String = rest[trimmed_start..]
        .chars()
        .take_while(|c| !matches!(c, '.' | ',' | '!' | '?' | ';' | ':' | '\n'))
        .collect();
    let phrase = phrase.trim();
    // Capture just the option token (typically a single library/service name,
    // possibly hyphenated/dotted like `left-pad`). Skip a leading article so
    // "use the X" yields `X`, not `the`. Keeping it to one token stays
    // deterministic and avoids swallowing the rest of the sentence.
    let mut toks = phrase.split_whitespace();
    let mut tok = toks.next()?;
    if matches!(tok.to_ascii_lowercase().as_str(), "the" | "a" | "an") {
        tok = toks.next()?;
    }
    Some(tok.to_string())
}

/// A captured option is kept only if it looks like a NAMED alternative — a
/// proper noun (`Postgres`, `MySQL`) or a technical identifier (`left-pad`,
/// `v2`, `std::fs`). Bare lowercase words (`the`, `it`, `covering`, `floating`)
/// are sentence fragments the markers happened to grab, never real choices —
/// dropping them keeps "considered options" meaningful instead of noise.
fn is_name_like(token: &str) -> bool {
    let t = token.trim();
    let n = t.chars().count();
    if !(2..=40).contains(&n) {
        return false;
    }
    // Must START with a letter — rules out captured code/log fragments like
    // "(repo_id", "_rebuild`)", "[USER".
    if !t.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    // ONLY clean identifier chars — any bracket/paren/quote/backtick/slash/comma
    // betrays a code or log fragment, never a real alternative name.
    if !t
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return false;
    }
    // "Named": Title/CamelCase (`Postgres`, `MySQL`) or an internal identifier
    // marker (`left-pad`, `web3`, `std.fs`) — never a bare lowercase word
    // ("covering", "floating", "the").
    let starts_upper = t.chars().next().is_some_and(|c| c.is_ascii_uppercase());
    let has_marker = t
        .chars()
        .any(|c| c.is_ascii_digit() || matches!(c, '-' | '.'));
    starts_upper || has_marker
}

/// Precision gate (audit 2026-06-26): the commitment-marker gate is recall-biased
/// — it elevates ANY committal-sounding prose, so ~88% of captured "decisions"
/// were instructions / questions / status remarks / fragments / pasted code, not
/// decisions. A stored decision must read as a RESOLVED CHOICE. This is the
/// precision counterweight: hard-reject the non-decision classes, then require an
/// explicit choice signal. Deterministic, zero-LLM. Trades recall (a terse
/// mechanism-only decision with no choice verb may be dropped) for precision.
/// Hard noise — never a decision regardless of any choice/ban signal:
/// questions, skill/goal text, pasted code/log, ALL-CAPS rants, and multi-quote
/// concatenations of several captured turns. (Test oracle; the live scored gate
/// applies these as graded penalties — see [`score_decision_candidacy`].)
#[cfg(test)]
fn is_hard_noise(s: &str, lower: &str) -> bool {
    is_question(s, lower)
        || is_skill_or_goal(lower)
        || looks_like_code_or_log(s)
        || is_shouting(s)
        || s.matches('"').count() >= 4
}

/// Keep a candidate as a decision iff it clears the hard-noise filters AND is
/// either a resolved choice or an explicit ban. Retained as a TEST oracle for
/// the hygiene/resolved-choice predicates the scored gate reuses; the live path
/// now scores instead (see [`score_decision_candidacy`]).
#[cfg(test)]
fn keep_decision(epitome: &str, is_ban: bool) -> bool {
    let decoded = decode_entities(epitome);
    let s = decoded.trim();
    if s.chars().count() < 3 {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    if is_hard_noise(s, &lower) {
        return false;
    }
    is_ban || has_resolved_choice(s, &lower)
}

/// The precision keep-test with no ban context — thin wrapper used by the tests.
#[cfg(test)]
fn is_decisive_epitome(epitome: &str) -> bool {
    keep_decision(epitome, false)
}

/// Decode the few HTML entities that ride in on captured prose, so code markers
/// like `-&gt;` are detectable and quotes count correctly.
fn decode_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// An ALL-CAPS rant / log shout is not a decision.
fn is_shouting(s: &str) -> bool {
    let letters: Vec<char> = s.chars().filter(|c| c.is_ascii_alphabetic()).collect();
    if letters.len() < 12 {
        return false;
    }
    let upper = letters.iter().filter(|c| c.is_ascii_uppercase()).count();
    (upper as f64) / (letters.len() as f64) > 0.6
}

/// A question is a request for information, never a resolved choice.
fn is_question(s: &str, lower: &str) -> bool {
    if s.ends_with('?') {
        return true;
    }
    const LEADS: [&str; 16] = [
        "how ",
        "what ",
        "whats ",
        "what's ",
        "why ",
        "when ",
        "where ",
        "which ",
        "can you",
        "could you",
        "should we",
        "should i",
        "do we ",
        "does ",
        "is it",
        "are we",
    ];
    if LEADS.iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    // Embedded question buried mid-text.
    const EMBED: [&str; 6] = [
        "could you",
        "can you",
        "what other",
        "how do we",
        "do i need",
        "is it ready",
    ];
    EMBED.iter().any(|p| lower.contains(p))
}

/// `/goal` text, skill, and system boilerplate are not decisions.
fn is_skill_or_goal(lower: &str) -> bool {
    lower.contains("/goal")
        || lower.contains("your goal is to")
        || lower.contains("system reminder")
        || lower.contains("memtrace-first")
        || lower.starts_with("i'll consider using")
        || lower.starts_with("active /goal")
}

/// Pasted code / shell / log lines that slipped past prose hygiene.
fn looks_like_code_or_log(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    // Strong code/log signals. A bare file mention ("…into src/worker/email.rs")
    // is NOT one of them — a decision that names the file it touches is normal
    // prose; the punctuation-density check below catches actual pasted code/logs.
    if lower.starts_with("echo ") || s.contains("####") || s.contains("::") || s.contains("->") {
        return true;
    }
    // Dominated by code punctuation rather than prose.
    let total = s.chars().count().max(1);
    let codey = s
        .chars()
        .filter(|c| {
            matches!(
                c,
                '{' | '}' | '[' | ']' | '(' | ')' | '<' | '>' | '=' | '|' | '\\' | '`' | '#' | ';'
            )
        })
        .count();
    (codey as f64) / (total as f64) > 0.12
}

/// Does the text show a RESOLVED CHOICE — a commitment / adoption / contrastive
/// pick of a NAMED thing — rather than a plan, request, or observation?
fn has_resolved_choice(s: &str, lower: &str) -> bool {
    // Commitment to a settled choice (NOT weak future-intent like "we will …",
    // which reads as a plan, not a resolved decision).
    for m in ["decided to", "chose ", "choosing ", "going with "] {
        if lower.contains(m) {
            return true;
        }
    }
    // Strong adoption / default verbs.
    for m in [
        "switch to ",
        "adopt ",
        "migrate to ",
        "default to ",
        " by default",
    ] {
        if lower.contains(m) {
            return true;
        }
    }
    // Adoption/retention of a NAMED thing ("use X" / "keep X" / "go with X").
    for m in ["use ", "keep ", "go with "] {
        if let Some(opt) = capture_after(s, m) {
            if is_name_like(&opt) {
                return true;
            }
        }
    }
    // Contrastive choice with a NAMED alternative ("X instead of Y").
    for m in ["instead of", "rather than"] {
        if let Some(opt) = capture_after(s, m) {
            if is_name_like(&opt) {
                return true;
            }
        }
    }
    // A named technical mechanism + a behavioural verb = a design decision about
    // HOW something works (recovers terse specs the choice-verb rules miss, e.g.
    // "decide() returns DeepenAmbiguous on a small score-gap").
    has_named_mechanism(s, lower)
}

/// A named mechanism (`CamelCase` identifier or a `call()`) paired with a
/// behavioural verb — a decision about behaviour, not a request.
fn has_named_mechanism(s: &str, lower: &str) -> bool {
    const VERBS: [&str; 11] = [
        "returns ",
        " maps ",
        " routes ",
        "defaults to",
        " caps ",
        " bounds ",
        "dedup",
        " emits ",
        " yields ",
        " resolves ",
        " falls back",
    ];
    if !VERBS.iter().any(|v| lower.contains(v)) {
        return false;
    }
    s.contains("()")
        || s.split(|c: char| !c.is_ascii_alphanumeric())
            .any(is_camelcase)
}

/// `DeepenAmbiguous`, `RRF`, `ID` — a token with ≥2 uppercase letters that reads
/// as a named type / acronym, not an English word.
fn is_camelcase(w: &str) -> bool {
    w.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && w.chars().filter(|c| c.is_ascii_uppercase()).count() >= 2
}

/// The candidacy score in [0,1] for a marker-firing committal turn — a pure,
/// deterministic blend of gate tier, marker category, resolved-choice /
/// named-mechanism signals, edit confirmation, and hygiene penalties. Replaces
/// the binary keep/reject gate: lower scores still EMIT (at a lower FactStatus
/// tier — recall recovery) instead of being dropped. (Scored gate 2026-06-26.)
fn score_decision_candidacy(
    epitome: &str,
    markers: &[CommitmentMarker],
    gate: &CommitmentGate,
    is_ban: bool,
    session_has_edit: bool,
) -> f32 {
    let decoded = decode_entities(epitome);
    let s = decoded.trim();
    let lower = s.to_ascii_lowercase();
    // Structurally never a decision — no tier rescues these: skill/goal text,
    // pasted code/log, ALL-CAPS rants, multi-turn quote-blobs, and (L0) clear
    // non-language garbage (hashes/base64/JSON/log blobs that slipped past
    // line-level hygiene looking like prose).
    if is_skill_or_goal(&lower)
        || looks_like_code_or_log(s)
        || is_shouting(s)
        || s.matches('"').count() >= 4
        || crate::languageness::is_garbage(s)
    {
        return 0.0;
    }
    // L1a. Strong agent/process narration ("I'll take this as…", "I'm going to…",
    // "the developer notes…") is never a decision — even a planning monologue that
    // names a tool ("…then use Memtrace…") is narration, so no resolved-choice
    // rescue here.
    if crate::speechact::is_process_narration(s) {
        return 0.0;
    }
    // L1a'. Soft narration ("let me …", "I'll …") is dropped only when it carries
    // no resolved named choice — so a genuine "let me switch to Postgres" survives.
    if crate::speechact::is_agent_narration(s) && !has_resolved_choice(s, &lower) {
        return 0.0;
    }
    // L1b. A sentence whose subject is an unbound pronoun with NO in-span referent
    // is a context-free fragment ("it has to be fluently") — unlearnable. When the
    // antecedent IS present (absorbed by `epitome_with_antecedent`, or natively),
    // it survives, at a lower tier via the pronoun penalty in step 7.
    if opens_with_unbound_subject(s) && !antecedent_resolved(s) {
        return 0.0;
    }
    // 1. Rule-tier base.
    let mut score: f32 = match gate.strongest_tier(markers) {
        Some(Tier::Strong) => 0.60,
        Some(Tier::Soft) => 0.35,
        None => 0.30,
    };
    // 2. Marker-category primacy (best across fired categories).
    let cat_bonus = markers
        .iter()
        .map(|m| match m.category {
            MarkerCategory::DecisionVerb | MarkerCategory::Rejection => 0.20,
            MarkerCategory::Ban => 0.18,
            MarkerCategory::ActionRequest => 0.12,
            MarkerCategory::Imperative | MarkerCategory::Memory => 0.10,
            MarkerCategory::Confirmation => 0.0,
        })
        .fold(0.0_f32, f32::max);
    score += cat_bonus;
    // 3. Resolved-choice / named-mechanism.
    if has_resolved_choice(s, &lower) {
        score += 0.15;
    }
    if has_named_mechanism(s, &lower) {
        score += 0.10;
    }
    // 3b. (L2) Speech-act confirmation: a fired marker that is ALSO a decisional
    //     commitment (declarative/imperative with a commissive verb, not a
    //     question or an instruction to the agent) is a stronger decision. Boost
    //     only — never drops a candidate (the structural hard-zeros do that).
    if crate::speechact::is_decisional_act(s) {
        score += 0.12;
    }
    // 4. Edit confirmation — a signal, not a gate.
    score += if session_has_edit { 0.25 } else { 0.05 };
    // 5. A ban is a decision.
    if is_ban {
        score += 0.10;
    }
    // 6. Question is decision-ADJACENT at best ("should we use X?") → soft
    //    penalty, not a hard drop (the structural noise above is already gone).
    if is_question(s, &lower) {
        score -= 0.30;
    }
    // 7. A resolved-but-pronoun-led epitome (antecedent absorbed, so it survived
    //    L1b) is a notch less crisp than a natively self-contained decision —
    //    demote so it lands a tier lower.
    if opens_with_unbound_subject(s) {
        score -= 0.15;
    }
    score.clamp(0.0, 1.0)
}

/// Map a candidacy score to a FactStatus tier, or `None` to drop. The top tier
/// stays high-precision (≥0.85 ⇒ Observed); the recovered tier (0.45–0.65 ⇒
/// StatisticallyRanked) is where the previously-dropped real decisions land.
fn tier_for(score: f32) -> Option<FactStatus> {
    if score >= 0.85 {
        Some(FactStatus::Observed)
    } else if score >= 0.65 {
        Some(FactStatus::DeterministicallyDerived)
    } else if score >= 0.45 {
        Some(FactStatus::StatisticallyRanked)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_narration_never_seeds_a_decision() {
        let gate = CommitmentGate::default_table();
        for s in [
            "I'll take this as the plan to recall memories",
            "Let me use it:",
            "the developer notes that they aren't listed",
            "It was a user asking so I need to answer them",
        ] {
            let m = gate.evaluate(s);
            let sc = score_decision_candidacy(s, &m, &gate, false, true);
            assert_eq!(
                tier_for(sc),
                None,
                "narration must drop: {s:?} (score {sc})"
            );
        }
    }

    #[test]
    fn first_person_named_choice_survives_narration_guard() {
        let gate = CommitmentGate::default_table();
        let s = "let me switch to Postgres for the store";
        let m = gate.evaluate(s);
        let sc = score_decision_candidacy(s, &m, &gate, false, true);
        assert!(
            tier_for(sc).is_some(),
            "a real named choice must survive (score {sc})"
        );
    }

    #[test]
    fn unbound_pronoun_fragment_drops_but_resolved_one_survives() {
        let gate = CommitmentGate::default_table();
        let frag = "it has to be fluently and not something I discover";
        let m = gate.evaluate(frag);
        let sc = score_decision_candidacy(frag, &m, &gate, false, true);
        assert_eq!(
            tier_for(sc),
            None,
            "context-free pronoun fragment must drop (score {sc})"
        );

        let resolved = "We rebuilt the Cache. It must stay idempotent.";
        let m2 = gate.evaluate(resolved);
        if !m2.is_empty() {
            let sc2 = score_decision_candidacy(resolved, &m2, &gate, false, true);
            assert!(
                tier_for(sc2).is_some(),
                "pronoun with a resolved antecedent survives (score {sc2})"
            );
        }

        // The antecedent-EXTENDED form must still drop: a leading capitalized
        // conjunction ("But …") is NOT a resolved referent.
        let extended = "But thats not working man? it shouldn't be like that ... it has to be fluently and not something I discover";
        let m3 = gate.evaluate(extended);
        let sc3 = score_decision_candidacy(extended, &m3, &gate, false, true);
        assert_eq!(
            tier_for(sc3),
            None,
            "capitalized-conjunction fragment must still drop (score {sc3})"
        );
    }

    #[test]
    fn scored_gate_emits_tiers_not_binary() {
        let gate = CommitmentGate::default_table();
        // A strong resolved choice with an edit → top tier (Observed).
        let strong = "Let's use Postgres instead of MySQL for the orders service.";
        let m = gate.evaluate(strong);
        let sc = score_decision_candidacy(strong, &m, &gate, false, true);
        assert_eq!(
            tier_for(sc),
            Some(FactStatus::Observed),
            "strong choice → Observed (score {sc})"
        );

        // A bare imperative with NO edit — the old binary gate dropped this; the
        // scored gate must keep it at a LOWER tier (the recall recovery).
        let soft = "we should always validate auth tokens on the server";
        let m2 = gate.evaluate(soft);
        if !m2.is_empty() {
            let sc2 = score_decision_candidacy(soft, &m2, &gate, false, false);
            assert!(
                tier_for(sc2).is_some(),
                "soft imperative should survive at a tier (score {sc2})"
            );
            assert_ne!(
                tier_for(sc2),
                Some(FactStatus::Observed),
                "but not at the top tier"
            );
        }

        // Skill/goal boilerplate is genuine noise — dropped at any tier.
        let noise = "/goal your goal is to build the initial version";
        let m3 = gate.evaluate(noise);
        assert_eq!(
            tier_for(score_decision_candidacy(noise, &m3, &gate, false, false)),
            None
        );
    }

    #[test]
    fn options_parse_chosen_and_rejected() {
        let opts = parse_options("Let's use Stripe instead of PayPal for billing.");
        assert!(opts.iter().any(|o| o.text == "Stripe" && o.chosen));
        assert!(opts.iter().any(|o| o.text == "PayPal" && !o.chosen));
    }

    #[test]
    fn options_reject_bare_word_fragments() {
        // A non-decision fragment: the markers grab bare words ("covering",
        // "the wrapper") that are NOT named alternatives — emit nothing.
        let opts = parse_options(
            "downward keeps it off the title instead of covering it. use the wrapper.",
        );
        assert!(
            opts.is_empty(),
            "bare sentence words must not become options"
        );
        // A genuine named choice still parses (proper nouns are name-like).
        let real = parse_options("switch to Redis instead of Memcached");
        assert!(real.iter().any(|o| o.text == "Redis" && o.chosen));
        assert!(real.iter().any(|o| o.text == "Memcached" && !o.chosen));
    }

    #[test]
    fn is_name_like_accepts_names_rejects_fragments() {
        for ok in [
            "Postgres", "MySQL", "left-pad", "web3", "std.fs", "Redis", "RaBitQ",
        ] {
            assert!(is_name_like(ok), "{ok} should read as a named alternative");
        }
        // bare words, and captured code/log fragments
        for bad in [
            "the",
            "a",
            "it",
            "covering",
            "floating",
            "(repo_id",
            "R_INITIATED]",
            "memdb/",
            "_rebuild`)",
            "[USER",
        ] {
            assert!(!is_name_like(bad), "{bad} must be rejected");
        }
    }

    #[test]
    fn precision_gate_keeps_real_decisions() {
        // Resolved choices (drawn from the real audit's genuine bucket).
        for keep in [
            "keep RaBitQ; fix the recovery",
            "Use graphMode: strict by default",
            "switch to Redis instead of Memcached",
            "use the property index instead of full-DB scans",
            "then chose Build the robust auto-trigger",
            "Let's use Postgres instead of MySQL for the orders service.",
            "we decided to adopt RaBitQ two-tier compression",
            "decide() returns DeepenAmbiguous on a small RRF top-2 score-gap",
        ] {
            assert!(
                is_decisive_epitome(keep),
                "should KEEP a resolved choice: {keep:?}"
            );
        }
    }

    #[test]
    fn precision_gate_rejects_non_decisions() {
        // Instructions, questions, status, fragments, skill/goal, pasted code —
        // all real titles the recall-biased gate wrongly captured as decisions.
        for drop in [
            "We need to fix this bug ...",
            "downward keeps it off the title instead of covering it.",
            "How do we speed up this query data 1000 times man",
            "Build and tests pass.",
            "Spin up as many needed agents to fix codex, cursor, VS Code",
            "/goal your goal is to build the initial version of MemCortex",
            "echo \"############ RUN 2\"",
            "and ensure nothing is lost, then we will flip it next.",
            "Could you investigate that",
            "I need to make a discord announcement",
        ] {
            assert!(
                !is_decisive_epitome(drop),
                "should REJECT a non-decision: {drop:?}"
            );
        }
    }

    #[test]
    fn epitome_is_the_containing_sentence() {
        let t = "Some preamble. We must use prepared statements. Thanks.";
        let e = epitome_of(t, t.find("must").unwrap());
        assert_eq!(e, "We must use prepared statements.");
    }

    #[test]
    fn epitome_is_panic_free_on_multibyte() {
        let t = "café — we will use Postgres ☕";
        let _ = epitome_of(t, 3);
    }

    // ---- Task A: rewind / compaction supersede-marking ----

    use crate::binder::{Binder, DefaultBinder};
    use crate::model::{
        CaptureEvent, Diff, EventKind, ProjectRef, SourceKind, SourceLocation, SCHEMA_VERSION,
    };
    use time::OffsetDateTime;

    fn ts(secs: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_700_000_000 + secs).unwrap()
    }

    fn ev(seq: u64, event_id: &str, kind: EventKind) -> CaptureEvent {
        CaptureEvent {
            schema_version: SCHEMA_VERSION,
            source: SourceKind::ClaudeCode,
            session_id: "s1".to_string(),
            seq,
            event_id: event_id.to_string(),
            parent_id: None,
            timestamp: ts(seq as i64),
            project: ProjectRef::from_cwd("/repo"),
            kind,
            provenance: SourceLocation::new("t.jsonl", 0, seq + 1),
        }
    }

    fn user(seq: u64, event_id: &str, text: &str) -> CaptureEvent {
        ev(
            seq,
            event_id,
            EventKind::UserTurn {
                text: text.to_string(),
                parts: vec![],
            },
        )
    }

    fn edit(seq: u64, path: &str) -> CaptureEvent {
        ev(
            seq,
            &format!("edit-{seq}"),
            EventKind::FileEdit {
                call_id: None,
                diff: Diff::for_path(path),
            },
        )
    }

    fn assistant(seq: u64, event_id: &str, text: &str) -> CaptureEvent {
        ev(
            seq,
            event_id,
            EventKind::AssistantTurn {
                text: text.to_string(),
                thinking: None,
                model: Some("m".to_string()),
                usage: None,
                parts: vec![],
            },
        )
    }

    #[test]
    fn the_humans_request_produces_the_edit_not_the_agents_sentence() {
        // The old binder linked the edit to the newest decision of anyone: the
        // agent's "we should use an LRU policy". The human side now comes from
        // the human-turn link; the agent's decision keeps its own link.
        let events = vec![
            user(1, "u1", "Let's add an eviction step to the cache."),
            assistant(2, "a2", "We should use an LRU policy for eviction."),
            edit(3, "cache.rs"),
        ];
        let gate = CommitmentGate::default_table();
        let seg = DefaultSegmenter.segment(&events, &gate);
        assert_eq!(seg.human_links.len(), 1);
        assert_eq!(seg.human_links[0].governing.seq, 1);
        let edges = DefaultBinder.bind(&seg);
        let produced: Vec<&str> = edges
            .iter()
            .filter(|e| e.relation == crate::node::Relation::Produced)
            .map(|e| e.from.as_str())
            .collect();
        assert!(produced.contains(&"decision:s1:1"), "{produced:?}");
        assert!(produced.contains(&"decision:s1:2"), "{produced:?}");
    }

    #[test]
    fn an_edit_does_not_turn_ambiguous_feedback_into_consent() {
        use crate::node::StandKind::{Request, Rule};

        let proposal = "Shall I implement the migration?";
        for (words, expected, ban) in [
            ("Good morning.", Request, false),
            ("Good question. Please wait for review.", Request, false),
            (
                "Confirm whether the migration has already run.",
                Request,
                false,
            ),
            ("Looks good, but do not implement this yet.", Rule, true),
        ] {
            let events = vec![
                assistant(1, "a1", proposal),
                user(2, "u2", words),
                assistant(3, "a3", "Implementing it."),
                edit(4, "migration.rs"),
            ];
            let seg = DefaultSegmenter.segment(&events, &CommitmentGate::default_table());
            let decision = seg
                .decisions
                .iter()
                .find(|d| d.turn_seq == 2)
                .expect("retain feedback");
            assert_eq!(decision.node_id.as_str(), "decision:s1:2");
            assert_eq!(decision.record.fact_status, FactStatus::Observed);
            assert_eq!(decision.record.epitome, words);
            let stand = decision.record.stand.as_ref().expect("retain human stand");
            assert_eq!(stand.words, words);
            assert_eq!(stand.replying_to.as_deref(), Some(proposal));
            assert_eq!(stand.kind, expected, "{words}");
            assert_eq!(decision.record.is_ban, ban, "{words}");
            assert!(DefaultBinder.bind(&seg).iter().any(|e| {
                e.from == decision.node_id && e.relation == crate::node::Relation::Produced
            }));
        }
    }

    /// The decision of the human turn the edit links to, after a
    /// `request`, the agent's plan, and the human's `reply`.
    fn governing_human_turn(request: &str, reply: &str) -> DecisionCandidate {
        let plan = "Plan: batch the legacy importer, checkpoint the cursor offset after \
                    each batch, retry with backoff, and write rejected rows to \
                    quarantine_invoices. Shall I implement it?";
        let mut diff = Diff::for_path("src/legacy/importer.rs");
        diff.old = Some("for row in legacy_rows { import_invoice(row); }".into());
        diff.new = Some(
            "for batch in legacy_rows.chunks(BATCH) { retry_with_backoff(|| \
             import_batch(batch)); checkpoint_cursor(offset); quarantine_invoices(rejected); }"
                .into(),
        );
        let events = vec![
            user(1, "u1", request),
            assistant(2, "a2", plan),
            user(3, "u3", reply),
            assistant(4, "a4", "Implementing the importer change."),
            ev(
                5,
                "edit-5",
                EventKind::FileEdit {
                    call_id: None,
                    diff,
                },
            ),
        ];
        let seg = DefaultSegmenter.segment(&events, &CommitmentGate::default_table());
        let edges = DefaultBinder.bind(&seg);
        let mut linked = seg.decisions.iter().filter(|d| {
            d.record.stand.is_some()
                && edges
                    .iter()
                    .any(|e| e.from == d.node_id && e.relation == crate::node::Relation::Produced)
        });
        let governing = linked.next().expect("the edit links to a human turn");
        assert!(linked.next().is_none(), "one human turn governs: {reply}");
        governing.clone()
    }

    #[test]
    fn a_reply_to_the_plan_keeps_its_record_and_its_edit_after_a_detailed_request() {
        use crate::node::StandKind::{Approval, Request, Rule};

        let brief = "Have a look at the importer.";
        // Shares far more words with the edit than any short reply does.
        let detailed = "The legacy importer reads every invoice row twice. I want the \
                        importer to batch invoice rows, checkpoint the cursor offset, retry \
                        failed batches with backoff, and write rejected rows into \
                        quarantine_invoices so finance can inspect them.";
        for (reply, kind, ban) in [
            ("yes", Approval, false),
            ("ok go ahead", Approval, false),
            ("good, do it", Approval, false),
            ("Good, ship it.", Approval, false),
            ("good idea, do that", Approval, false),
            ("confirm, go ahead", Approval, false),
            ("yes, but don't push", Approval, false),
            ("go ahead but do not commit", Approval, false),
            (
                "yes, but do not add a cache, and don't push",
                Approval,
                true,
            ),
            ("yes, stop the old server first", Request, false),
            ("ok, wait for CI then merge", Request, false),
            ("Looks good, but do not implement this yet.", Rule, true),
        ] {
            for request in [brief, detailed] {
                let d = governing_human_turn(request, reply);
                assert_eq!(d.turn_seq, 3, "{reply}");
                let stand = d.record.stand.expect("a stand");
                assert_eq!(stand.kind, kind, "{reply}");
                assert_eq!(stand.words, reply);
                assert!(stand.replying_to.is_some_and(|p| p.starts_with("Plan:")));
                assert_eq!(d.record.is_ban, ban, "{reply}");
            }
        }
        // Not an answer to the plan: no approval, and after a detailed request
        // the edit belongs to that request.
        for reply in ["Good morning.", "good point, use redis"] {
            for (request, turn) in [(brief, 3), (detailed, 1)] {
                let d = governing_human_turn(request, reply);
                assert_eq!(d.turn_seq, turn, "{reply}");
                assert_eq!(d.record.stand.expect("a stand").kind, Request, "{reply}");
            }
        }
    }

    #[test]
    fn a_short_go_ahead_becomes_the_humans_approval_record() {
        // "ok go" passes no marker gate. It governs the edit, so it is the
        // human's governance record: an approval, carrying what it approved.
        let events = vec![
            assistant(1, "a1", "Shall I drop the legacy importer?"),
            user(2, "u2", "ok go"),
            assistant(3, "a3", "Dropping it."),
            edit(4, "importer.rs"),
        ];
        let gate = CommitmentGate::default_table();
        let seg = DefaultSegmenter.segment(&events, &gate);
        let d = seg
            .decisions
            .iter()
            .find(|d| d.turn_seq == 2)
            .expect("the go-ahead is a decision");
        assert_eq!(d.node_id.as_str(), "decision:s1:2");
        assert_eq!(d.record.epitome, "ok go");
        assert_eq!(d.record.decided_by, None);
        assert_eq!(d.record.fact_status, FactStatus::Observed);
        let stand = d.record.stand.as_ref().expect("a stand");
        assert_eq!(stand.kind, crate::node::StandKind::Approval);
        assert_eq!(stand.words, "ok go");
        assert_eq!(
            stand.replying_to.as_deref(),
            Some("Shall I drop the legacy importer?")
        );
        let edges = DefaultBinder.bind(&seg);
        let human = edges
            .iter()
            .find(|e| e.from.as_str() == "decision:s1:2")
            .expect("the edit links to the approval");
        assert_eq!(human.relation, crate::node::Relation::Produced);
        assert_eq!(
            human.prov.used_decision.as_ref().map(NodeId::as_str),
            Some("decision:s1:2")
        );
        assert!(human.prov.t_use <= human.prov.t_gen);
    }

    #[test]
    fn a_marker_decision_that_governs_keeps_its_epitome_and_gains_the_stand() {
        // The turn seeded a decision through the marker gate. It stays that
        // decision (same epitome, so the same identity downstream); the stand
        // adds the human's full words and the kind.
        let events = vec![
            user(1, "u1", "Let's add an eviction step to the cache."),
            assistant(2, "a2", "Adding it."),
            edit(3, "cache.rs"),
        ];
        let gate = CommitmentGate::default_table();
        let seg = DefaultSegmenter.segment(&events, &gate);
        let human: Vec<_> = seg
            .decisions
            .iter()
            .filter(|d| d.turn_seq == 1 && d.record.decided_by.is_none())
            .collect();
        assert_eq!(human.len(), 1, "one decision per turn");
        let d = human[0];
        assert_eq!(d.record.epitome, "Let's add an eviction step to the cache.");
        assert_eq!(d.record.fact_status, FactStatus::Observed);
        let stand = d.record.stand.as_ref().expect("a stand");
        assert_eq!(stand.kind, crate::node::StandKind::Request);
        assert_eq!(stand.words, "Let's add an eviction step to the cache.");
        assert_eq!(stand.replying_to, None, "no agent message came before");
    }

    #[test]
    fn a_request_keeps_the_agent_message_it_replied_to() {
        let events = vec![
            assistant(
                1,
                "a1",
                "Two ways out: retry the upload, or raise the timeout.",
            ),
            user(2, "u2", "raise the timeout on the upload"),
            assistant(3, "a3", "Raising it."),
            edit(4, "upload.rs"),
        ];
        let gate = CommitmentGate::default_table();
        let seg = DefaultSegmenter.segment(&events, &gate);
        let stand = seg
            .decisions
            .iter()
            .find(|d| d.turn_seq == 2)
            .and_then(|d| d.record.stand.as_ref())
            .expect("the request is the human's record");
        assert_eq!(stand.kind, crate::node::StandKind::Request);
        assert_eq!(
            stand.replying_to.as_deref(),
            Some("Two ways out: retry the upload, or raise the timeout.")
        );
    }

    #[test]
    fn an_edit_keeps_what_the_agent_said_when_it_made_it() {
        let events = vec![
            user(1, "u1", "the upload times out on big files, can you look"),
            assistant(2, "a2", "Raising the upload timeout to 60 seconds."),
            edit(3, "upload.rs"),
        ];
        let gate = CommitmentGate::default_table();
        let seg = DefaultSegmenter.segment(&events, &gate);
        assert_eq!(
            seg.episodes[0].episode.narration.as_deref(),
            Some("Raising the upload timeout to 60 seconds.")
        );

        // A message of the human's between the agent's words and the edit:
        // those words were not said for this edit.
        let events = vec![
            user(1, "u1", "the upload times out on big files, can you look"),
            assistant(2, "a2", "Raising the upload timeout to 60 seconds."),
            user(3, "u3", "also log the file size"),
            edit(4, "upload.rs"),
        ];
        let seg = DefaultSegmenter.segment(&events, &gate);
        assert_eq!(seg.episodes[0].episode.narration, None);
    }

    #[test]
    fn a_plain_request_with_no_marker_becomes_the_humans_record() {
        let events = vec![
            user(1, "u1", "the upload times out on big files, can you look"),
            assistant(2, "a2", "Raising the timeout."),
            edit(3, "upload.rs"),
        ];
        let gate = CommitmentGate::default_table();
        let seg = DefaultSegmenter.segment(&events, &gate);
        let d = seg
            .decisions
            .iter()
            .find(|d| d.turn_seq == 1)
            .expect("the request is a decision");
        let stand = d.record.stand.as_ref().expect("a stand");
        assert_eq!(stand.kind, crate::node::StandKind::Request);
        assert_eq!(d.record.epitome, stand.words);
        assert_eq!(d.record.fact_status, FactStatus::Observed);
    }

    #[test]
    fn a_standing_rule_is_labelled_a_rule() {
        let events = vec![
            user(1, "u1", "From now on never use unwrap in the parser."),
            assistant(2, "a2", "Replacing the unwraps."),
            edit(3, "parser.rs"),
        ];
        let gate = CommitmentGate::default_table();
        let seg = DefaultSegmenter.segment(&events, &gate);
        let d = seg
            .decisions
            .iter()
            .find(|d| d.turn_seq == 1 && d.record.decided_by.is_none())
            .expect("the rule is a decision");
        assert_eq!(
            d.record.stand.as_ref().map(|s| s.kind),
            Some(crate::node::StandKind::Rule)
        );
    }

    #[test]
    fn a_turn_that_governs_no_change_carries_no_stand() {
        // The stand is set by the link only: a human decision no change was
        // made under stays an ordinary (gated) decision.
        let events = vec![
            user(1, "u1", "We must use prepared statements everywhere."),
            assistant(2, "a2", "Noted."),
        ];
        let gate = CommitmentGate::default_table();
        let seg = DefaultSegmenter.segment(&events, &gate);
        assert!(seg.decisions.iter().all(|d| d.record.stand.is_none()));
    }

    #[test]
    fn a_dialog_answer_that_governs_is_labelled_an_answer() {
        let events = vec![
            assistant(1, "a1", "Which store should the cache use?"),
            ev(
                2,
                "u2",
                EventKind::UserTurn {
                    text: String::new(),
                    parts: vec![crate::model::Part::Answer {
                        question: "Which store should the cache use?".to_string(),
                        options: vec!["Redis".to_string(), "In-process LRU".to_string()],
                        answers: vec!["In-process LRU".to_string()],
                    }],
                },
            ),
            assistant(3, "a3", "Using an in-process LRU."),
            edit(4, "cache.rs"),
        ];
        let gate = CommitmentGate::default_table();
        let seg = DefaultSegmenter.segment(&events, &gate);
        let human: Vec<_> = seg
            .decisions
            .iter()
            .filter(|d| d.turn_seq == 2 && d.record.decided_by.is_none())
            .collect();
        assert!(!human.is_empty(), "the answer is a decision");
        for d in human {
            let stand = d.record.stand.as_ref().expect("a stand");
            assert_eq!(stand.kind, crate::node::StandKind::Answer);
            assert!(stand.words.contains("In-process LRU"), "{}", stand.words);
        }
    }

    #[test]
    fn rewind_supersedes_decisions_in_rewound_region_and_binds_only_to_survivor() {
        // Decision A at turn 1; rewind back to turn 1 happens at turn 3 (so turn 2
        // is rewound away); decision B at turn 5; edit at turn 6.
        let events = vec![
            user(1, "m1", "Let's use Postgres for storage."),
            user(2, "m2", "Actually we must use MySQL instead."),
            ev(
                3,
                "r1",
                EventKind::Rewind {
                    to_event: "m1".into(),
                },
            ),
            user(5, "m5", "We will use Redis for the cache."),
            edit(6, "cache.rs"),
        ];
        let gate = CommitmentGate::default_table();
        let seg = DefaultSegmenter.segment(&events, &gate);

        // Turn 2's decision is in the rewound region (2 in (1, 3]) → superseded.
        let d2 = seg
            .decisions
            .iter()
            .find(|d| d.turn_seq == 2)
            .expect("turn-2 decision exists");
        assert_eq!(
            d2.record.superseded_by,
            Some(NodeId::new("rewind:s1:3")),
            "turn-2 decision must be superseded by the rewind marker"
        );

        // The rewound-to target (turn 1) survives.
        let d1 = seg.decisions.iter().find(|d| d.turn_seq == 1).unwrap();
        assert!(d1.record.superseded_by.is_none());

        // Decision B (turn 5) survives.
        let d5 = seg.decisions.iter().find(|d| d.turn_seq == 5).unwrap();
        assert!(d5.record.superseded_by.is_none());

        // Verbatim conversation span for the superseded turn 2 is still present.
        assert!(
            seg.conversations.iter().any(|c| c.turn_range.start == 2),
            "verbatim span for the rewound turn must be preserved"
        );

        // The edit binds to the most-recent NON-superseded decision (B), never A2.
        // Turn 1 is still in force, so it is in the human context set.
        let edges = DefaultBinder.bind(&seg);
        let produced: Vec<_> = edges
            .iter()
            .filter(|e| e.relation == crate::node::Relation::Produced)
            .collect();
        assert_eq!(produced.len(), 1);
        assert_eq!(produced[0].from, NodeId::new("decision:s1:5"));
        assert!(edges.iter().all(|e| e.from != NodeId::new("decision:s1:2")
            && e.from != NodeId::new("conversation:s1:2")));
        assert!(edges
            .iter()
            .any(|e| e.from == NodeId::new("conversation:s1:1")
                && e.relation == crate::node::Relation::Governs));
    }

    #[test]
    fn compaction_range_supersedes_contained_decisions() {
        // Compaction replaces seqs [1, 3): turns 1 and 2 are compacted out.
        let events = vec![
            user(1, "m1", "Let's use Postgres for storage."),
            user(2, "m2", "Use SQLx instead of Diesel for queries."),
            ev(3, "c1", EventKind::Compaction { replaced: 1..3 }),
            user(4, "m4", "We will use Redis for the cache."),
        ];
        let gate = CommitmentGate::default_table();
        let seg = DefaultSegmenter.segment(&events, &gate);

        let marker = NodeId::new("compaction:s1:1-3");
        for seq in [1u64, 2] {
            let d = seg.decisions.iter().find(|d| d.turn_seq == seq).unwrap();
            assert_eq!(
                d.record.superseded_by,
                Some(marker.clone()),
                "turn {seq} should be compacted out"
            );
        }
        // Turn 4 is outside the range → survives.
        let d4 = seg.decisions.iter().find(|d| d.turn_seq == 4).unwrap();
        assert!(d4.record.superseded_by.is_none());

        // Verbatim spans for the compacted turns are still present (lossless).
        assert!(seg.conversations.iter().any(|c| c.turn_range.start == 1));
        assert!(seg.conversations.iter().any(|c| c.turn_range.start == 2));
    }

    #[test]
    fn rewind_to_unknown_target_is_a_flagged_no_op() {
        // The rewind target does not exist → no decision is superseded; panic-free.
        let events = vec![
            user(1, "m1", "Let's use Postgres for storage."),
            ev(
                2,
                "r1",
                EventKind::Rewind {
                    to_event: "does-not-exist".into(),
                },
            ),
        ];
        let gate = CommitmentGate::default_table();
        let seg = DefaultSegmenter.segment(&events, &gate);
        assert!(seg
            .decisions
            .iter()
            .all(|d| d.record.superseded_by.is_none()));
    }

    #[test]
    fn supersede_marking_is_deterministic_across_runs() {
        let events = vec![
            user(1, "m1", "Let's use Postgres."),
            user(2, "m2", "We must use MySQL instead."),
            ev(
                3,
                "r1",
                EventKind::Rewind {
                    to_event: "m1".into(),
                },
            ),
            ev(4, "c1", EventKind::Compaction { replaced: 2..3 }),
        ];
        let gate = CommitmentGate::default_table();
        let a = DefaultSegmenter.segment(&events, &gate);
        let b = DefaultSegmenter.segment(&events, &gate);
        assert_eq!(a, b);
    }

    #[test]
    fn epitome_does_not_split_mid_identifier() {
        // A `.` inside an identifier must not truncate the epitome.
        let t = "please use module.exports here for the config";
        let off = t.find("use").unwrap();
        let e = epitome_of(t, off);
        assert!(
            e.contains("module.exports"),
            "epitome truncated mid-identifier: {e}"
        );
    }

    #[test]
    fn best_committal_anchors_on_the_request_not_the_analysis() {
        let gate = CommitmentGate::default_table();
        // Sentence 1 is pasted analysis (marker "using"); sentence 2 is the real
        // request (marker "please add"). The epitome must follow the request.
        let prose =
            "this enumerates rows using a kind_label filter. please add a healthcheck endpoint";
        let markers = gate.evaluate(prose);
        let off =
            best_committal_offset(prose, &markers, &gate).expect("a committal sentence exists");
        let e = epitome_of(prose, off).to_lowercase();
        assert!(
            e.contains("healthcheck"),
            "epitome should follow the request: {e}"
        );
        assert!(
            !e.contains("enumerates"),
            "epitome must not be the analysis clause: {e}"
        );
    }

    #[test]
    fn bare_question_seeds_no_decision_even_with_a_strong_marker() {
        let gate = CommitmentGate::default_table();
        // "migrate to" is a Strong DecisionVerb, but the whole turn is a question.
        let prose = "do we really need to migrate to postgres ?";
        let markers = gate.evaluate(prose);
        assert!(!markers.is_empty());
        assert!(
            best_committal_offset(prose, &markers, &gate).is_none(),
            "a bare question must not seed a decision"
        );
    }

    // --- structured answers (Part::Answer) -----------------------------------

    fn answered(seq: u64, text: &str, parts: Vec<Part>) -> CaptureEvent {
        ev(
            seq,
            &format!("ans-{seq}"),
            EventKind::UserTurn {
                text: text.to_string(),
                parts,
            },
        )
    }

    fn answer(question: &str, options: &[&str], answers: &[&str]) -> Part {
        Part::Answer {
            question: question.to_string(),
            options: options.iter().map(|s| (*s).to_string()).collect(),
            answers: answers.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    #[test]
    fn a_pick_among_offered_options_is_a_human_decision_with_its_options() {
        // No lexical marker anywhere in "CTRL_BREAK (Recommended)": the decision
        // comes from the shape of the record, not from the words.
        let gate = CommitmentGate::default_table();
        let events = vec![
            answered(
                4,
                "",
                vec![answer(
                    "How should graceful stop be triggered on Windows?",
                    &[
                        "CTRL_BREAK (Recommended)",
                        "Named event object",
                        "Admin drain RPC",
                    ],
                    &["CTRL_BREAK (Recommended)"],
                )],
            ),
            edit(5, "/repo/src/server.rs"),
        ];
        let seg = DefaultSegmenter.segment(&events, &gate);

        assert_eq!(seg.decisions.len(), 1);
        let d = &seg.decisions[0];
        assert_eq!(d.node_id.as_str(), "decision:s1:4");
        assert_eq!(
            d.record.epitome,
            "How should graceful stop be triggered on Windows? \u{2192} CTRL_BREAK (Recommended)"
        );
        assert_eq!(d.record.fact_status, FactStatus::Observed);
        assert_eq!(
            d.record.decided_by, None,
            "the human decided, not the model"
        );
        assert_eq!(
            d.record
                .considered_options
                .iter()
                .map(|o| (o.text.as_str(), o.chosen))
                .collect::<Vec<_>>(),
            vec![
                ("CTRL_BREAK (Recommended)", true),
                ("Named event object", false),
                ("Admin drain RPC", false),
            ]
        );

        assert_eq!(seg.conversations.len(), 1);
        let c = &seg.conversations[0];
        assert_eq!(c.turn_range, 4..5);
        assert_eq!(c.markers.len(), 1);
        assert_eq!(c.markers[0].rule_id, ANSWER_RULE_ID);
        assert_eq!(c.markers[0].category, MarkerCategory::Confirmation);
        // The marker points at the answer inside the span text.
        let m = &c.markers[0];
        assert_eq!(
            &c.text[m.offset..m.offset + m.matched_text.len()],
            m.matched_text
        );

        // And the choice binds to the edit that follows it.
        use crate::binder::{Binder, DefaultBinder};
        let edges = DefaultBinder.bind(&seg);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].from.as_str(), "decision:s1:4");
    }

    #[test]
    fn a_typed_answer_to_a_question_with_options_still_records_the_question() {
        // The human rejected every offered option and wrote their own: no option
        // is marked chosen, the answer is kept verbatim.
        let gate = CommitmentGate::default_table();
        let events = vec![answered(
            2,
            "",
            vec![answer(
                "What do you want me to drive to?",
                &["Land repairs, ship", "Everything except CFG"],
                &["everything gets fixed, no loose ends"],
            )],
        )];
        let seg = DefaultSegmenter.segment(&events, &gate);
        assert_eq!(seg.decisions.len(), 1);
        let d = &seg.decisions[0].record;
        assert!(d
            .epitome
            .ends_with("\u{2192} everything gets fixed, no loose ends"));
        assert!(d.considered_options.iter().all(|o| !o.chosen));
    }

    #[test]
    fn a_free_form_answer_goes_through_the_ordinary_gate() {
        let gate = CommitmentGate::default_table();
        // No options recorded: an operational reply carries no commitment and
        // seeds nothing; a committal one seeds a decision that keeps its question.
        let events = vec![
            answered(
                1,
                "",
                vec![answer(
                    "Can you open the link in the same browser?",
                    &[],
                    &["I verified it"],
                )],
            ),
            answered(
                2,
                "",
                vec![answer(
                    "Which database should the orders service use?",
                    &[],
                    &["We will use Postgres for the orders service."],
                )],
            ),
        ];
        let seg = DefaultSegmenter.segment(&events, &gate);
        // Both exchanges are kept as conversation, with the confirmation marker.
        assert_eq!(seg.conversations.len(), 2);
        assert_eq!(seg.decisions.len(), 1);
        let d = &seg.decisions[0];
        assert_eq!(d.node_id.as_str(), "decision:s1:2");
        assert_eq!(
            d.record.epitome,
            "Which database should the orders service use? \u{2192} We will use Postgres for the orders service."
        );
        assert!(d.record.considered_options.is_empty());
    }

    #[test]
    fn several_answers_in_one_turn_share_one_conversation_and_keep_distinct_ids() {
        let gate = CommitmentGate::default_table();
        let events = vec![answered(
            7,
            "",
            vec![
                answer(
                    "Which version runs the demo?",
                    &["1.2.18 build", "Installed 1.2.14"],
                    &["1.2.18 build"],
                ),
                answer("Empty question is skipped", &["a", "b"], &["  "]),
                answer(
                    "Ship now or wait?",
                    &["Ship now", "Wait for the fixes"],
                    &["Wait for the fixes"],
                ),
            ],
        )];
        let seg = DefaultSegmenter.segment(&events, &gate);
        assert_eq!(seg.conversations.len(), 1, "one span per turn");
        assert_eq!(seg.conversations[0].markers.len(), 2);
        assert_eq!(
            seg.decisions
                .iter()
                .map(|d| d.node_id.as_str())
                .collect::<Vec<_>>(),
            vec!["decision:s1:7", "decision:s1:7:a1"]
        );
    }

    #[test]
    fn answers_and_typed_prose_in_one_turn_join_one_conversation() {
        let gate = CommitmentGate::default_table();
        let events = vec![answered(
            3,
            "We will use Redis for the cache.",
            vec![answer(
                "Ship now or wait?",
                &["Ship now", "Wait"],
                &["Wait"],
            )],
        )];
        let seg = DefaultSegmenter.segment(&events, &gate);
        assert_eq!(seg.conversations.len(), 1);
        let c = &seg.conversations[0];
        assert!(c.text.starts_with("Ship now or wait? \u{2192} Wait\n"));
        assert!(c.text.ends_with("We will use Redis for the cache."));
        // Every marker still points at its own text after the join.
        for m in &c.markers {
            assert_eq!(
                &c.text[m.offset..m.offset + m.matched_text.len()],
                m.matched_text
            );
        }
        assert_eq!(
            seg.decisions
                .iter()
                .map(|d| d.node_id.as_str())
                .collect::<Vec<_>>(),
            vec!["decision:s1:3", "decision:s1:3:a1"]
        );
    }

    #[test]
    fn a_long_question_enters_the_epitome_as_its_last_sentence() {
        let lead = "The installer refuses to run next to a registered install. ".repeat(8);
        let question = format!("{lead}How should I run the installer check?");
        assert!(question.chars().count() > MAX_EPITOME_CHARS);
        assert_eq!(
            question_for_epitome(&question),
            "How should I run the installer check?"
        );
        // A short one is kept whole, on one line.
        assert_eq!(
            question_for_epitome("Ship now\nor wait?"),
            "Ship now or wait?"
        );
        // Never panics, never exceeds the cap by more than the ellipsis.
        let runaway = "é".repeat(2000);
        assert_eq!(
            question_for_epitome(&runaway).chars().count(),
            MAX_EPITOME_CHARS + 1
        );
    }

    #[test]
    fn an_answer_in_a_rewound_region_is_superseded_like_any_decision() {
        let gate = CommitmentGate::default_table();
        let events = vec![
            user(1, "m1", "Let's use Postgres for storage."),
            answered(
                2,
                "",
                vec![answer(
                    "Ship now or wait?",
                    &["Ship now", "Wait"],
                    &["Ship now"],
                )],
            ),
            ev(
                3,
                "r1",
                EventKind::Rewind {
                    to_event: "m1".into(),
                },
            ),
        ];
        let seg = DefaultSegmenter.segment(&events, &gate);
        let ans = seg
            .decisions
            .iter()
            .find(|d| d.node_id.as_str() == "decision:s1:2")
            .expect("the answer is seeded");
        assert_eq!(
            ans.record.superseded_by.as_ref().map(NodeId::as_str),
            Some("rewind:s1:3")
        );
    }
}
