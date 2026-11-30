//! The redaction pass (whitepaper §8.6, §11).
//!
//! A deterministic pass that strips known secret patterns (API keys, tokens,
//! private-key blocks, `.env`-style assignments) from node text *before* the
//! sink. A `--no-content` mode elides all verbatim text and keeps only
//! structure. Redaction is on by default for known secret patterns.

use crate::node::PreparedNode;
use regex::Regex;

/// Default secret-detecting patterns, as `(label, pattern)` pairs.
#[must_use]
fn default_patterns() -> Vec<(&'static str, &'static str)> {
    vec![
        ("anthropic_key", r"sk-ant-[A-Za-z0-9_-]{16,}"),
        ("openai_key", r"sk-[A-Za-z0-9]{20,}"),
        ("aws_access_key", r"AKIA[0-9A-Z]{16}"),
        ("github_token", r"gh[pousr]_[A-Za-z0-9]{20,}"),
        ("slack_token", r"xox[baprs]-[A-Za-z0-9-]{10,}"),
        ("google_api_key", r"AIza[0-9A-Za-z_-]{35}"),
        ("bearer_token", r"(?i)bearer\s+[A-Za-z0-9._~+/-]{16,}=*"),
        (
            "assignment_secret",
            r#"(?i)\b(?:api[_-]?key|secret|token|password|passwd|access[_-]?key)\b\s*[=:]\s*[^\s'"]{6,}"#,
        ),
        (
            "private_key_block",
            r"-----BEGIN (?:RSA |EC |OPENSSH |DSA |PGP )?PRIVATE KEY-----[\s\S]*?-----END (?:RSA |EC |OPENSSH |DSA |PGP )?PRIVATE KEY-----",
        ),
    ]
}

/// The redactor.
#[derive(Debug)]
pub struct Redactor {
    patterns: Vec<(String, Regex)>,
    no_content: bool,
}

impl Default for Redactor {
    fn default() -> Self {
        Self::with_default_patterns(false)
    }
}

impl Redactor {
    /// Build a redactor from the default patterns. `no_content` elides all text.
    ///
    /// # Panics
    /// Never in practice — the default patterns are exercised by tests.
    #[must_use]
    pub fn with_default_patterns(no_content: bool) -> Self {
        let patterns = default_patterns()
            .into_iter()
            .map(|(label, pat)| {
                (
                    label.to_string(),
                    Regex::new(pat).expect("default redaction patterns must compile"),
                )
            })
            .collect();
        Redactor {
            patterns,
            no_content,
        }
    }

    /// Build a redactor from custom `(label, pattern)` pairs.
    ///
    /// # Errors
    /// Returns the regex error if any pattern fails to compile.
    pub fn from_patterns<S: AsRef<str>>(
        pairs: impl IntoIterator<Item = (S, S)>,
        no_content: bool,
    ) -> Result<Self, regex::Error> {
        let mut patterns = Vec::new();
        for (label, pat) in pairs {
            patterns.push((label.as_ref().to_string(), Regex::new(pat.as_ref())?));
        }
        Ok(Redactor {
            patterns,
            no_content,
        })
    }

    /// Whether `--no-content` mode is on.
    #[must_use]
    pub fn is_no_content(&self) -> bool {
        self.no_content
    }

    /// Redact a string. In `no_content` mode, returns a structural placeholder.
    /// Otherwise replaces each secret match with `[REDACTED:<label>]`.
    /// Deterministic: patterns are applied in a fixed order.
    #[must_use]
    pub fn redact_text(&self, s: &str) -> String {
        if self.no_content {
            return "[content elided]".to_string();
        }
        let mut out = s.to_string();
        for (label, re) in &self.patterns {
            out = re
                .replace_all(&out, format!("[REDACTED:{label}]").as_str())
                .into_owned();
        }
        out
    }

    /// Whether the text contains any secret (before redaction).
    #[must_use]
    pub fn contains_secret(&self, s: &str) -> bool {
        self.patterns.iter().any(|(_, re)| re.is_match(s))
    }

    /// Redact a prepared node in place (text, epitome, and diff contents).
    pub fn redact_node(&self, node: &mut PreparedNode) {
        match node {
            PreparedNode::Conversation(c) => {
                c.text = self.redact_text(&c.text);
            }
            PreparedNode::Decision(d) => {
                d.epitome = self.redact_text(&d.epitome);
                for opt in &mut d.considered_options {
                    opt.text = self.redact_text(&opt.text);
                }
                if let Some(message) = d.commit_message.take() {
                    d.commit_message = Some(self.redact_text(&message));
                }
                if let Some(stand) = &mut d.stand {
                    stand.words = self.redact_text(&stand.words);
                    if let Some(a) = stand.replying_to.take() {
                        stand.replying_to = Some(self.redact_text(&a));
                    }
                }
            }
            PreparedNode::Episode(e) => {
                if let Some(n) = e.narration.take() {
                    e.narration = Some(self.redact_text(&n));
                }
                if let Some(old) = e.diff.old.take() {
                    e.diff.old = Some(self.redact_text(&old));
                }
                if let Some(new) = e.diff.new.take() {
                    e.diff.new = Some(self.redact_text(&new));
                }
                if let Some(u) = e.diff.unified.take() {
                    e.diff.unified = Some(self.redact_text(&u));
                }
            }
            PreparedNode::Binding(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_known_keys() {
        let r = Redactor::default();
        let out = r.redact_text("export OPENAI_API_KEY=sk-abcdefghijklmnopqrstuvwx1234");
        assert!(!out.contains("sk-abcdefghijklmnopqrst"));
        assert!(out.contains("[REDACTED:"));
    }

    #[test]
    fn no_content_elides_everything() {
        let r = Redactor::with_default_patterns(true);
        assert_eq!(r.redact_text("anything at all"), "[content elided]");
    }

    #[test]
    fn redaction_is_deterministic() {
        let r = Redactor::default();
        let s = "token: ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        assert_eq!(r.redact_text(s), r.redact_text(s));
    }

    // -----------------------------------------------------------------------
    // Component D — `redact_node` on a governance-doc-shaped `DecisionRecord`.
    // -----------------------------------------------------------------------

    /// `redact_node` still redacts a governance-sourced `Decision`'s free-text
    /// `epitome` (a secret pasted into an ADR title/H1 is just as real a leak
    /// as one in a conversation-mined decision) while leaving the closed-
    /// vocabulary `GovernanceFacts` sidecar (`doc_class`/`doc_state`/
    /// `governance_effective`/`parse_quality`/scope selectors) and the
    /// identity fields (`repo_identity`/`adr_key`) untouched — none of those
    /// are free text a secret pattern could hide in, and redacting a status
    /// string like `"accepted"` would corrupt the V1-contract governance gate
    /// rather than protect anything.
    #[test]
    fn redact_node_redacts_epitome_but_not_governance_facts() {
        use crate::node::{DecisionOrigin, GovernanceFacts, ScopeNode};
        use time::OffsetDateTime;

        let mut node = PreparedNode::Decision(crate::node::DecisionRecord {
            epitome: "export OPENAI_API_KEY=sk-abcdefghijklmnopqrstuvwx1234".to_string(),
            considered_options: Vec::new(),
            is_ban: false,
            superseded_by: None,
            confirmation: None,
            source_span: 0..1,
            fact_status: crate::node::FactStatus::Observed,
            timestamp: OffsetDateTime::UNIX_EPOCH,
            decided_by: None,
            origin: DecisionOrigin::Governance,
            repo_identity: Some("acme/widgets".to_string()),
            adr_key: Some("857".to_string()),
            governance: Some(GovernanceFacts {
                doc_class: "decision_record".to_string(),
                doc_state: "accepted".to_string(),
                governance_effective: true,
                parse_quality: "full_parse".to_string(),
                scope: Some(ScopeNode {
                    selectors: vec!["path:src/capability/**".to_string()],
                }),
            }),
            stand: None,
            commit_message: None,
        });

        let r = Redactor::default();
        r.redact_node(&mut node);

        let PreparedNode::Decision(d) = node else {
            unreachable!()
        };
        assert!(
            !d.epitome.contains("sk-abcdefghijklmnopqrst"),
            "the secret in the epitome must be redacted"
        );
        assert!(d.epitome.contains("[REDACTED:"));
        // Everything else is untouched, byte-for-byte.
        assert_eq!(d.repo_identity.as_deref(), Some("acme/widgets"));
        assert_eq!(d.adr_key.as_deref(), Some("857"));
        let g = d.governance.expect("governance sidecar survives redaction");
        assert_eq!(g.doc_class, "decision_record");
        assert_eq!(g.doc_state, "accepted");
        assert!(g.governance_effective);
        assert_eq!(g.parse_quality, "full_parse");
        assert_eq!(
            g.scope.expect("scope survives redaction").selectors,
            vec!["path:src/capability/**".to_string()]
        );
    }

    /// A human's governance record keeps their words and the proposal they
    /// approved: both are free text and both are redacted.
    #[test]
    fn redact_node_redacts_the_human_stand() {
        use crate::node::{DecisionOrigin, HumanStand, StandKind};
        use time::OffsetDateTime;

        let secret = "sk-abcdefghijklmnopqrstuvwx1234";
        let mut node = PreparedNode::Decision(crate::node::DecisionRecord {
            epitome: "yes".to_string(),
            considered_options: Vec::new(),
            is_ban: false,
            superseded_by: None,
            confirmation: None,
            source_span: 3..4,
            fact_status: crate::node::FactStatus::Observed,
            timestamp: OffsetDateTime::UNIX_EPOCH,
            decided_by: None,
            origin: DecisionOrigin::Conversation,
            repo_identity: None,
            adr_key: None,
            governance: None,
            stand: Some(HumanStand {
                kind: StandKind::Approval,
                words: format!("yes, the key is OPENAI_API_KEY={secret}"),
                replying_to: Some(format!("I will set OPENAI_API_KEY={secret} in the env")),
            }),
            commit_message: None,
        });

        Redactor::default().redact_node(&mut node);

        let PreparedNode::Decision(d) = node else {
            unreachable!()
        };
        let stand = d.stand.expect("the stand survives redaction");
        assert_eq!(stand.kind, StandKind::Approval);
        assert!(!stand.words.contains(secret));
        assert!(!stand
            .replying_to
            .expect("replying_to kept")
            .contains(secret));
    }

    /// A git-mined decision's commit message is free text: redacted.
    #[test]
    fn redact_node_redacts_the_commit_message() {
        use crate::node::DecisionOrigin;
        use time::OffsetDateTime;

        let secret = "sk-abcdefghijklmnopqrstuvwx1234";
        let mut node = PreparedNode::Decision(crate::node::DecisionRecord {
            epitome: "use the env key".to_string(),
            considered_options: Vec::new(),
            is_ban: false,
            superseded_by: None,
            confirmation: None,
            source_span: 0..1,
            fact_status: crate::node::FactStatus::DeterministicallyDerived,
            timestamp: OffsetDateTime::UNIX_EPOCH,
            decided_by: Some("Dev <dev@example.com>".to_string()),
            origin: DecisionOrigin::GitCommit,
            repo_identity: None,
            adr_key: None,
            governance: None,
            stand: None,
            commit_message: Some(format!(
                "feat: use the env key\n\nOPENAI_API_KEY={secret} works locally."
            )),
        });

        Redactor::default().redact_node(&mut node);

        let PreparedNode::Decision(d) = node else {
            unreachable!()
        };
        let message = d.commit_message.expect("the message survives redaction");
        assert!(message.starts_with("feat: use the env key"));
        assert!(!message.contains(secret));
        assert!(message.contains("[REDACTED:"));
    }

    /// What the agent said when it made an edit is free text: redacted.
    #[test]
    fn redact_node_redacts_the_edit_narration() {
        let secret = "sk-abcdefghijklmnopqrstuvwx1234";
        let mut node = PreparedNode::Episode(crate::node::CodeEpisode {
            path: "env.rs".into(),
            diff: crate::model::Diff::for_path("env.rs"),
            git: None,
            episode_id: "ep-1".into(),
            narration: Some(format!("Setting OPENAI_API_KEY={secret} in the env file.")),
        });
        Redactor::default().redact_node(&mut node);
        let PreparedNode::Episode(e) = node else {
            unreachable!()
        };
        assert!(!e.narration.expect("narration kept").contains(secret));
    }
}
