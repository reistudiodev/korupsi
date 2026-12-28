//! Parallel fan-out (`coordinate_bots`, `burst`), Second Opinion model threads,
//! Human Hand-Off cards, and Chief Incident reporting.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HandOffKind {
    #[serde(rename = "sign-in-needed")]
    SignIn,
    #[serde(rename = "human-check-needed")]
    HumanCheck,
    #[serde(rename = "payment-details-needed")]
    PaymentDetails,
    #[serde(rename = "approval-needed")]
    Approval,
}

impl HandOffKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::SignIn => "Sign-in needed",
            Self::HumanCheck => "Human check needed",
            Self::PaymentDetails => "Payment details needed",
            Self::Approval => "Your approval needed",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "sign-in" | "signin" | "sign_in_needed" => Self::SignIn,
            "payment" | "payment_details_needed" => Self::PaymentDetails,
            "approval" | "approval_needed" => Self::Approval,
            _ => Self::HumanCheck,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandOffCard {
    pub id: String,
    pub bot_id: String,
    pub kind: HandOffKind,
    pub summary: String,
    pub resolved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamIncident {
    pub id: String,
    pub bot_id: String,
    pub bot_name: String,
    pub department: String,
    pub reason: String,
    pub created_secs: u64,
    pub reported_to_chief_id: Option<String>,
}

/// Validates a `start_thread` second-opinion model selection: refuses silent
/// fallback to the calling bot's own `(engine, model)` when an explicit
/// second-opinion `model_selection` is requested!
pub fn validate_second_opinion_model(
    own_engine: agent_runtime::RuntimeKind,
    own_model: &str,
    requested_engine: Option<agent_runtime::RuntimeKind>,
    requested_model: &str,
    engine_ready: bool,
) -> Result<(agent_runtime::RuntimeKind, String), String> {
    let target_engine = requested_engine.unwrap_or(own_engine);
    let clean_model = requested_model.trim();
    if clean_model.is_empty() {
        return Err("Second opinion requires an explicit `model` in `model_selection`.".into());
    }
    if !engine_ready {
        return Err(format!(
            "Requested engine '{}' for second opinion is not ready — refusing to fall back silently to your own model.",
            target_engine.label()
        ));
    }
    if target_engine == own_engine && clean_model.eq_ignore_ascii_case(own_model.trim()) {
        return Err(format!(
            "Second opinion requested `{clean_model}` on {}, which is already your active model — pick a different model or engine.",
            own_engine.label()
        ));
    }
    Ok((target_engine, clean_model.to_string()))
}
