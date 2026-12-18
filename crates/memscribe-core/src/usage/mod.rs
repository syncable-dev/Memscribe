//! Device-local evidence, separate from CaptureEvent and PreparedNode.
//! Consumers should use UsageObservation::decode at the trust boundary.
mod capture;
mod replay;

pub use replay::select_usage;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const USAGE_SCHEMA_VERSION: u32 = 1;
pub const NORMALIZER_VERSION: u32 = 1;
pub const USAGE_SCHEMA: &str = include_str!("../../contracts/usage/v1/schema.json");
const MAX_SAFE: u64 = (1 << 53) - 1;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum UsageError {
    #[error("unsupported usage schema or normalizer version")]
    UnsupportedVersion,
    #[error("invalid usage observation")]
    Invalid,
    #[error("conflicting usage for the same event or interval")]
    Conflict,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct UsageContext {
    pub workspace_id: String,
    pub tenant_id: Option<String>,
    pub project_id: Option<String>,
    pub repository_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct UsageSource {
    pub collector: Collector,
    /// Stable agent identifier, independent of model, vendor and transport.
    pub harness: String,
    pub adapter: String,
    pub adapter_version: String,
    pub provider: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportedFee {
    /// Decimal, in major units of the stated currency. Never a list-price estimate.
    pub amount: String,
    pub currency: String,
}

macro_rules! wire_enum {
    ($name:ident { $($variant:ident),+ }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }
    };
}

wire_enum!(Collector {
    Memscribe,
    Formation
});
wire_enum!(CounterMode { Delta, Cumulative });
wire_enum!(UsageScope {
    Request,
    Turn,
    MainLoop,
    Attempt,
    Session
});
wire_enum!(Finality { Provisional, Final });
wire_enum!(Outcome {
    Completed,
    Failed,
    Cancelled,
    Interrupted
});
wire_enum!(InputBasis {
    Inclusive,
    Fresh,
    Unknown
});
wire_enum!(Coverage {
    Complete,
    Partial,
    Unavailable
});
wire_enum!(CoverageReason {
    NotReported,
    Unsupported,
    MissingCounters,
    UnknownBasis,
    MissingBaseline,
    AmbiguousScope,
    MixedModels,
    Truncated,
    Deferred,
    Conflict
});

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TokenCounters {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
    pub cache_write5m_tokens: Option<u64>,
    pub cache_write1h_tokens: Option<u64>,
    pub reasoning_output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct UsageObservation {
    pub schema_version: u32,
    pub normalizer_version: u32,
    pub context: UsageContext,
    pub source: UsageSource,
    pub observed_at_ms: u64,
    pub session_id: String,
    pub event_id: String,
    pub segment_id: String,
    pub interval_id: String,
    pub sequence: u64,
    pub turn_id: Option<String>,
    pub request_id: Option<String>,
    pub message_id: Option<String>,
    pub parent_id: Option<String>,
    pub run_id: Option<String>,
    pub requested_model: Option<String>,
    pub resolved_model: Option<String>,
    pub effort: Option<String>,
    pub mode: CounterMode,
    pub scope: UsageScope,
    pub finality: Finality,
    pub outcome: Option<Outcome>,
    pub input_basis: InputBasis,
    pub raw: TokenCounters,
    pub tokens: TokenCounters,
    pub coverage: Coverage,
    pub reason: Option<CoverageReason>,
    pub reported_fee: Option<ReportedFee>,
    pub rate_ref: Option<String>,
}

pub(super) fn valid_id(s: &str) -> bool {
    (1..=192).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@+~-".contains(&b))
}

fn require(condition: bool) -> Result<(), UsageError> {
    condition.then_some(()).ok_or(UsageError::Invalid)
}

impl TokenCounters {
    fn values(self) -> [Option<u64>; 8] {
        [
            self.input_tokens,
            self.output_tokens,
            self.cached_input_tokens,
            self.cache_creation_input_tokens,
            self.cache_write5m_tokens,
            self.cache_write1h_tokens,
            self.reasoning_output_tokens,
            self.total_tokens,
        ]
    }

    /// Normalize one delta or one snapshot. Subsets never increase a total twice.
    pub fn normalize(self, basis: InputBasis) -> Result<Self, UsageError> {
        let read = self.cached_input_tokens;
        let write = self.cache_creation_input_tokens;
        let short = self.cache_write5m_tokens;
        let long = self.cache_write1h_tokens;
        let output = self.output_tokens;
        let reasoning = self.reasoning_output_tokens;
        let total = self.total_tokens;
        for value in self.values().into_iter().flatten() {
            require(value <= MAX_SAFE)?;
        }
        let lifetimes = short.unwrap_or(0) + long.unwrap_or(0);
        require(lifetimes <= write.unwrap_or(MAX_SAFE))?;
        let cache_min = read.unwrap_or(0) + write.unwrap_or(lifetimes);
        require(cache_min <= MAX_SAFE)?;
        require(reasoning.unwrap_or(0) <= output.unwrap_or(MAX_SAFE))?;
        let input = match basis {
            InputBasis::Inclusive => self.input_tokens,
            InputBasis::Fresh => self
                .input_tokens
                .zip(read)
                .zip(write)
                .map(|((f, r), w)| f + r + w),
            InputBasis::Unknown => None,
        };
        let min_input = match basis {
            InputBasis::Fresh => self.input_tokens.unwrap_or(0) + cache_min,
            _ => cache_min.max(self.input_tokens.unwrap_or(0)),
        };
        require(input.is_none_or(|i| i >= cache_min))?;
        require(min_input + output.or(reasoning).unwrap_or(0) <= total.unwrap_or(MAX_SAFE))?;
        let sum = input.zip(output).map(|(i, o)| i + o);
        require(total.zip(sum).is_none_or(|(a, b)| a == b))?;
        Ok(Self {
            input_tokens: input,
            total_tokens: total.or(sum),
            ..self
        })
    }
}

impl UsageObservation {
    /// Reject new wire versions before interpreting their fields. Errors never echo payloads.
    pub fn decode(json: &str) -> Result<Self, UsageError> {
        let value: serde_json::Value =
            serde_json::from_str(json).map_err(|_| UsageError::Invalid)?;
        for (field, expected) in [
            ("schemaVersion", USAGE_SCHEMA_VERSION),
            ("normalizerVersion", NORMALIZER_VERSION),
        ] {
            if value[field]
                .as_u64()
                .is_some_and(|v| v != u64::from(expected))
            {
                return Err(UsageError::UnsupportedVersion);
            }
        }
        let row: Self = serde_json::from_value(value).map_err(|_| UsageError::Invalid)?;
        row.validate()?;
        Ok(row)
    }

    pub fn validate(&self) -> Result<(), UsageError> {
        if self.schema_version != USAGE_SCHEMA_VERSION
            || self.normalizer_version != NORMALIZER_VERSION
        {
            return Err(UsageError::UnsupportedVersion);
        }
        require(self.observed_at_ms <= MAX_SAFE && self.sequence <= MAX_SAFE)?;
        for id in [
            &self.context.workspace_id,
            &self.session_id,
            &self.event_id,
            &self.segment_id,
            &self.interval_id,
            &self.source.harness,
            &self.source.adapter,
            &self.source.adapter_version,
        ] {
            require(valid_id(id))?;
        }
        for id in [
            &self.context.tenant_id,
            &self.context.project_id,
            &self.context.repository_id,
            &self.source.provider,
            &self.turn_id,
            &self.request_id,
            &self.message_id,
            &self.parent_id,
            &self.run_id,
            &self.requested_model,
            &self.resolved_model,
            &self.effort,
            &self.rate_ref,
        ]
        .into_iter()
        .flatten()
        {
            require(valid_id(id))?;
        }
        if let Some(fee) = &self.reported_fee {
            use std::sync::LazyLock;
            static DECIMAL: LazyLock<regex::Regex> = LazyLock::new(|| {
                regex::Regex::new(r"^(0|[1-9][0-9]{0,17})(\.[0-9]{1,12})?$").unwrap()
            });
            require(
                DECIMAL.is_match(&fee.amount)
                    && fee.currency.len() == 3
                    && fee.currency.bytes().all(|b| b.is_ascii_uppercase()),
            )?;
        }
        require(self.raw.normalize(self.input_basis)? == self.tokens)?;
        let empty = self.raw == TokenCounters::default();
        require(match self.coverage {
            Coverage::Complete => {
                self.reason.is_none()
                    && self.tokens.input_tokens.is_some()
                    && self.tokens.output_tokens.is_some()
            }
            Coverage::Partial => !empty && self.reason.is_some(),
            Coverage::Unavailable => empty && self.reason.is_some(),
        })
    }
}
