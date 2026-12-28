//! Provenance envelopes (`[From <who> · <mode> · <authority>]`), anti-injection
//! `escape_notes`, and Chief-chain authority inheritance (Invariants **I3** & **I4**).

use serde::{Deserialize, Serialize};

use crate::store::roster::TrustPolicy;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Origin {
    #[default]
    Person,
    Routine,
    Outside,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AssignmentMode {
    #[default]
    Work,
    Consult,
    Notify,
}

impl AssignmentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Work => "work",
            Self::Consult => "consult",
            Self::Notify => "notify",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReplyMode {
    #[default]
    Resume,
    Poll,
    None,
}

fn trust_rank(t: TrustPolicy) -> u8 {
    match t {
        TrustPolicy::Ask => 0,
        TrustPolicy::AutoEdit => 1,
        TrustPolicy::Autonomous => 2,
    }
}

fn from_rank(r: u8) -> TrustPolicy {
    match r {
        0 => TrustPolicy::Ask,
        1 => TrustPolicy::AutoEdit,
        _ => TrustPolicy::Autonomous,
    }
}

/// Invariant **I3**:
/// `level = max(own, inherited)` ONLY when delegated by a managing Chief of
/// Staff on an assignment originating from `Person` or `Routine` (never `Outside`
/// webhooks/APIs), and bounded by the target engine's native capabilities.
pub fn effective_authority(
    own: TrustPolicy,
    inherited: Option<TrustPolicy>,
    origin: Origin,
    from_chief: bool,
    engine_supports_autonomous: bool,
) -> TrustPolicy {
    let base_rank = if from_chief && matches!(origin, Origin::Person | Origin::Routine) {
        inherited.map_or(trust_rank(own), |inh| trust_rank(own).max(trust_rank(inh)))
    } else {
        trust_rank(own)
    };
    let capped = if !engine_supports_autonomous { base_rank.min(1) } else { base_rank };
    from_rank(capped)
}

/// Escapes untrusted notes/payloads so embedded `[From ...]` headers or XML
/// system tags cannot spoof provenance envelopes (**I4**).
pub fn escape_notes(raw: &str) -> String {
    raw.replace("[From ", "[from ")
        .replace("<system_instructions>", "&lt;system_instructions&gt;")
        .replace("</system_instructions>", "&lt;/system_instructions&gt;")
}

/// Formats the canonical single-line provenance envelope (**I4**).
pub fn format_provenance_envelope(
    from_who: &str,
    mode: AssignmentMode,
    authority: TrustPolicy,
    body: &str,
) -> String {
    let clean_who = from_who.replace(['[', ']', '\n', '\r'], " ").trim().to_string();
    let escaped = escape_notes(body.trim());
    format!("[From {} · {} · {}]\n{}", clean_who, mode.as_str(), authority.id(), escaped)
}
