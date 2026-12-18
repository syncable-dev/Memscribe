//! # memscribe-core
//!
//! The deterministic, zero-LLM **contract** at the heart of Memscribe.
//!
//! This crate defines the thin waist that decouples per-tool adapters from
//! everything downstream:
//!
//! - The normalized event model ([`CaptureEvent`] / [`EventKind`]) — the system
//!   of record produced by adapters.
//! - The output contract ([`node::PreparedNode`]) — the typed nodes the
//!   consumer layer (MemCortex) ingests, each carrying a [`node::FactStatus`].
//! - The [`TranscriptAdapter`] and [`Sink`] traits — the two plug points.
//! - The deterministic pipeline: [`gate`] → [`segmenter`] → [`binder`] →
//!   [`nodeprep`], plus a [`redact`] pass.
//!
//! Everything here is a pure function of its input. No model is ever called.
//! That is what makes Memscribe golden-file, property, and fuzz testable.
#![forbid(unsafe_code)]

pub mod adapter;
pub mod binder;
pub mod error;
pub mod gate;
pub mod gitcommit;
pub mod governance_doc;
pub mod humanlink;
pub mod intent;
pub mod languageness;
pub mod model;
pub mod node;
pub mod nodeprep;
pub mod pipeline;
pub mod polarity;
pub mod prose;
pub mod redact;
pub mod segmenter;
pub mod sink;
pub mod speechact;
pub mod usage;

pub use usage::UsageObservation;

pub use adapter::{
    DiscoverCfg, ParseCtx, RawRecord, SchemaVariant, StoreReader, TranscriptAdapter,
    TranscriptHandle,
};
pub use binder::{Binder, DefaultBinder};
pub use error::{ParseError, PipelineError, SinkError};
pub use gate::{CommitmentGate, GateRule, Tier};
pub use gitcommit::{
    classify_commit, commit_message, git_segmentation, is_revert, mine_commit_nodes, scan_adr_refs,
    CommitInput, GitDecision, MAX_COMMIT_MESSAGE_CHARS,
};
pub use governance_doc::{
    classify_governance_doc, DocClass, GovernanceDoc, ParseQuality, SidecarSignals,
};
pub use intent::IntentFilter;
pub use languageness::{is_garbage, languageness};
pub use model::{
    content_id, CaptureEvent, Diff, EventKind, GitRef, Part, ProjectRef, SourceKind,
    SourceLocation, Timestamp, Usage, SCHEMA_VERSION,
};
pub use node::{
    BindingEdge, CheckRef, CodeEpisode, CommitmentMarker, ConversationSpan, CorrelationTuple,
    DecisionOrigin, DecisionRecord, FactStatus, GovernanceFacts, HumanStand, MarkerCategory,
    NodeId, Opt, PreparedNode, ProvRecord, Relation, ScopeNode, StandKind,
};
pub use nodeprep::{DefaultNodePrep, NodePrep};
pub use pipeline::DefaultPipeline;
pub use polarity::{analyze_polarity, Polarity};
pub use prose::ProseFilter;
pub use redact::Redactor;
pub use segmenter::{
    DecisionCandidate, DefaultSegmenter, EpisodeRecord, HumanLink, LinkedTurn, Segmentation,
    Segmenter,
};
pub use sink::{Sink, VecSink};
pub use speechact::is_decisional_act;
