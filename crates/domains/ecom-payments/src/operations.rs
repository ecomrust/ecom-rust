//! Provider results as payments records them.

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Succeeded,
    Requested,
    Failed,
    Unknown,
}

pub struct ProviderResult {
    pub outcome: Outcome,
    pub reference: Option<String>,
    pub operation_reference: Option<String>,
    pub test: bool,
    pub provider_data: Value,
    pub failure_kind: Option<String>,
    pub failure_code: Option<String>,
    pub failure_message: Option<String>,
}

/// Trimmed text of at most `limit` characters, or `None` when empty.
pub fn clean(raw: Option<&str>, limit: usize) -> Option<String> {
    let text: String = raw?.trim().chars().filter(|c| *c != '\0').take(limit).collect();
    (!text.is_empty()).then_some(text)
}

/// PostgreSQL `jsonb` cannot store NUL characters.
pub fn without_nul(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace('\0', "")),
        Value::Array(items) => Value::Array(items.into_iter().map(without_nul).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter().map(|(k, v)| (k.replace('\0', ""), without_nul(v))).collect(),
        ),
        other => other,
    }
}

impl ProviderResult {
    pub fn parse(body: &Value) -> Self {
        let outcome = match body["outcome"].as_str() {
            Some("succeeded") => Outcome::Succeeded,
            Some("requested") => Outcome::Requested,
            Some("unknown") => Outcome::Unknown,
            _ => Outcome::Failed,
        };
        let failure = &body["failure"];
        let kind = failure["kind"].as_str().map(|k| k.replace('-', "_"));
        let provider_data = match &body["provider_data"] {
            Value::String(text) => serde_json::from_str(text).unwrap_or_else(|_| json!({})),
            Value::Object(_) => body["provider_data"].clone(),
            _ => json!({}),
        };
        Self {
            outcome,
            reference: clean(body["reference"].as_str(), usize::MAX),
            operation_reference: clean(body["operation_reference"].as_str(), usize::MAX),
            test: body["test"].as_bool().unwrap_or(false),
            provider_data: without_nul(provider_data),
            failure_kind: (outcome == Outcome::Failed).then(|| {
                match kind.as_deref() {
                    Some(
                        k @ ("declined" | "action_required" | "incorrect_details" | "source_invalid"
                        | "fraud_suspected" | "processing_error"),
                    ) => k.to_string(),
                    _ => "processing_error".to_string(),
                }
            }),
            failure_code: clean(failure["reason_code"].as_str(), 100),
            failure_message: clean(failure["message"].as_str(), 500),
        }
    }

    /// The reference of a capture or refund. An unknown outcome without its own reference keeps
    /// none, so the webhook that later names it can still find the operation.
    pub fn pending_reference(&self) -> Option<String> {
        match (&self.operation_reference, self.outcome) {
            (Some(own), _) => Some(own.clone()),
            (None, Outcome::Unknown) => None,
            (None, _) => self.reference.clone(),
        }
    }

    pub fn unknown() -> Self {
        Self::parse(&json!({ "outcome": "unknown" }))
    }

    pub fn failed(code: &str, message: &str) -> Self {
        Self::parse(&json!({
            "outcome": "failed",
            "failure": { "kind": "processing_error", "reason_code": code, "message": message },
        }))
    }
}

/// A provider `json` field as an object.
pub fn object(value: &Value) -> Value {
    let parsed = match value {
        Value::String(text) => serde_json::from_str(text).unwrap_or_else(|_| json!({})),
        other => other.clone(),
    };
    if parsed.is_object() { without_nul(parsed) } else { json!({}) }
}

/// A provider failure as `(kind, code, message)`.
pub fn failure(value: &Value) -> (Option<String>, Option<String>, Option<String>) {
    let parsed = ProviderResult::parse(&json!({ "outcome": "failed", "failure": value }));
    (parsed.failure_kind, parsed.failure_code, parsed.failure_message)
}
