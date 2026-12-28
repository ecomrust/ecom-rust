use serde::{Deserialize, Serialize};

/// RED stub: amount is a JSON number until the locked Money type lands.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Money {
    pub amount: f64,
    pub currency: String,
}
