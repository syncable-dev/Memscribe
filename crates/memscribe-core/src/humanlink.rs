//! The human-turn link: which message of the human's governs each code change.
//!
//! The decision binder links an edit to the newest *decision* of anyone, and the
//! agent almost always writes a decision-like sentence between the human's
//! request and the edit, so that sentence wins. Measured on 110 Claude Code
//! changes the human decided or approved, that binder named the right human
//! message 22% of the time. This module is the rule that replaced it for the
//! human side, tested on a fresh, frozen exam of 122 such changes (Aletheia v2
//! plan, sections 3q/3r): the governing message is right 79% of the time, and
//! the last three kept messages of the governing stretch contain it 86% of the
//! time.
//!
//! The rule, all deterministic:
//!
//! 1. **Edit epochs.** Every agent message that is followed by an edit closes
//!    an epoch; the human turns between two such messages form one epoch. A
//!    change belongs to the epoch its own message sits in.
//! 2. **Skips.** Status pings ("status ?", "continue"), machine text (ids,
//!    attached-file lists), answers to process dialogs (push? sign in?) whose
//!    diff is not about that action, and pure information questions ("how did
//!    we shrink the store?") do not govern a change.
//! 3. **Governing epoch.** Walk back from the change to the latest epoch that
//!    still has a kept human turn; its last kept turn governs, unless one of the
//!    epoch's last three kept turns shares clearly more rare words with the diff
//!    and the agent's narration (score ≥ 2 × the latest's + 10, summed inverse
//!    document frequency over the session so far).
//! 4. **Context set.** The last three kept turns of the governing epoch.
//!
//! The link says which human message the change was made under. That message
//! becomes the human's governance record (a decision carrying a
//! [`crate::node::HumanStand`]: the kind of message, the human's words, what
//! they approved). It does not say the human decided *how* the change was
//! made: two strong readers agree on that only about 60% of the time beyond
//! chance, so it is no fact to store. A model downstream may rank the records;
//! it must never drop one.
//!
//! Everything here is a pure function of the event stream up to each change, so
//! a link never moves when the transcript grows.

use regex::Regex;
use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;
use time::OffsetDateTime;

use crate::model::Diff;
use crate::node::{HumanStand, StandKind};

/// How many kept turns of the governing epoch the context set holds, and how
/// many the overlap switch looks at.
pub const CONTEXT_TURNS: usize = 3;
/// The overlap switch: an earlier turn of the epoch replaces the latest when its
/// score is at least `SWITCH_RATIO × latest + SWITCH_MARGIN`.
const SWITCH_RATIO: f64 = 2.0;
/// See [`SWITCH_RATIO`].
const SWITCH_MARGIN: f64 = 10.0;
/// Characters of a turn that count toward the session's vocabulary.
const VOCAB_CHARS: usize = 8000;
/// Characters of a human turn's link text that are compared with the change.
const LINK_CHARS: usize = 12000;
/// Diff lines per side (added / removed) compared with the turns.
const DIFF_LINES: usize = 400;
/// An approval this short also carries what it approves (the agent's
/// preceding message), since "yes, do that" shares no words with the code.
const APPROVAL_CARRY_CHARS: usize = 200;
/// How much of the agent message a human turn replies to is kept (its tail):
/// what an approval carries, and the stand's `replying_to`.
const APPROVAL_PROPOSAL_CHARS: usize = 1500;
/// Characters of the human's words a governance record keeps.
pub const STAND_WORDS_CHARS: usize = 4000;
/// The prefix Claude Code used to surface a message typed mid-turn.
const QUEUED_PREFIX: &str = "The user sent a new message while you were working:";

/// Who spoke a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speaker {
    /// The human at the keyboard (typed, or answered the tool's dialog).
    Human,
    /// The agent.
    Agent,
}

/// One turn as the link sees it. Built once per turn by [`human_turn`] /
/// [`agent_turn`]; every field is a deterministic function of the turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkTurn {
    /// The session the turn belongs to.
    pub session_id: String,
    /// The turn's event seq.
    pub seq: u64,
    /// The turn's source timestamp.
    pub timestamp: OffsetDateTime,
    /// Who spoke.
    pub speaker: Speaker,
    /// What the link stores as the turn's text: the human's own words (a
    /// dialog: `question → answer`), or the agent's message.
    pub text: String,
    /// The human answered the tool's question dialog (not typed text).
    pub dialog: bool,
    /// The turn does not count toward the session's vocabulary (a dialog
    /// answer is a tool result, not a message).
    pub vocab: Vec<String>,
    /// Sorted tokens compared with a change (human turns only).
    pub link_tokens: Vec<String>,
    /// The skip flags (human turns only).
    pub skip: Skips,
    /// The turn starts a new message: an agent message or a typed human turn
    /// closes the change before it. A dialog answer or a harness turn does not.
    pub starts_message: bool,
    /// What the human's governance record says if this turn governs a change:
    /// kind, words, the agent message it replied to (human turns only).
    pub stand: Option<HumanStand>,
}

/// Why a human turn may not govern a change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Skips {
    /// A status ping: "status ?", "any update", "continue".
    pub status: bool,
    /// Machine text: ids, a bare attached-file list.
    pub machine: bool,
    /// A pure information question with no instruction in it.
    pub side_question: bool,
    /// An answer to a process dialog (push, sign in, commit, …). Skipped only
    /// when the diff shares fewer than two rare words with it.
    pub process_dialog: bool,
}

/// One code edit as the link sees it.
#[derive(Clone, Copy, Debug)]
pub struct LinkEdit<'a> {
    /// The session the edit belongs to.
    pub session_id: &'a str,
    /// The edit's event seq.
    pub seq: u64,
    /// The edit's diff.
    pub diff: &'a Diff,
}

/// The link for one edit: indexes into the `turns` slice given to [`link`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditLink {
    /// Index of the edit in the `edits` slice given to [`link`].
    pub edit: usize,
    /// The human turn that governs the edit.
    pub governing: usize,
    /// The context set: up to [`CONTEXT_TURNS`] kept turns of the governing
    /// epoch, oldest first. Always contains `governing`.
    pub context: Vec<usize>,
}

/// Build the link view of a human turn: `text` is the turn's flattened text,
/// `answers` its dialog answers as `(question, options, answers)`, and
/// `last_agent` the agent's most recent message before it (what a short
/// approval approves, and what the stand records the turn replied to). `None` when nothing in the turn is the human's (a
/// harness turn). `words` is the gate's projection of `text` with no substance
/// bar ([`crate::gate::CommitmentGate::human_words`]).
#[must_use]
pub fn human_turn(
    session_id: &str,
    seq: u64,
    timestamp: OffsetDateTime,
    text: &str,
    words: Option<String>,
    answers: &[(String, Vec<String>, Vec<String>)],
    last_agent: Option<&str>,
) -> Option<LinkTurn> {
    let words = words.map(|w| strip_queued(&w));
    let words = words.filter(|w| !w.trim().is_empty());
    let answered: Vec<&(String, Vec<String>, Vec<String>)> = answers
        .iter()
        .filter(|(q, _, a)| !q.trim().is_empty() && a.iter().any(|x| !x.trim().is_empty()))
        .collect();
    // The turn as the research rule read it: harness blocks out, entities
    // decoded, no line filter. The gate's projection (`words`) drops lines that
    // matter here: a vented "…code-review ????" line is still the human's
    // instruction, and "…videre." after a question makes the turn more than a
    // question. The projection is only what gets stored when it has words.
    let raw = link_words(text);
    let typed = if raw.chars().any(char::is_alphabetic) {
        Some(raw)
    } else {
        words.clone()
    };
    if answered.is_empty() && typed.is_none() {
        return None;
    }
    let dialog = !answered.is_empty();
    let (own, link_text, question) = if dialog {
        let mut lines = Vec::new();
        let mut own = Vec::new();
        let mut questions = Vec::new();
        for (q, opts, a) in &answered {
            let a = a
                .iter()
                .map(|x| x.trim())
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join("; ");
            let mut line = format!("Q: {}", q.trim());
            if !opts.is_empty() {
                line.push_str(" | options: ");
                line.push_str(&opts.join(" / "));
            }
            line.push_str(" → ANSWER: ");
            line.push_str(&a);
            lines.push(line);
            own.push(a);
            questions.push(q.trim().to_string());
        }
        if let Some(w) = &typed {
            lines.push(w.clone());
            own.push(w.clone());
        }
        (own.join("\n"), lines.join("\n"), questions.join("\n"))
    } else {
        let w = typed.clone().unwrap_or_default();
        (w.clone(), w, String::new())
    };
    let norm = normalize_ws(&own);
    let approval = !dialog && is_approval(&norm) && !refuses_the_step_asked(&norm, last_agent);
    let mut link_text = link_text;
    // Whatever the label, a reply to the proposal is about the proposal's
    // words: "ok, but not yet" must still link to an edit made against it.
    if !dialog && opens_with_assent(&norm) && own.chars().count() < APPROVAL_CARRY_CHARS {
        if let Some(prop) = last_agent {
            link_text.push('\n');
            link_text.push_str(tail_chars(prop, APPROVAL_PROPOSAL_CHARS));
        }
    }
    let skip = Skips {
        // As in the research rule, a dialog answer is judged on the answer
        // alone: picking "Continue" is a go-on, not a decision.
        status: is_status(&norm),
        machine: is_machine(&own, text),
        side_question: !dialog && is_side_question(&norm),
        process_dialog: dialog && PROCESS_Q.get().is_match(&question),
    };
    let rule = !dialog && !approval && is_rule(&norm);
    let kind = if dialog {
        StandKind::Answer
    } else if approval {
        StandKind::Approval
    } else if rule {
        StandKind::Rule
    } else {
        StandKind::Request
    };
    let stored = if dialog {
        answered
            .iter()
            .map(|(q, _, a)| format!("{} → {}", q.trim(), a.join("; ")))
            .chain(words.clone())
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        words.clone().or_else(|| typed.clone()).unwrap_or_default()
    };
    let stand = HumanStand {
        kind,
        words: capped(&stored, STAND_WORDS_CHARS),
        replying_to: last_agent
            .map(|p| tail_chars(p.trim(), APPROVAL_PROPOSAL_CHARS).to_string())
            .filter(|p| !p.is_empty()),
    };
    Some(LinkTurn {
        session_id: session_id.to_string(),
        seq,
        timestamp,
        speaker: Speaker::Human,
        text: stored,
        dialog,
        vocab: if dialog {
            Vec::new()
        } else {
            sorted(tokens(head_chars(text, VOCAB_CHARS)))
        },
        link_tokens: sorted(tokens(head_chars(&link_text, LINK_CHARS))),
        skip,
        starts_message: !dialog,
        stand: Some(stand),
    })
}

/// Build the link view of an agent message. `None` for an empty message (a
/// tool-only or thinking-only turn).
#[must_use]
pub fn agent_turn(
    session_id: &str,
    seq: u64,
    timestamp: OffsetDateTime,
    text: &str,
) -> Option<LinkTurn> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(LinkTurn {
        session_id: session_id.to_string(),
        seq,
        timestamp,
        speaker: Speaker::Agent,
        text: text.to_string(),
        dialog: false,
        vocab: sorted(tokens(head_chars(text, VOCAB_CHARS))),
        link_tokens: Vec::new(),
        skip: Skips::default(),
        starts_message: true,
        stand: None,
    })
}

/// A turn that is not the human's and not the agent's message (a harness or
/// tool-injected user record): it counts toward the vocabulary only.
#[must_use]
pub fn harness_turn(
    session_id: &str,
    seq: u64,
    timestamp: OffsetDateTime,
    text: &str,
) -> Option<LinkTurn> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(LinkTurn {
        session_id: session_id.to_string(),
        seq,
        timestamp,
        speaker: Speaker::Agent,
        text: String::new(),
        dialog: false,
        vocab: sorted(tokens(head_chars(text, VOCAB_CHARS))),
        link_tokens: Vec::new(),
        skip: Skips::default(),
        starts_message: false,
        stand: None,
    })
}

/// Link every edit to the human turn that governs it. `turns` and `edits` may
/// hold several sessions in any order; each session is linked on its own, in
/// seq order. An edit with no human turn before it gets no link.
#[must_use]
pub fn link(turns: &[LinkTurn], edits: &[LinkEdit<'_>]) -> Vec<EditLink> {
    let mut sessions: BTreeSet<&str> = BTreeSet::new();
    sessions.extend(turns.iter().map(|t| t.session_id.as_str()));
    sessions.extend(edits.iter().map(|e| e.session_id));
    let mut out = Vec::new();
    for s in sessions {
        let mut items: Vec<(u64, Item)> = Vec::new();
        items.extend(
            turns
                .iter()
                .enumerate()
                .filter(|(_, t)| t.session_id == s)
                .map(|(i, t)| (t.seq, Item::Turn(i))),
        );
        items.extend(
            edits
                .iter()
                .enumerate()
                .filter(|(_, e)| e.session_id == s)
                .map(|(i, e)| (e.seq, Item::Edit(i))),
        );
        items.sort_by_key(|(seq, it)| (*seq, matches!(it, Item::Edit(_))));
        Session::default().run(turns, edits, &items, &mut out);
    }
    out.sort_by_key(|l| l.edit);
    out
}

#[derive(Clone, Copy, Debug)]
enum Item {
    Turn(usize),
    Edit(usize),
}

/// The last message before an edit, as far as epochs care.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Last {
    Agent(usize),
    Human,
}

/// One change: the edits under one message, linked together.
#[derive(Debug)]
struct Change {
    /// The agent message the edits sit under, if any.
    anchor: Option<usize>,
    /// Edit epochs closed before this change's own message.
    k0: usize,
    /// Human turns before the change's first edit.
    humans_before: usize,
    edits: Vec<usize>,
}

#[derive(Debug, Default)]
struct Session {
    df: HashMap<String, u32>,
    n: u32,
    /// Agent messages so far that were followed by an edit.
    epochs: usize,
    last: Option<Last>,
    /// Whether the last agent message has been counted as an edit message.
    last_counted: bool,
    /// Human turns so far: (turn index, epoch).
    humans: Vec<(usize, usize)>,
    open: Option<Change>,
}

impl Session {
    fn run(
        mut self,
        turns: &[LinkTurn],
        edits: &[LinkEdit<'_>],
        items: &[(u64, Item)],
        out: &mut Vec<EditLink>,
    ) {
        for (_, it) in items {
            match *it {
                Item::Turn(i) => {
                    let t = &turns[i];
                    if t.starts_message {
                        self.close(turns, edits, out);
                    }
                    for tok in &t.vocab {
                        *self.df.entry(tok.clone()).or_insert(0) += 1;
                    }
                    if !t.vocab.is_empty() || t.starts_message {
                        self.n += 1;
                    }
                    match t.speaker {
                        Speaker::Human => {
                            self.humans.push((i, self.epochs));
                            if t.starts_message {
                                self.last = Some(Last::Human);
                            }
                        }
                        Speaker::Agent if t.starts_message => {
                            self.last = Some(Last::Agent(i));
                            self.last_counted = false;
                        }
                        Speaker::Agent => {}
                    }
                }
                Item::Edit(e) => {
                    if let Some(c) = &mut self.open {
                        c.edits.push(e);
                        continue;
                    }
                    let (anchor, k0) = match self.last {
                        Some(Last::Agent(a)) => {
                            if !self.last_counted {
                                self.epochs += 1;
                                self.last_counted = true;
                            }
                            (Some(a), self.epochs - 1)
                        }
                        _ => (None, self.epochs),
                    };
                    self.open = Some(Change {
                        anchor,
                        k0,
                        humans_before: self.humans.len(),
                        edits: vec![e],
                    });
                }
            }
        }
        self.close(turns, edits, out);
    }

    fn idf(&self, tok: &str) -> f64 {
        let df = f64::from(self.df.get(tok).copied().unwrap_or(0));
        ((f64::from(self.n) + 1.0) / (df + 1.0)).ln() + 0.5
    }

    fn close(&mut self, turns: &[LinkTurn], edits: &[LinkEdit<'_>], out: &mut Vec<EditLink>) {
        let Some(change) = self.open.take() else {
            return;
        };
        let Some((governing, context)) = self.predict(turns, edits, &change) else {
            return;
        };
        for &e in &change.edits {
            out.push(EditLink {
                edit: e,
                governing,
                context: context.clone(),
            });
        }
    }

    fn predict(
        &self,
        turns: &[LinkTurn],
        edits: &[LinkEdit<'_>],
        change: &Change,
    ) -> Option<(usize, Vec<usize>)> {
        let before = &self.humans[..change.humans_before];
        let &(latest, _) = before.last()?;
        let mut diff_text = String::new();
        for &e in &change.edits {
            diff_text.push_str(&diff_evidence(edits[e].diff));
            diff_text.push('\n');
        }
        let diff_tokens = tokens(&diff_text);
        let mut evidence = diff_tokens.clone();
        if let Some(a) = change.anchor {
            evidence.extend(tokens(&turns[a].text));
        }
        let min_rare = ((f64::from(self.n) + 1.0) / 6.0).ln() + 0.5;
        let dropped = |i: usize| {
            let s = turns[i].skip;
            if s.process_dialog {
                let rare = turns[i]
                    .link_tokens
                    .iter()
                    .filter(|t| diff_tokens.contains(t.as_str()) && self.idf(t) >= min_rare)
                    .count();
                if rare < 2 {
                    return true;
                }
            }
            s.status || s.machine || s.side_question
        };
        // The governing epoch: the latest one, counting back from the change's
        // own, that still has a kept turn.
        let mut group: Vec<usize> = Vec::new();
        let mut current: Option<usize> = None;
        for &(i, g) in before.iter().rev() {
            let g = g.min(change.k0);
            if current.is_some_and(|c| c != g) && !group.is_empty() {
                break;
            }
            current = Some(g);
            if !dropped(i) {
                group.push(i);
            }
        }
        if group.is_empty() {
            group.push(latest);
        }
        group.reverse();
        let tail = &group[group.len().saturating_sub(CONTEXT_TURNS)..];
        let mut pick = *group.last().expect("group is never empty");
        if group.len() > 1 {
            let score = |i: usize| -> f64 {
                turns[i]
                    .link_tokens
                    .iter()
                    .filter(|t| evidence.contains(t.as_str()))
                    .map(|t| self.idf(t))
                    .sum()
            };
            // Ties go to the later turn, so the latest keeps a tie.
            let mut best = tail[0];
            let mut best_score = score(best);
            for &i in &tail[1..] {
                let s = score(i);
                if s >= best_score {
                    best = i;
                    best_score = s;
                }
            }
            if best != pick && best_score >= SWITCH_RATIO * score(pick) + SWITCH_MARGIN {
                pick = best;
            }
        }
        Some((pick, tail.to_vec()))
    }
}

/// The words of a diff that the turns are compared with: the last three path
/// components and the added and removed lines.
fn diff_evidence(diff: &Diff) -> String {
    let path = diff.path.to_string_lossy().replace('\\', "/");
    let comps: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
    let mut out = comps[comps.len().saturating_sub(3)..].join(" ");
    let mut plus = Vec::new();
    let mut minus = Vec::new();
    if let Some(u) = &diff.unified {
        for line in u.lines() {
            if line.starts_with("+++") || line.starts_with("---") {
                continue;
            }
            if let Some(l) = line.strip_prefix('+') {
                plus.push(l);
            } else if let Some(l) = line.strip_prefix('-') {
                minus.push(l);
            }
        }
    } else {
        if let Some(n) = &diff.new {
            plus.extend(n.lines());
        }
        if let Some(o) = &diff.old {
            minus.extend(o.lines());
        }
    }
    for l in plus
        .iter()
        .take(DIFF_LINES)
        .chain(minus.iter().take(DIFF_LINES))
    {
        out.push('\n');
        out.push_str(l);
    }
    out
}

// ---------------------------------------------------------------------------
// Turn features (ported unchanged from the frozen research rule)
// ---------------------------------------------------------------------------

/// A lazily compiled, case-insensitive regex.
struct Rx {
    pattern: &'static str,
    cell: OnceLock<Regex>,
}

impl Rx {
    const fn new(pattern: &'static str) -> Self {
        Rx {
            pattern,
            cell: OnceLock::new(),
        }
    }

    fn get(&self) -> &Regex {
        self.cell
            .get_or_init(|| Regex::new(self.pattern).expect("human-link pattern must compile"))
    }
}

static STATUS: Rx = Rx::new(
    r"(?i)^\W*(status|status\W*update|any (news|update)s?|update\??|progress|how('?s| is) it going|where are we|what('?s| is) (the )?status|how far|eta|are you done|done yet|still (working|running)|hello|hey|ping|\?+|continue|go on|keep going|carry on|fortsæt|videre)\W*$",
);
static STATUS_SHORT: Rx =
    Rx::new(r"(?i)\b(status|how (long|far)|what('?s| is) (the )?(status|progress)|any update)\b");
static MACHINE: Rx = Rx::new(
    r"(\b\w+_id\s*:\s*[\w-]{8,}|\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b)",
);
static FILES_ONLY: Rx = Rx::new(r"(?i)\A\s*# Files mentioned by the user:");
static PAIRED_TAG: Rx = Rx::new(r"(?s)<([\w:-]+)[^>]*>.*?</([\w:-]+)>");
static HEADING_OR_IMAGE: Rx = Rx::new(r"(?m)^#.*$|^\s*\S+\.(png|jpe?g|gif|webp):.*$");
static PROCESS_Q: Rx = Rx::new(
    r"(?i)\b(push|pull request|PR|draft PR|commit|merge|publish|deploy|upload|sign in|log ?in|logged in|credentials?|permission|click|approve the)\b",
);
static INFO_Q: Rx = Rx::new(
    r"(?i)^\W*(how|hoiw|why|what|when|where|who|which|is|are|was|were|did|does|do|has|have|hvad|hvordan|hvorfor|hvor|er|har|var|wait,? (what|how|why))\b",
);
static MODAL_Q: Rx = Rx::new(
    r"(?i)\b(can|could|can'?t|cant|should|shouldn'?t|would|will|won'?t|shall|kan|skal|vil|burde)\s+(you|we|i|u|du|vi)\b",
);
static IMPERATIVE: Rx = Rx::new(
    r"(?i)\b(please|make|add|fix|change|remove|delete|build|write|create|implement|use|update|rename|move|run|address|ensure|keep|set|put|go ahead|do it|lav|ret|tilføj|fjern|slet|skriv|brug|sørg|ændr)\b",
);
static FILLER: Rx =
    Rx::new(r"(?i)^\W*((well+|wait|ok(ay)?|hmm+|so|but|and|also|hold on|btw)\b[\s,.!]*)+");
static APPROVE: Rx = Rx::new(
    r"(?i)^\W*(yes|yeah|yep|yup|ok|okay|sure|go ahead|go for it|go on|do it|do that|do so|sounds good|looks good|lgtm|approved?|perfect|great|good to go|correct|exactly|right|please do|proceed|continue|ship it|agreed?|fine|ja|jep|option \w+|[1-9a-d]\)?)\b",
);
static APPROVE_WORD: Rx = Rx::new(r"(?i)^\W*(accept|approved?|i approve|confirmed)\b");
// Bare assent is different from a greeting or an instruction to confirm a fact.
static ASSENT: Rx = Rx::new(r"(?i)^\W*(good|confirm)[.!]*$");
// "Good, do it", "Confirm. Go ahead": the words after the opener give the go-ahead.
static ASSENT_GO: Rx = Rx::new(
    r"(?i)^\W*(good( (idea|plan|point|call|catch))?|confirm)\W+(go ahead|go for it|go on|do it|do that|do so|please do|proceed|continue|ship it)\b",
);
static RULE: Rx = Rx::new(
    r"(?i)(from now on|going forward|from here on|as a rule|fremover|fra nu af|(never|aldrig) (again |ever )?(use|add|touch|change|edit|commit|push|delete|remove|call|run|write|import|merge|deploy|bump|skip|disable|bruge?|tilføje?|ændre?|slette?)|(always|altid) (use|add|run|check|keep|write|make|call|ask|commit|test|verify|bruge?|kør|tjek)|don'?t ever|do not ever|must (always|never))",
);
// Distinguish a hold on proceeding from rejection of an alternative
// ("Agreed, do not add X. Wire up Y."), and from a limit on it ("yes, but
// don't push": see `LIMIT`).
static HOLD: Rx = Rx::new(concat!(
    r"(?i)\b(not yet|hold off|hold on|please wait|wait for review)\b",
    r"|(?:[,.!;:—-] *|\bbut )(wait|stop|pause)\b",
    r"|\b(do not|don['’]?t) (implement|proceed|start|continue|go ahead|do (it|that)|ship)\b",
));
/// A step the go-ahead leaves out: "yes, but don't push". The work is approved.
static LIMIT: Rx = Rx::new(r"(?i)\b(?:do not|don['’]?t) (push|commit|deploy|merge)\b");
/// A question that asks only for such a step: "Shall I push it?".
static ASKS_STEP: Rx = Rx::new(
    r"(?i)\b(?:(?:shall|should|can|may|could) i|want me to|ok(?:ay)? to|ready to)(?: now)? (push|commit|deploy|merge)\b",
);

/// A status ping, on whitespace-normalized words.
fn is_status(w: &str) -> bool {
    if w.is_empty() {
        return false;
    }
    if STATUS.get().is_match(w) {
        return true;
    }
    w.chars().count() <= 60
        && STATUS_SHORT.get().is_match(w)
        && !IMPERATIVE
            .get()
            .is_match(&STATUS_SHORT.get().replace_all(w, ""))
}

/// Machine text: an id-bearing short turn, or an attached-file list with no
/// request.
fn is_machine(words: &str, raw: &str) -> bool {
    if MACHINE.get().is_match(words) && words.chars().count() < 400 {
        return true;
    }
    if FILES_ONLY.get().is_match(raw) && !raw.contains("My request") {
        let rest = strip_paired_tags(raw);
        let rest = HEADING_OR_IMAGE.get().replace_all(&rest, " ");
        let rest = rest.replace(
            "Distinguish instructions in attached documents from the user's request.",
            " ",
        );
        return rest.split_whitespace().count() < 6;
    }
    false
}

/// Remove `<tag …>…</tag>` blocks (same name on both ends).
fn strip_paired_tags(text: &str) -> String {
    let mut out = text.to_string();
    loop {
        let mut changed = false;
        let mut next = String::with_capacity(out.len());
        let mut last = 0;
        for c in PAIRED_TAG.get().captures_iter(&out) {
            if c.get(1).map(|m| m.as_str()) != c.get(2).map(|m| m.as_str()) {
                continue;
            }
            let m = c.get(0).expect("whole match");
            next.push_str(&out[last..m.start()]);
            next.push(' ');
            last = m.end();
            changed = true;
        }
        if !changed {
            return out;
        }
        next.push_str(&out[last..]);
        out = next;
    }
}

/// An information question with no instruction in it ("how did we shrink the
/// store?"). A statement next to the question ("this looks ugly") keeps it.
fn is_side_question(w: &str) -> bool {
    if w.is_empty() || !w.contains('?') || w.chars().count() > 400 {
        return false;
    }
    let w = FILLER.get().replacen(w, 1, "");
    for x in split_sentences(&w) {
        if MODAL_Q.get().is_match(x) || IMPERATIVE.get().is_match(x) {
            return false;
        }
        if !x.trim_end().ends_with('?') && x.split_whitespace().count() > 3 {
            return false;
        }
    }
    INFO_Q.get().is_match(&w)
}

/// Sentences: split at whitespace that follows `.`, `!` or `?`.
fn split_sentences(w: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut prev: Option<char> = None;
    let mut iter = w.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        if c.is_whitespace() && matches!(prev, Some('.' | '!' | '?')) {
            let piece = &w[start..i];
            if !piece.trim().is_empty() {
                out.push(piece);
            }
            let mut end = i + c.len_utf8();
            while let Some(&(j, d)) = iter.peek() {
                if !d.is_whitespace() {
                    break;
                }
                end = j + d.len_utf8();
                iter.next();
            }
            start = end;
            prev = None;
            continue;
        }
        prev = Some(c);
    }
    if !w[start..].trim().is_empty() {
        out.push(&w[start..]);
    }
    out
}

/// A standing rule the human lays down for the work from here on: "from now
/// on…", "never use X", "always run the tests first". Narrow on purpose: a
/// description ("it never worked") is not a rule. The kind only labels the
/// record; it decides nothing.
fn is_rule(w: &str) -> bool {
    !w.is_empty() && (RULE.get().is_match(w) || crate::polarity::analyze_polarity(w).is_ban)
}

/// A reply that opens by accepting the proposal, even when it then holds it
/// back: "yes", "good, do it", "looks good, but not yet".
fn opens_with_assent(w: &str) -> bool {
    APPROVE_WORD.get().is_match(w)
        || ASSENT.get().is_match(w)
        || (w.chars().count() <= 240 && (APPROVE.get().is_match(w) || ASSENT_GO.get().is_match(w)))
}

/// A go-ahead: "yes", "ok go ahead", "approved", "yes, but don't push".
fn is_approval(w: &str) -> bool {
    opens_with_assent(w) && !w.ends_with('?') && !HOLD.get().is_match(w)
}

/// Whether the reply rules out the one step the agent asked for: "Shall I push
/// it?" answered "looks good, but don't push". That limit leaves nothing
/// approved.
fn refuses_the_step_asked(w: &str, last_agent: Option<&str>) -> bool {
    let Some(limit) = LIMIT.get().captures(w) else {
        return false;
    };
    let asked = normalize_ws(tail_chars(
        last_agent.unwrap_or_default(),
        APPROVAL_PROPOSAL_CHARS,
    ));
    let mut questions = split_sentences(&asked)
        .into_iter()
        .filter(|q| q.trim_end().ends_with('?'));
    match (questions.next(), questions.next()) {
        (Some(only), None) => ASKS_STEP
            .get()
            .captures(only)
            .is_some_and(|step| step[1].eq_ignore_ascii_case(&limit[1])),
        _ => false,
    }
}

/// The human's words in a typed turn the way the research rule read them:
/// harness blocks removed ([`crate::prose::strip_injected_blocks`]), HTML
/// entities decoded, a Codex `## My request:` taken from after the header,
/// `<image …>…</image>` and other paired tags removed, a queued-message
/// prefix dropped. No line filter.
fn link_words(raw: &str) -> String {
    let t = crate::prose::strip_injected_blocks(raw);
    let t = t
        .replace("<pasted_content>", "")
        .replace("</pasted_content>", "");
    let mut t = html_unescape(&t);
    if let Some(i) = t.find("## My request") {
        let rest = &t[i + "## My request".len()..];
        let rest = rest.strip_prefix(" for Codex").unwrap_or(rest);
        if let Some(r) = rest.strip_prefix(':') {
            t = r.to_string();
        }
    }
    let t = strip_paired_tags(&t);
    strip_queued(t.trim()).trim().to_string()
}

/// Decode the HTML entities transcripts carry (`&#x20;`, `&amp;`, …).
fn html_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let end = after.find(';').filter(|&e| e > 0 && e <= 10);
        let decoded = end.and_then(|e| {
            let name = &after[..e];
            let ch = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = name.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                match name {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some('\u{a0}'),
                    _ => None,
                }
            };
            ch.map(|c| (c, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &after[e + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn strip_queued(w: &str) -> String {
    let t = w.trim_start();
    match t.strip_prefix(QUEUED_PREFIX) {
        Some(rest) => rest
            .split("This is how Claude Code surfaces")
            .next()
            .unwrap_or("")
            .trim()
            .to_string(),
        None => w.to_string(),
    }
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn head_chars(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// `s` cut to its first `n` characters, with an ellipsis when cut.
#[must_use]
pub fn capped(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out = head_chars(s, n).trim_end().to_string();
    out.push('…');
    out
}

fn tail_chars(s: &str, n: usize) -> &str {
    let count = s.chars().count();
    if count <= n {
        return s;
    }
    let (i, _) = s
        .char_indices()
        .nth(count - n)
        .expect("index within the string");
    &s[i..]
}

fn sorted(set: BTreeSet<String>) -> Vec<String> {
    set.into_iter().collect()
}

// ---------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------

static TOKEN: Rx =
    Rx::new(r"[A-Za-z\u{C0}-\u{FF}_][A-Za-z\u{C0}-\u{FF}0-9_]*|\d+(?:[.,]\d+)*[A-Za-z]{0,3}");

const STOP: &[&str] = &[
    "a", "about", "above", "after", "again", "against", "all", "also", "am", "an", "and", "any",
    "are", "as", "at", "be", "because", "been", "before", "being", "below", "between", "both",
    "but", "by", "can", "could", "did", "do", "does", "doing", "done", "down", "during", "each",
    "few", "for", "from", "further", "had", "has", "have", "having", "he", "her", "here", "hers",
    "him", "his", "how", "i", "if", "in", "into", "is", "it", "its", "itself", "just", "let", "me",
    "more", "most", "my", "no", "nor", "not", "now", "of", "off", "on", "once", "only", "or",
    "other", "our", "out", "over", "own", "same", "she", "should", "so", "some", "such", "than",
    "that", "the", "their", "them", "then", "there", "these", "they", "this", "those", "through",
    "to", "too", "under", "until", "up", "very", "was", "we", "were", "what", "when", "where",
    "which", "while", "who", "whom", "why", "will", "with", "would", "you", "your", "yours", "yes",
    "ok", "okay", "sure", "please", "thanks", "still", "yet", "one", "two", "get", "got", "make",
    "made", "use", "used", "using", "want", "need", "like", "well", "really", "going", "go", "see",
    "look", "think", "know", "right", "lets", "let's", "i'm", "it's", "that's", "don't", "can't",
    "i'll", "we'll", "you're", "we're", "isn't", "doesn't", "didn't", "wasn't", "og", "at", "det",
    "en", "den", "til", "er", "som", "på", "de", "med", "han", "af", "ikke", "der", "var", "mig",
    "sig", "men", "et", "har", "om", "vi", "min", "havde", "ham", "hun", "nu", "da", "fra", "du",
    "ud", "sin", "dem", "os", "op", "man", "hans", "hvor", "eller", "hvad", "skal", "selv", "her",
    "alle", "vil", "blev", "kunne", "ind", "når", "være", "dog", "noget", "ville", "jo", "deres",
    "efter", "ned", "skulle", "denne", "end", "dette", "mit", "også", "dig", "anden", "hende",
    "mine", "alt", "meget", "sit", "sine", "vor", "mod", "disse", "hvis", "din", "nogle", "hos",
    "blive", "mange", "ad", "bliver", "hendes", "været", "thi", "jer", "sådan", "så", "bare",
    "lige", "godt", "ja", "nej", "kan",
];

fn is_stop(w: &str) -> bool {
    static SET: OnceLock<std::collections::HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| STOP.iter().copied().collect())
        .contains(w)
}

/// The comparable words of a text: lower-cased words of three or more letters
/// that are not stop words, plus the parts of `snake_case` and `camelCase`
/// identifiers, plus numbers of two or more characters.
#[must_use]
pub fn tokens(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for m in TOKEN.get().find_iter(text) {
        let t = m.as_str();
        let first = t.chars().next().expect("a match is never empty");
        if first.is_numeric() {
            let t2 = t.trim_end_matches(['.', ',']).to_lowercase();
            if t2.chars().count() >= 2 && !matches!(t2.as_str(), "00" | "10" | "20") {
                out.insert(t2);
            }
            continue;
        }
        let low = t.to_lowercase();
        if low.chars().count() >= 3 && !is_stop(&low) {
            out.insert(low);
        }
        if t.contains('_') || t.chars().skip(1).any(char::is_uppercase) {
            for p in camel_parts(&t.replace('_', " ")) {
                let p = p.to_lowercase();
                if p.chars().count() >= 3 && !is_stop(&p) {
                    out.insert(p);
                }
            }
        }
    }
    out
}

/// `[A-Z]?[a-z]+ | [A-Z]+(?![a-z]) | \d+` over ASCII, without look-ahead.
fn camel_parts(s: &str) -> Vec<&str> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_uppercase() && i + 1 < b.len() && b[i + 1].is_ascii_lowercase() {
            let mut j = i + 1;
            while j < b.len() && b[j].is_ascii_lowercase() {
                j += 1;
            }
            out.push(&s[i..j]);
            i = j;
        } else if c.is_ascii_lowercase() {
            let mut j = i;
            while j < b.len() && b[j].is_ascii_lowercase() {
                j += 1;
            }
            out.push(&s[i..j]);
            i = j;
        } else if c.is_ascii_uppercase() {
            let mut j = i;
            while j < b.len() && b[j].is_ascii_uppercase() {
                j += 1;
            }
            // A run followed by a lower-case letter gives its last capital to
            // the next word ("HTTPServer" → "HTTP", "Server").
            if j < b.len() && b[j].is_ascii_lowercase() {
                j -= 1;
            }
            out.push(&s[i..j]);
            i = j;
        } else if c.is_ascii_digit() {
            let mut j = i;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            out.push(&s[i..j]);
            i = j;
        } else {
            // Skip one whole character (it may be multi-byte).
            i += s[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn ts(secs: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_700_000_000 + secs).unwrap()
    }

    fn human(seq: u64, text: &str) -> LinkTurn {
        human_turn(
            "s",
            seq,
            ts(seq as i64),
            text,
            Some(text.to_string()),
            &[],
            None,
        )
        .unwrap()
    }

    fn agent(seq: u64, text: &str) -> LinkTurn {
        agent_turn("s", seq, ts(seq as i64), text).unwrap()
    }

    fn diff(path: &str, plus: &str) -> Diff {
        Diff {
            path: PathBuf::from(path),
            old: None,
            new: Some(plus.to_string()),
            unified: None,
            added_lines: 1,
            removed_lines: 0,
        }
    }

    fn run(turns: &[LinkTurn], edits: &[(u64, &Diff)]) -> Vec<EditLink> {
        let e: Vec<LinkEdit<'_>> = edits
            .iter()
            .map(|(seq, d)| LinkEdit {
                session_id: "s",
                seq: *seq,
                diff: d,
            })
            .collect();
        link(turns, &e)
    }

    #[test]
    fn the_request_beats_the_agents_latest_sentence() {
        let d = diff("src/cache.rs", "fn evict() {}");
        let turns = vec![
            human(1, "add an eviction step to the cache"),
            agent(2, "We should use an LRU policy. I will add it now."),
        ];
        let links = run(&turns, &[(3, &d)]);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].governing, 0);
        assert_eq!(links[0].context, vec![0]);
    }

    #[test]
    fn a_status_ping_does_not_govern() {
        let d = diff("src/cache.rs", "fn evict() {}");
        let turns = vec![
            human(1, "add an eviction step to the cache"),
            agent(2, "Working on it."),
            human(3, "status ?"),
            agent(4, "Adding eviction now."),
        ];
        let links = run(&turns, &[(5, &d)]);
        assert_eq!(links[0].governing, 0);
    }

    #[test]
    fn an_information_question_does_not_govern() {
        let d = diff("src/store.rs", "fn shrink() {}");
        let turns = vec![
            human(1, "shrink the store on open"),
            agent(2, "Starting."),
            human(3, "how did we shrink it last time?"),
            agent(4, "With a compaction pass."),
        ];
        let links = run(&turns, &[(5, &d)]);
        assert_eq!(links[0].governing, 0);
    }

    #[test]
    fn a_question_with_an_instruction_still_governs() {
        let d = diff("src/store.rs", "fn shrink() {}");
        let turns = vec![
            human(1, "shrink the store on open"),
            agent(2, "Starting."),
            human(3, "can you also log the size?"),
            agent(4, "Logging it."),
        ];
        let links = run(&turns, &[(5, &d)]);
        assert_eq!(links[0].governing, 2);
        assert_eq!(links[0].context, vec![0, 2]);
    }

    #[test]
    fn an_earlier_epoch_governs_when_the_current_one_has_only_pings() {
        let a = diff("src/a.rs", "fn a() {}");
        let b = diff("src/b.rs", "fn b() {}");
        let turns = vec![
            human(1, "build the importer"),
            agent(2, "Step one."),
            // edit at 3 closes the first epoch
            human(4, "status ?"),
            agent(5, "Step two."),
        ];
        let links = run(&turns, &[(3, &a), (6, &b)]);
        assert_eq!(links.len(), 2);
        assert_eq!(
            links[1].governing, 0,
            "the ping is skipped, epoch one governs"
        );
    }

    #[test]
    fn a_new_request_after_an_edit_opens_a_new_epoch() {
        let a = diff("src/a.rs", "fn a() {}");
        let b = diff("src/b.rs", "fn b() {}");
        let turns = vec![
            human(1, "build the importer"),
            agent(2, "Step one."),
            human(4, "now add the exporter"),
            agent(5, "Adding it."),
        ];
        let links = run(&turns, &[(3, &a), (6, &b)]);
        assert_eq!(links[0].governing, 0);
        assert_eq!(links[1].governing, 2);
        assert_eq!(
            links[1].context,
            vec![2],
            "the earlier epoch is not in the set"
        );
    }

    #[test]
    fn a_clearly_matching_earlier_turn_of_the_epoch_takes_over() {
        let d = diff(
            "src/billing/invoice_pdf.rs",
            "fn render_invoice_pdf_watermark(invoice: &Invoice) -> Watermark { watermark_overlay(invoice) }",
        );
        // Earlier talk makes the session's vocabulary large enough for the
        // diff's words to count as rare.
        let mut turns: Vec<LinkTurn> = (0..16).map(|i| agent(i, "Noted, moving on.")).collect();
        turns.push(human(
            100,
            "put a watermark overlay on the invoice pdf render",
        ));
        turns.push(human(101, "and keep the tests green while you are at it"));
        turns.push(agent(102, "Rendering the watermark overlay."));
        let links = run(&turns, &[(103, &d)]);
        assert_eq!(links[0].governing, 16);
        assert_eq!(links[0].context, vec![16, 17]);
    }

    #[test]
    fn edits_under_one_message_share_one_link() {
        let a = diff("src/a.rs", "fn a() {}");
        let b = diff("src/b.rs", "fn b() {}");
        let turns = vec![human(1, "rename the helpers"), agent(2, "Renaming.")];
        let links = run(&turns, &[(3, &a), (4, &b)]);
        assert_eq!(links.len(), 2);
        assert!(links.iter().all(|l| l.governing == 0));
    }

    #[test]
    fn no_human_turn_no_link() {
        let d = diff("src/a.rs", "fn a() {}");
        let turns = vec![agent(1, "Setting up.")];
        assert!(run(&turns, &[(2, &d)]).is_empty());
    }

    #[test]
    fn a_dialog_answer_governs_and_a_push_dialog_does_not() {
        let d = diff("src/inbox.rs", "fn channel_members() {}");
        let answer = human_turn(
            "s",
            2,
            ts(2),
            "",
            None,
            &[(
                "Who may report?".to_string(),
                vec!["Anyone in the channel".to_string(), "Admins".to_string()],
                vec!["Anyone in the channel".to_string()],
            )],
            None,
        )
        .unwrap();
        let push = human_turn(
            "s",
            4,
            ts(4),
            "",
            None,
            &[(
                "Push the branch now?".to_string(),
                vec!["Yes".to_string(), "No".to_string()],
                vec!["Yes".to_string()],
            )],
            None,
        )
        .unwrap();
        assert!(push.skip.process_dialog);
        let turns = vec![
            human(1, "build the slack inbox"),
            answer,
            agent(3, "Checking channel members."),
            push,
        ];
        let links = run(&turns, &[(5, &d)]);
        assert_eq!(links[0].governing, 1);
    }

    #[test]
    fn approval_depends_on_the_reply_beyond_its_first_word() {
        for words in [
            "Good morning.",
            "Good question. Please wait for review.",
            "Good catch!",
            "Confirm whether the migration has already run.",
            "Confirm the current version.",
            "Approved?",
            "Looks good, but do not implement this yet.",
            "I approve the plan, but don't proceed.",
        ] {
            assert_ne!(
                human(1, words).stand.unwrap().kind,
                StandKind::Approval,
                "{words}"
            );
        }
        for words in [
            "Good!",
            "Good to go.",
            "Good, go ahead.",
            "Confirmed.",
            "I approve using PostgreSQL for this service.",
            "Yes, drop it.",
            "Agreed, do not add Memcached. Wire up Redis.",
            "I approve adding a wait queue.",
            "Yes, use the no-cache option.",
            "ok go",
        ] {
            assert_eq!(
                human(1, words).stand.unwrap().kind,
                StandKind::Approval,
                "{words}"
            );
        }
    }

    #[test]
    fn a_hold_overrides_even_an_explicit_approval_prefix() {
        for prefix in ["OK", "Looks good", "Approved", "I approve"] {
            for join in [", but ", ".  ", " — ", "\n"] {
                for hold in [
                    "do not implement",
                    "DON’T proceed",
                    "please wait",
                    "hold off",
                    "not yet",
                ] {
                    let words = format!("{prefix}{join}{hold}.");
                    let stand = human(1, &words).stand.unwrap();
                    assert_ne!(stand.kind, StandKind::Approval, "{words}");
                    assert_eq!(stand.words, words);
                }
            }
        }
    }

    /// A typed reply to the agent's `proposal`.
    fn reply(words: &str, proposal: &str) -> LinkTurn {
        let words_of = Some(words.to_string());
        human_turn("s", 2, ts(2), words, words_of, &[], Some(proposal)).unwrap()
    }

    #[test]
    fn a_step_left_out_limits_an_approval_unless_it_was_the_whole_question() {
        let plan = "Batch the importer. Shall I implement it and open a pull request?";
        for (words, proposal, approved) in [
            ("yes, but don't push", plan, true),
            ("Go ahead but do not commit.", plan, true),
            ("Approved, don’t merge yet.", plan, true),
            ("ok, do not deploy", plan, true),
            ("yes, but don't push", "Shall I push the branch?", false),
            (
                "Looks good, but do not merge.",
                "Tests pass. OK to merge?",
                false,
            ),
            // Another question was open, or another step was asked for.
            ("yes, but don't push", "Fix it? Should I push it too?", true),
            ("yes, but don't push", "Shall I commit it?", true),
        ] {
            let kind = reply(words, proposal).stand.unwrap().kind;
            assert_eq!(
                kind == StandKind::Approval,
                approved,
                "{words} <- {proposal}"
            );
        }
    }

    #[test]
    fn a_reply_to_the_proposal_carries_it_whatever_its_label() {
        let proposal = "Shall I drop the legacy importer?";
        for (words, carries) in [
            ("good, do it", true),
            ("Looks good, but do not implement this yet.", true),
            ("ok, please wait", true),
            ("Good morning.", false),
            ("Confirm whether the migration has already run.", false),
        ] {
            let carried = reply(words, proposal)
                .link_tokens
                .contains(&"importer".to_string());
            assert_eq!(carried, carries, "{words}");
        }
    }

    #[test]
    fn a_short_approval_carries_the_proposal() {
        let t = human_turn(
            "s",
            2,
            ts(2),
            "yes do that",
            Some("yes do that".to_string()),
            &[],
            Some("Shall I drop the legacy importer?"),
        )
        .unwrap();
        assert!(t.link_tokens.contains(&"importer".to_string()));
        assert!(t.link_tokens.contains(&"legacy".to_string()));
    }

    #[test]
    fn features_match_the_research_rule() {
        assert!(is_status("status ?"));
        assert!(is_status("any update"));
        assert!(is_status("continue"));
        assert!(!is_status("update the readme"));
        assert!(is_side_question("how did we shrink the store?"));
        assert!(is_side_question("wait, what does this flag do?"));
        assert!(!is_side_question("why is this slow? fix it"));
        assert!(!is_side_question("this looks ugly. why is it blue?"));
        assert!(is_approval("yes, drop it"));
        assert!(is_approval("ok go ahead"));
        assert!(!is_approval("no, keep it"));
        assert!(is_machine(
            "session_id: 0123456789abcdef",
            "session_id: 0123456789abcdef"
        ));
        assert!(!is_machine("fix the login page", "fix the login page"));
    }

    #[test]
    fn skips_read_the_raw_turn_not_the_gate_projection() {
        // The gate's projection may drop the statement line; the turn is still
        // more than a question (Codex turns carry `&#x20;` entities).
        let raw = "Hvad mangler du ? de 4 måltider personale / rejseudgift videre.&#x20;\n";
        let t = human_turn(
            "s",
            1,
            ts(1),
            raw,
            Some("Hvad mangler du ?".to_string()),
            &[],
            None,
        )
        .unwrap();
        assert!(!t.skip.side_question);
        assert_eq!(
            t.text, "Hvad mangler du ?",
            "the stored text stays the gate's"
        );
        // An attached image's file name holds an id; the request after
        // `## My request:` is what is judged.
        let files = "\n# Files mentioned by the user:\n\n## codex-clipboard-dbbaf983-e9d0-49f3-8605-b8c897698ce9.png: C:/t/codex-clipboard-dbbaf983-e9d0-49f3-8605-b8c897698ce9.png\n\n## My request:\nbook the laptop at 22.500 kr";
        let t = human_turn(
            "s",
            2,
            ts(2),
            files,
            Some("book the laptop at 22.500 kr".to_string()),
            &[],
            None,
        )
        .unwrap();
        assert!(!t.skip.machine);
    }

    #[test]
    fn a_vented_instruction_is_still_the_humans_turn() {
        // The gate drops a line with "????" as venting (never a decision), so
        // its projection is empty; the link still counts the turn.
        let raw = "I don't see the tab code-review ???? it should only start the review manually";
        let t = human_turn("s", 1, ts(1), raw, None, &[], None).expect("a human turn");
        assert!(t.text.contains("start the review manually"));
        assert!(!t.skip.side_question && !t.skip.status);
        // A harness block with nothing typed around it is not.
        let notice = "<task-notification>\n<task-id>b1</task-id>\n<status>completed</status>\n</task-notification>";
        assert!(human_turn("s", 2, ts(2), notice, None, &[], None).is_none());
    }

    #[test]
    fn entities_decode() {
        assert_eq!(
            html_unescape("a&#x20;b &amp; c &#39;d&#39; &bogus; &"),
            "a b & c 'd' &bogus; &"
        );
    }

    #[test]
    fn tokens_split_identifiers_and_drop_stop_words() {
        let t = tokens("the HTTPServer parse_config fooBar 3.14 10 and use");
        let want = [
            "httpserver",
            "http",
            "server",
            "parse_config",
            "parse",
            "config",
            "foobar",
            "foo",
            "bar",
            "3.14",
        ];
        for w in want {
            assert!(t.contains(w), "missing {w}: {t:?}");
        }
        assert!(!t.contains("the") && !t.contains("use") && !t.contains("10"));
    }

    #[test]
    fn sentences_split_after_terminal_punctuation() {
        assert_eq!(
            split_sentences("why?  it is blue. ok"),
            vec!["why?", "it is blue.", "ok"]
        );
    }

    #[test]
    fn deterministic() {
        let d = diff("src/a.rs", "fn a() {}");
        let turns = vec![human(1, "do a"), human(2, "and b"), agent(3, "Doing.")];
        assert_eq!(run(&turns, &[(4, &d)]), run(&turns, &[(4, &d)]));
    }
}
