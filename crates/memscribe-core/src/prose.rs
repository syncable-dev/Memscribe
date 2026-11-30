//! Turn-source hygiene: project a user turn down to genuine human prose.
//!
//! The commitment gate is a lexical matcher over user turns. But on real
//! transcripts a "user turn" is frequently *not* human prose: people paste prior
//! agent transcripts (tool-call plumbing, `<tool-use-id>` tokens), tools and
//! skills inject system text into the conversation (`USE MEMTRACE TOOLS FIRST`,
//! gate banners, `<system-reminder>`), and code/log output gets quoted inline.
//! When that content is gated as if it were a human decision, the resulting
//! Decision nodes are junk — the dominant precision failure the real-data audit
//! found (turn-source hygiene, *not* gate vocabulary).
//!
//! [`ProseFilter`] is a **pure, deterministic** projection: given a raw turn it
//! returns the subset of lines that are plausibly human-authored prose, dropping
//! injected / tool / log / code lines, bare id/url/path tokens, and turns with
//! too little substance. The gate then runs over the projection, so neither the
//! Conversation it elevates nor the Decision it seeds is contaminated by
//! plumbing. The verbatim turn is untouched at the event layer — only what gets
//! *elevated to a node* is cleaned, so the lossless contract is preserved.

use regex::Regex;

/// A deterministic human-prose projector for user turns.
#[derive(Debug)]
pub struct ProseFilter {
    /// Line-level reject patterns (injected/tool/system/log/code signatures),
    /// compiled case-insensitively.
    line_reject: Vec<Regex>,
    /// Minimum count of alphabetic word tokens for the projection to count as
    /// substantive prose worth gating.
    min_alpha_words: usize,
}

impl Default for ProseFilter {
    fn default() -> Self {
        Self::default_filter()
    }
}

/// The default line-reject patterns: verbatim signatures of content that is not
/// human prose. Kept inspectable and unit-tested, like the gate's rule table.
#[must_use]
pub fn default_line_rejects() -> Vec<&'static str> {
    vec![
        // ---- tool / harness plumbing (pasted transcript renderings) ----
        r"<tool-use-id>",
        r"</tool-use-id>",
        r"\[Request interrupted",
        r"tool_use_id",
        r"^\s*\*\*Tool Call",
        r"^\s*Status:\s*(?:Completed|Failed|Running)\b",
        r"</?summary>",
        r"</?task-notification>",
        r"</?system-notification>",
        r"\[SYSTEM NOTIFICATION",
        r"automated background-task event",
        r"Dynamic workflow .* completed",
        // ---- injected system / skill / command blocks ----
        r"<system-reminder",
        r"</system-reminder>",
        r"<skill_content",
        r"</skill_content>",
        r"<source>\s*global\s*</source>",
        r"^\s*<directory>",
        r"</?command-[a-z-]+>",
        r"<local-command-stdout>",
        r"session-scoped Stop hook",
        r"Stop hook is now active",
        r"Relative paths in this skill resolve",
        // ---- self-ingestion deny-list (verbatim agent/skill boilerplate) ----
        r"USE MEMTRACE TOOLS FIRST",
        r"IF THE REPO IS INDEXED IN MEMTRACE",
        r"MEMSCRIBE GATE\s*[—-]\s*GROUNDING",
        r"^#+\s*Memtrace First\b",
        r"\bThe Iron Law\b",
        r"Always use first for indexed source-code repos",
        // ---- logs / console output ----
        r"\[(?:info|warn|warning|error|debug|trace)\]",
        r"\blevel=(?:info|warn|warning|error|debug|trace)\b",
        r"^\s*\d+Z\s",                         // "676Z [memtrace] ..."
        r"\b\d{1,2}:\d{2}:\d{2}\b.*\[",        // timestamped bracketed log line
        r"^\s*(?:warning|error|note|help):\s", // compiler/diagnostic line
        r"error\[E\d+\]",                      // rustc diagnostic code
        // ---- code / diff payloads ----
        r"^\s*\d+\s*\|",         // line-number / diff gutter "74 | ..."
        r"^\s*[+\-]\s*\d+\s*\|", // diff hunk with gutter
        r"^\s*(?:use|import|from|pub|fn|impl|struct|enum|const|let|class|def|public|private|export|function|return|package|namespace)\b.*(?:;|\{|::|=>)",
        r"^\s*(?://|/\*|\*\s|#include|<\?|```)",
        r"^\s*\|",        // diagnostic/table gutter or a markdown/rustc table row
        r"\|\s+\^",       // rustc underline "  |    ^^^ this value ..."
        r"^\s*\[\s*\x22", // a JSON string-array open: ["...
        r"\w+\|\w+\|\w+", // pipe-delimited token table / regex alternation dump
        // ---- pasted agent-analysis prose describing code ----
        r"^\s*[a-z]{1,6}:\d", // a file-extension:line ref lead ("rs:1342", "ts:52", "yml:181")
        r"\b\w+\.(?:rs|ts|tsx|js|jsx|py|go|rb|kt|swift|toml|yml|yaml):\d", // path.ext:line
        r"^\s*#{1,6}\s+.*#\d{2,}", // a markdown header naming an issue ("### #483 — …")
        r"^\s*-?\s*###?\s+#\d", // an issue-ref heading line
        // ---- pasted agent-output markdown / doc-snippet leftovers ----
        r"^\s*#{2,6}\s", // a markdown section header ("## Summary of fixes")
        r"^\s*\*\*[^*]{1,48}:\*\*", // a bold label header ("**Flag an existing user:**")
        r"^\s*title:\s", // frontmatter / commit-title leftover ("title: Quick rebuild")
        r"^\s*\(use\b",  // a parenthetical hint ("(use \"git add <file>\" …)")
        r"[?!]{4,}",     // punctuation venting ("…FAILING ?????!!!!!!")
        r"\b(?:SET|WHERE)\s+[\w.]+\s*=", // a SQL fragment ("… SET unlimited_queries = true …")
        r"\bINSERT\s+INTO\b", // a SQL fragment
        // ---- /goal-skill condition restatements (recall-biased false "decisions") ----
        // e.g. "[go and implement all of this…]: The condition … is NOT satisfied."
        // The "[…]: The condition/requirement/goal" template is distinctive of the
        // goal tracker; reject it here so it never elevates to a Decision.
        r"\[[^\]]{1,200}\]:\s*(?:[Tt]he )?(?:[Cc]ondition|[Rr]equirement|[Gg]oal)\b",
        // The bare bracketed goal restatement WITHOUT the condition suffix — the
        // goal tracker echoes "[<the whole goal sentence>]" each turn. A line that
        // starts with a long (25+ char) bracketed clause is that artifact, never a
        // real decision; short tags like "[urgent]"/"[WIP]"/"[Image #70]" are kept.
        r"^\s*\[[^\]]{25,400}\]",
        r"^\s*\x22,", // a JSON string-array leftover (`","essentially …`)
    ]
}

/// What to do with a complete `<name …>…</name>` block found in a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockRule {
    /// The harness wrote the whole block: drop it, tags and body.
    Reject,
    /// The harness wrote only the tags around words the human typed: keep the
    /// body, drop the tags.
    Unwrap,
}

/// Block tags whose whole body is harness text, never the human's words. The
/// line patterns above can only drop the lines that *carry* a tag; the body
/// lines between an opening and a closing tag used to pass as human prose
/// (a `<system-reminder>` full of "must" / "never", a `<heartbeat>` with an
/// automation's instructions), and seeded decisions attributed to the human.
/// Kept as an inspectable table, like the line rejects.
#[must_use]
pub fn default_block_rejects() -> Vec<&'static str> {
    BLOCK_REJECTS.to_vec()
}

/// The table behind [`default_block_rejects`].
const BLOCK_REJECTS: &[&str] = &[
    // ---- Claude Code ----
    "system-reminder",
    "task-notification",
    "system-notification",
    "local-command-stdout",
    "local-command-stderr",
    "local-command-caveat",
    "command-name",
    "command-message",
    "skill_content",
    "artifact-view-context",
    "artifact-content-authored-by-others",
    "launch-selected-element",
    // ---- Codex ----
    "environment_context",
    "user_instructions",
    "codex_internal_context",
    "heartbeat",
    "recommended_plugins",
    "in-app-browser-context",
    "external_browser_tabs",
    "realtime_delegation",
    "skill",
    // The wrapped reply to an agent question. The answer inside is the
    // human's, but it is structured data: the adapter lifts it out as a
    // `Part::Answer`, and the raw JSON must not be gated as prose.
    "send_user_message_question_reply",
];

/// Block-tag *prefixes* with the same meaning as [`default_block_rejects`]: a
/// family of harness tags that differ only in a suffix
/// (`external_codex_apps_open_page`, `…_selected_page_part_1_of_1`, …).
#[must_use]
pub fn default_block_reject_prefixes() -> Vec<&'static str> {
    BLOCK_REJECT_PREFIXES.to_vec()
}

/// The table behind [`default_block_reject_prefixes`].
const BLOCK_REJECT_PREFIXES: &[&str] = &["external_codex_apps_"];

/// Block tags that wrap words the human typed: the arguments of a slash
/// command (`/goal <text>`). The tags go, the body stays.
#[must_use]
pub fn default_block_unwraps() -> Vec<&'static str> {
    BLOCK_UNWRAPS.to_vec()
}

/// The table behind [`default_block_unwraps`].
const BLOCK_UNWRAPS: &[&str] = &["command-args"];

/// Longest opening tag (name plus attributes) this module will look at. A `<`
/// with no `>` this close is prose or code, not a harness tag.
const MAX_OPEN_TAG_BYTES: usize = 512;

/// The rule for a block tag name, if it is a known harness tag.
fn block_rule(name: &str) -> Option<BlockRule> {
    if BLOCK_UNWRAPS.contains(&name) {
        return Some(BlockRule::Unwrap);
    }
    if BLOCK_REJECTS.contains(&name) || BLOCK_REJECT_PREFIXES.iter().any(|p| name.starts_with(p)) {
        return Some(BlockRule::Reject);
    }
    None
}

/// Remove complete harness blocks from a turn, before the line filter runs.
///
/// A block is an opening tag `<name …>` from the tables above, everything up to
/// the first matching `</name …>`, and that closing tag. Rejected blocks vanish
/// whole; unwrapped blocks keep their body. A tag that is never closed is left
/// exactly as it is (the line filter still sees it), and any other `<…>` —
/// HTML, generics, a quoted tag name — is untouched. **Pure**: depends only on
/// `text`, and never panics (all cuts are at ASCII bytes found by search).
#[must_use]
pub fn strip_injected_blocks(text: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    if !text.contains('<') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut changed = false;
    // Tag names with no closing tag in what is left: once a search fails it
    // fails for every later opening of the same name, so each name is searched
    // for at most once past its last closing tag (keeps the scan linear).
    let mut unclosed: Vec<&str> = Vec::new();
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let at = &rest[lt..];
        match find_block(at, &mut unclosed) {
            Some((rule, body, end)) => {
                changed = true;
                // A block is its own unit: never let its removal glue the text
                // before it to the text after it on one line.
                out.push('\n');
                if rule == BlockRule::Unwrap {
                    out.push_str(body);
                    out.push('\n');
                }
                rest = &at[end..];
            }
            None => {
                out.push('<');
                rest = &at[1..];
            }
        }
    }
    if !changed {
        return Cow::Borrowed(text);
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// If `at` (which starts with `<`) opens a known, properly closed harness
/// block, return its rule, its body and the byte length of the whole block.
fn find_block<'a>(at: &'a str, unclosed: &mut Vec<&'a str>) -> Option<(BlockRule, &'a str, usize)> {
    let after_lt = &at[1..];
    let name_len = after_lt
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
        .count();
    if name_len == 0 {
        return None;
    }
    let name = &after_lt[..name_len];
    let rule = block_rule(name)?;
    // The opening tag ends at the first `>`; the name must end the tag or be
    // followed by whitespace (attributes), so `<skills>` is not `<skill>`.
    let after_name = &after_lt[name_len..];
    let next = after_name.bytes().next()?;
    if next != b'>' && !next.is_ascii_whitespace() {
        return None;
    }
    let open_end_rel = first_gt(after_name)?;
    let body_start = 1 + name_len + open_end_rel + 1;
    if unclosed.contains(&name) {
        return None;
    }
    let body_and_rest = &at[body_start..];
    let closing = format!("</{name}");
    let mut search_from = 0usize;
    loop {
        let Some(found) = body_and_rest[search_from..].find(&closing) else {
            unclosed.push(name);
            return None;
        };
        let close_at = search_from + found;
        let after_close = &body_and_rest[close_at + closing.len()..];
        // `</skill` must not match `</skill_content>`: the closing name ends at
        // `>` or at whitespace (some tools repeat attributes on the close).
        match after_close.bytes().next() {
            Some(b'>') => {
                let end = body_start + close_at + closing.len() + 1;
                return Some((rule, &body_and_rest[..close_at], end));
            }
            Some(b) if b.is_ascii_whitespace() => {
                if let Some(gt) = first_gt(after_close) {
                    let end = body_start + close_at + closing.len() + gt + 1;
                    return Some((rule, &body_and_rest[..close_at], end));
                }
                search_from = close_at + closing.len();
            }
            _ => search_from = close_at + closing.len(),
        }
    }
}

/// Byte offset of the first `>` within the first [`MAX_OPEN_TAG_BYTES`] bytes of
/// `s`. Works on bytes, so the fixed window can never split a character.
fn first_gt(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    bytes[..bytes.len().min(MAX_OPEN_TAG_BYTES)]
        .iter()
        .position(|b| *b == b'>')
}

impl ProseFilter {
    /// Build the default filter.
    ///
    /// # Panics
    /// Never in practice — the default patterns are compile-time constants and
    /// are exercised by tests; a malformed default is a build-breaking bug.
    #[must_use]
    pub fn default_filter() -> Self {
        Self::from_line_patterns(default_line_rejects(), 3)
            .expect("default prose-filter patterns must compile")
    }

    /// Build a filter from line-reject patterns and a minimum substance bar.
    ///
    /// # Errors
    /// Returns the underlying regex error if any pattern fails to compile.
    pub fn from_line_patterns<S: AsRef<str>>(
        patterns: impl IntoIterator<Item = S>,
        min_alpha_words: usize,
    ) -> Result<Self, regex::Error> {
        let mut line_reject = Vec::new();
        for p in patterns {
            line_reject.push(Regex::new(&format!("(?i){}", p.as_ref()))?);
        }
        Ok(ProseFilter {
            line_reject,
            min_alpha_words,
        })
    }

    /// The human-prose projection of `text`: junk lines removed, in order.
    /// Returns `None` when nothing substantive remains — the turn should not be
    /// gated at all. **Pure**: depends only on `text`.
    #[must_use]
    pub fn clean(&self, text: &str) -> Option<String> {
        self.clean_with_min(text, self.min_alpha_words)
    }

    /// The same projection as [`Self::clean`] with no substance bar beyond one
    /// alphabetic word, so a short human reply ("ok go", "yes") survives. This is
    /// what the human-turn link reads: a two-word go-ahead is not worth gating
    /// as a decision, but it is still the human speaking. **Pure**.
    #[must_use]
    pub fn clean_words(&self, text: &str) -> Option<String> {
        self.clean_with_min(text, 1)
    }

    fn clean_with_min(&self, text: &str, min_alpha_words: usize) -> Option<String> {
        // Whole harness blocks go first: a line filter cannot see that the lines
        // between `<system-reminder>` and `</system-reminder>` belong to it.
        let text = strip_injected_blocks(text);
        let mut kept: Vec<&str> = Vec::new();
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if self.is_junk_line(line) {
                continue;
            }
            kept.push(line);
        }
        if kept.is_empty() {
            return None;
        }
        let joined = kept.join("\n");
        if alpha_word_count(&joined) < min_alpha_words {
            return None;
        }
        Some(joined)
    }

    /// Whether `text` contains any gateable human prose at all.
    #[must_use]
    pub fn is_human_prose(&self, text: &str) -> bool {
        self.clean(text).is_some()
    }

    /// The number of compiled reject patterns (inspectable, for tests).
    #[must_use]
    pub fn pattern_count(&self) -> usize {
        self.line_reject.len()
    }

    /// Whether a single (untrimmed) line is junk: a reject-pattern hit, a bare
    /// id/url/path token, or punctuation-dominated (a code/JSON dump).
    fn is_junk_line(&self, line: &str) -> bool {
        let l = line.trim();
        if self.line_reject.iter().any(|r| r.is_match(l)) {
            return true;
        }
        if is_bare_token(l) {
            return true;
        }
        if is_punctuation_dominated(l) {
            return true;
        }
        false
    }
}

/// Count whitespace tokens that carry at least two ASCII-alphabetic characters —
/// a cheap, deterministic proxy for "words a human wrote".
fn alpha_word_count(s: &str) -> usize {
    s.split_whitespace()
        .filter(|w| w.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2)
        .count()
}

/// A line that is a single id/url/path/markup token carries no prose.
fn is_bare_token(line: &str) -> bool {
    let mut toks = line.split_whitespace();
    let (Some(t), None) = (toks.next(), toks.next()) else {
        return false; // not exactly one token
    };
    if t.starts_with('<')
        || t.starts_with('[')
        || t.starts_with("http://")
        || t.starts_with("https://")
    {
        return true;
    }
    if t.contains('/') || t.contains("::") {
        return true; // a path or a code path
    }
    // An opaque id like `toolu_01Qs…` / `call_abc123`: long, has a digit and a
    // separator, no sentence punctuation.
    let has_digit = t.chars().any(|c| c.is_ascii_digit());
    let has_sep = t.contains('_') || t.contains('-');
    t.len() >= 12 && has_digit && has_sep
}

/// A line dominated by structural punctuation (a JSON/struct/code dump) rather
/// than prose. Conservative: only fires on longer lines with a high ratio.
fn is_punctuation_dominated(line: &str) -> bool {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() < 24 {
        return false;
    }
    let structural = chars
        .iter()
        .filter(|c| {
            matches!(
                c,
                '{' | '}'
                    | '['
                    | ']'
                    | '('
                    | ')'
                    | '<'
                    | '>'
                    | '|'
                    | ';'
                    | '='
                    | ':'
                    | '"'
                    | '*'
                    | '^'
                    | '/'
                    | '\\'
            )
        })
        .count();
    (structural as f64) / (chars.len() as f64) > 0.18
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f() -> ProseFilter {
        ProseFilter::default_filter()
    }

    #[test]
    fn default_filter_compiles_with_rules() {
        assert!(f().pattern_count() >= 20);
    }

    #[test]
    fn keeps_genuine_human_requests() {
        let g = f();
        for t in [
            "can you fix that or add 2 new test cases, I want to test something",
            "Let's use Postgres instead of MySQL for the orders service.",
            "We would like to refactor swift AST parsing, can you investigate?",
            "Use memtrace service uninstall to remove autostart.",
            "remember that the deploy creds live in 1password",
        ] {
            assert!(g.is_human_prose(t), "should keep human prose: {t:?}");
            // A clean turn is returned essentially verbatim.
            assert_eq!(g.clean(t).as_deref(), Some(t));
        }
    }

    #[test]
    fn rejects_goal_skill_condition_restatements() {
        let g = f();
        // The /goal tracker emits "[<goal>]: The condition … is NOT satisfied."
        // lines that trip the commitment gate as false "decisions".
        for t in [
            "[go and implement all of this and then test it in every possible way, ensuring no regression and prepare for ship]: The condition 'implement all of this' is NOT satisfied.",
            "[Continue until done]: the requirement is not yet met.",
            "[ship it]: Condition requires all workstreams complete.",
            "[finish the work]: Condition not satisfied.",
            // The bare bracketed goal restatement (no condition suffix) — the form
            // that slipped through the suffix-only pattern in the first pass.
            "[go and implement all of this and then test it in every possible way, ensuring no regression and prepare for ship]",
            "[now test all the features we have been working on to make sure no regression has happened]",
        ] {
            assert!(
                !g.is_human_prose(t),
                "should reject goal-tracking restatement: {t:?}"
            );
        }
        // Genuine short-tag bracketed prose must still be kept (tag < 25 chars).
        for keep in [
            "[urgent] can we switch the orders service to Postgres?",
            "[WIP] refactor the parser",
            "[Backend] use Postgres instead of MySQL for the orders service",
        ] {
            assert!(
                g.is_human_prose(keep),
                "must not over-reject genuine prose: {keep:?}"
            );
        }
    }

    #[test]
    fn rejects_tool_plumbing_and_ids() {
        let g = f();
        for t in [
            "<tool-use-id>toolu_01QsSgitwhFoXWpWT6ibZhzH</tool-use-id>",
            "[Request interrupted by user for tool use]",
            "toolu_01QsSgitwhFoXWpWT6ibZhzH",
            "676Z [memtrace] [info] Using MCP server command: /opt/homebrew/bin/memtrace",
        ] {
            assert!(!g.is_human_prose(t), "should reject plumbing: {t:?}");
        }
    }

    #[test]
    fn rejects_self_injected_prompt_text() {
        let g = f();
        for t in [
            "MEMSCRIBE GATE \u{2014} GROUNDING (do not restate; use it).",
            "IF THE REPO IS INDEXED IN MEMTRACE \u{2192} USE MEMTRACE TOOLS FIRST.",
            "Always use first for indexed source-code repos before searching files.",
        ] {
            assert!(!g.is_human_prose(t), "should reject injected text: {t:?}");
        }
    }

    #[test]
    fn rejects_code_and_log_lines() {
        let g = f();
        for t in [
            "74 | use redb::{Database, ReadableTable, TableDefinition};",
            "use redb::{Database, ReadableTable, TableDefinition};",
            r#"{"composerId": "x", "conversationMap": {}, "createdAt": 1726}"#,
        ] {
            assert!(!g.is_human_prose(t), "should reject code/dump: {t:?}");
        }
    }

    #[test]
    fn strips_junk_lines_but_keeps_the_real_ask_in_a_mixed_turn() {
        // A mega-paste: prior-transcript plumbing followed by the real request.
        let g = f();
        let turn = "**Tool Call: Read file**\n\
                    <tool-use-id>toolu_01abc</tool-use-id>\n\
                    74 | use redb::{Database};\n\
                    Wasn't there a test case which just failed ? can you fix that or add 2 new test cases";
        let cleaned = g.clean(turn).expect("the real ask survives");
        assert!(cleaned.contains("can you fix that or add 2 new test cases"));
        assert!(!cleaned.contains("tool-use-id"));
        assert!(!cleaned.contains("redb"));
    }

    #[test]
    fn rejects_substanceless_fragments() {
        let g = f();
        // Two-token tooling note → below the substance bar.
        assert!(!g.is_human_prose("Use python3/sqlite3."));
        assert!(g.clean("").is_none());
        assert!(g.clean("   \n  \n").is_none());
    }

    #[test]
    fn rejects_harness_notifications_and_math_dumps() {
        let g = f();
        for t in [
            "<summary>Dynamic workflow \"build adapters\" completed</summary>",
            "[SYSTEM NOTIFICATION - NOT USER INPUT]",
            "Then: support=n11/N; confidence=n11/(n11+n10)=P(P|D); lift=confidence/((n11+n01)/N); chi2=N*phi^2",
            "warning: value assigned to `last_pid` is never read",
            "use   DecisionVerb  use|using|adopt|adopts|go with|switch to|migrate to",
            r#"["Can you use gh / github .","#,
            "|                             ^ this value is reassigned later and never used",
        ] {
            assert!(!g.is_human_prose(t), "should reject harness/math/diag: {t:?}");
        }
    }

    #[test]
    fn rejects_agent_markdown_and_doc_leftovers() {
        let g = f();
        for t in [
            "## Summary of fixes the applier should make",
            "### If you still want a belt-and-suspenders hardening (optional)",
            "**Flag an existing user:** UPDATE app_users SET unlimited_queries = true WHERE email = 'x'",
            "title: Quick rebuild after dedup fix",
            "(use \"git add <file>\" to stage)",
            "THEN WHAT YOU SHOULD DO IS SPIN UP RESEARCH AGENTS ?????!!!!!!",
        ] {
            assert!(!g.is_human_prose(t), "should reject agent-markdown/doc leftover: {t:?}");
        }
        // A genuine emphasized request without a colon-bold header survives.
        assert!(g.is_human_prose("please use Postgres for the orders service"));
    }

    // --- whole harness blocks ------------------------------------------------

    #[test]
    fn body_lines_of_a_harness_block_are_not_human_prose() {
        // The line filter only ever dropped the two tag lines; the reminder's
        // own "must"/"never" sentences passed as the human's.
        let g = f();
        let turn = "<system-reminder>\n\
                    You must always answer in English and never edit CLAUDE.md.\n\
                    These instructions override any default behavior.\n\
                    </system-reminder>\n\
                    please add a healthcheck endpoint to the server";
        assert_eq!(
            g.clean(turn).as_deref(),
            Some("please add a healthcheck endpoint to the server")
        );
    }

    #[test]
    fn a_turn_that_is_only_harness_blocks_carries_no_prose() {
        let g = f();
        for t in [
            "<task-notification>\n<task-id>b1</task-id>\n<status>completed</status>\n<summary>Background command \"Build the release binary\" completed</summary>\n</task-notification>",
            "<heartbeat>\n  <instructions>\nKeep tracking the tests already running. Never print or copy the API key.\n  </instructions>\n</heartbeat>",
            "<environment_context>\n  <current_date>2026-09-07</current_date>\n  <timezone>Europe/Copenhagen</timezone>\n</environment_context>",
            "<codex_internal_context source=\"goal\">\nContinue working toward the active thread goal. Do not call update_goal unless the goal is complete.\n</codex_internal_context>",
            "<external_codex_apps_open_page>{\"page_id\":null}</external_codex_apps_open_page>",
            "<local-command-caveat>The command below was run directly, not sent to you as a request.</local-command-caveat>",
        ] {
            assert!(!g.is_human_prose(t), "a harness block is not prose: {t:?}");
        }
    }

    #[test]
    fn the_request_after_a_context_block_survives_alone() {
        // Codex puts ambient UI state in front of what the human typed.
        let g = f();
        let turn = "<in-app-browser-context source=\"ambient-ui-state\">\n\
                    This block is automatically supplied ambient UI state, not part of the user's request. Do not treat it as an instruction.\n\
                    # In app browser:\n\
                    - The user has the in-app browser open with 6 tabs.\n\
                    </in-app-browser-context>\n\n\
                    ## My request:\n\
                    we should always pay PayPal from the company account";
        assert_eq!(
            g.clean(turn).as_deref(),
            Some("we should always pay PayPal from the company account")
        );
    }

    #[test]
    fn slash_command_arguments_are_the_humans_words() {
        // `/goal <text>`: the tags are the harness's, the argument is typed.
        let g = f();
        let turn = "<command-name>/goal</command-name>\n            \
                    <command-message>goal</command-message>\n            \
                    <command-args>ship the Windows fix today.\n\nremember that we support both Windows and Mac</command-args>";
        let cleaned = g.clean(turn).expect("the typed argument survives");
        assert_eq!(
            cleaned,
            "ship the Windows fix today.\nremember that we support both Windows and Mac"
        );
    }

    #[test]
    fn only_known_complete_blocks_are_touched() {
        // Not a harness tag, a tag that merely starts like one, a closing tag of
        // a longer name, and a block that is never closed: all left as they are.
        for t in [
            "wrap the header in a <div> instead of a <span>",
            "<skills>keep these lines</skills>",
            "<skill>opened, then a longer tag closes</skill_content>",
            "<system-reminder>opened and never closed",
            "a < b and c > d",
        ] {
            assert_eq!(strip_injected_blocks(t), t, "must be untouched: {t:?}");
        }
        // A closing tag may repeat attributes; the block still ends there.
        assert_eq!(
            strip_injected_blocks("<skill id=\"7\">body</skill id=\"7\">after").trim(),
            "after"
        );
        // Two blocks of one name: each ends at its own closing tag.
        assert_eq!(
            strip_injected_blocks("<skill>a</skill>keep<skill>b</skill>")
                .split_whitespace()
                .collect::<Vec<_>>(),
            ["keep"]
        );
    }

    #[test]
    fn block_stripping_is_panic_free_on_multibyte_and_unclosed_input() {
        // An opening tag that never ends, padded with multi-byte characters past
        // the look-ahead window, and many unclosed openings in a row.
        let long_attr = format!("<system-reminder {}", "é".repeat(600));
        assert_eq!(strip_injected_blocks(&long_attr), long_attr);
        let many = "<skill>".repeat(2000);
        assert_eq!(strip_injected_blocks(&many), many);
        let mixed = "før <heartbeat>æøå</heartbeat> efter — 日本語";
        let out = strip_injected_blocks(mixed);
        assert!(out.contains("før") && out.contains("efter — 日本語") && !out.contains("æøå"));
    }

    #[test]
    fn block_tables_are_inspectable() {
        assert!(default_block_rejects().contains(&"system-reminder"));
        assert!(default_block_reject_prefixes().contains(&"external_codex_apps_"));
        assert_eq!(default_block_unwraps(), ["command-args"]);
    }

    #[test]
    fn projection_is_deterministic() {
        let g = f();
        let t = "<tool-use-id>x</tool-use-id>\nplease add a healthcheck endpoint to the server";
        assert_eq!(g.clean(t), g.clean(t));
    }
}
