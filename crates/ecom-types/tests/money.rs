use ecom_types::{CurrencyCode, Money};
use rust_decimal::Decimal;
use std::str::FromStr;

#[test]
fn money_json_amount_is_string() {
    let money = Money::new(
        Decimal::from_str("12.50").unwrap(),
        CurrencyCode::parse("USD").unwrap(),
    )
    .unwrap();
    let value = serde_json::to_value(&money).expect("serialize money");
    assert!(
        value["amount"].is_string(),
        "JSON amount must be a decimal string, got {}",
        value["amount"]
    );
    assert_eq!(value["amount"], "12.50");
    assert_eq!(value["currency"], "USD");
}

#[test]
fn money_rejects_scale_above_four() {
    let err = Money::new(
        Decimal::from_str("1.00001").unwrap(),
        CurrencyCode::parse("USD").unwrap(),
    )
    .unwrap_err();
    assert_eq!(err, ecom_types::MoneyError::TooManyDecimals);
}
