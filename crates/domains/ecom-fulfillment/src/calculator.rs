use ecom_types::{CurrencyCode, Money};
use rust_decimal::Decimal;
use serde_json::Value;

/// What a calculator measures on a parcel.
#[derive(Clone, Copy, Debug)]
pub struct Load {
    pub currency: CurrencyCode,
    pub quantity: i64,
    pub item_total: Decimal,
    pub digital: bool,
}

fn read(value: &Value, currency: CurrencyCode) -> Option<Money> {
    parse(value.as_str()?, currency)
}

/// A non-negative amount in `currency`, ignoring redundant trailing zeros.
pub fn parse(raw: &str, currency: CurrencyCode) -> Option<Money> {
    let amount = ecom_types::parse_canonical_amount(raw).ok()?.normalize();
    let money = Money::parse(&amount.to_string(), currency).ok()?;
    (!money.amount.is_sign_negative()).then_some(money)
}

/// The calculator's amount, or `None` when the method cannot serve this load.
/// An empty config costs nothing.
pub fn compute(kind: &str, config: &Value, load: Load) -> Option<Money> {
    let currency = load.currency;
    if kind == "digital_delivery" && !load.digital {
        return None;
    }
    if !matches!(
        kind,
        "flat_rate" | "per_item" | "price_sack" | "digital_delivery"
    ) {
        return None;
    }
    if config.as_object()?.is_empty() {
        return Some(Money::zero(currency));
    }
    let per_currency = || read(config.get("amounts")?.get(currency.as_str())?, currency);
    let amount = match kind {
        "per_item" => per_currency()?
            .mul_decimal(Decimal::from(load.quantity))
            .ok()?,
        "price_sack" => {
            if config.get("currency")?.as_str()? != currency.as_str() {
                return None;
            }
            let minimal = read(config.get("minimal_amount")?, currency)?;
            let key = if load.item_total < minimal.amount {
                "normal_amount"
            } else {
                "discount_amount"
            };
            read(config.get(key)?, currency)?
        }
        _ => per_currency()?,
    };
    amount.round().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::str::FromStr;

    fn load(total: &str) -> Load {
        Load {
            currency: CurrencyCode::parse("USD").unwrap(),
            quantity: 3,
            item_total: Decimal::from_str(total).unwrap(),
            digital: false,
        }
    }

    fn cost(kind: &str, config: Value, load: Load) -> Option<String> {
        compute(kind, &config, load).map(|m| m.amount.normalize().to_string())
    }

    #[test]
    fn calculators_price_a_load() {
        let usd = json!({"amounts": {"USD": "2.50"}});
        assert_eq!(
            cost("flat_rate", json!({}), load("10")).as_deref(),
            Some("0")
        );
        assert_eq!(
            cost("flat_rate", usd.clone(), load("10")).as_deref(),
            Some("2.5")
        );
        assert_eq!(
            cost("per_item", usd.clone(), load("10")).as_deref(),
            Some("7.5")
        );
        assert_eq!(
            cost("flat_rate", json!({"amounts": {"EUR": "1"}}), load("10")),
            None
        );
        let sack = json!({"currency": "USD", "minimal_amount": "50", "normal_amount": "8", "discount_amount": "0"});
        assert_eq!(
            cost("price_sack", sack.clone(), load("49.99")).as_deref(),
            Some("8")
        );
        assert_eq!(cost("price_sack", sack, load("50")).as_deref(), Some("0"));
        assert_eq!(cost("digital_delivery", json!({}), load("10")), None);
        let digital = Load {
            digital: true,
            ..load("10")
        };
        assert_eq!(
            cost("digital_delivery", usd, digital).as_deref(),
            Some("2.5")
        );
        assert_eq!(cost("unknown", json!({}), load("10")), None);
    }
}
