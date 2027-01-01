use ecom_types::{CurrencyCode, Money, MoneyError, fold_totals};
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

fn usd() -> CurrencyCode {
    CurrencyCode::parse("USD").unwrap()
}

fn jpy() -> CurrencyCode {
    CurrencyCode::parse("JPY").unwrap()
}

fn kwd() -> CurrencyCode {
    CurrencyCode::parse("KWD").unwrap()
}

fn money(amount: &str, currency: CurrencyCode) -> Money {
    Money::parse(amount, currency).unwrap()
}

#[test]
fn parse_canonical_amount() {
    assert_eq!(
        ecom_types::money::parse_canonical_amount("12.50").unwrap(),
        Decimal::from_str("12.50").unwrap()
    );
    assert_eq!(
        ecom_types::money::parse_canonical_amount("-0.01").unwrap(),
        Decimal::from_str("-0.01").unwrap()
    );
    assert_eq!(
        ecom_types::money::parse_canonical_amount("1,23").unwrap_err(),
        MoneyError::InvalidAmount
    );
    assert_eq!(
        ecom_types::money::parse_canonical_amount("1e2").unwrap_err(),
        MoneyError::InvalidAmount
    );
    assert_eq!(
        ecom_types::money::parse_canonical_amount("").unwrap_err(),
        MoneyError::InvalidAmount
    );

    assert_eq!(
        Money::parse("1.23", usd()).unwrap().amount,
        Decimal::from_str("1.23").unwrap()
    );
    assert_eq!(
        Money::parse("123", jpy()).unwrap().amount,
        Decimal::from_str("123").unwrap()
    );
    assert_eq!(
        Money::parse("1.234", kwd()).unwrap().amount,
        Decimal::from_str("1.234").unwrap()
    );
    assert_eq!(
        Money::parse("1.234", usd()).unwrap_err(),
        MoneyError::TooManyDecimals
    );
    assert_eq!(
        Money::parse("1.2", jpy()).unwrap_err(),
        MoneyError::TooManyDecimals
    );
}

#[test]
fn checked_add_and_sub_refuse_mixed_currency_and_overflow() {
    let a = money("1.00", usd());
    let b = money("2.50", usd());
    assert_eq!(a.checked_add(b).unwrap(), money("3.50", usd()));
    assert_eq!(b.checked_sub(a).unwrap(), money("1.50", usd()));
    assert_eq!(
        a.checked_add(money("1", jpy())).unwrap_err(),
        MoneyError::CurrencyMismatch
    );
    assert_eq!(
        a.checked_sub(money("1", jpy())).unwrap_err(),
        MoneyError::CurrencyMismatch
    );
    let max = Money::new(Decimal::from_str("922337203685477.5807").unwrap(), usd()).unwrap();
    assert_eq!(
        max.checked_add(money("0.01", usd())).unwrap_err(),
        MoneyError::Overflow
    );
}

#[test]
fn mul_decimal_and_round_half_up() {
    let price = money("10.00", usd());
    let rated = price
        .mul_decimal(Decimal::from_str("0.0825").unwrap())
        .unwrap();
    assert_eq!(rated.round().unwrap(), money("0.83", usd()));

    let jpy_price = money("100", jpy());
    let jpy_rated = jpy_price
        .mul_decimal(Decimal::from_str("0.1").unwrap())
        .unwrap();
    assert_eq!(jpy_rated.round().unwrap(), money("10", jpy()));

    let kwd_price = money("1.000", kwd());
    let half = kwd_price
        .mul_decimal(Decimal::from_str("0.0005").unwrap())
        .unwrap();
    assert_eq!(half.round().unwrap(), money("0.001", kwd()));
}

#[test]
fn round_rejects_overflow_at_jpy_and_kwd_maximums() {
    let max = Decimal::from_str("922337203685477.5807").unwrap();
    let min = Decimal::from_str("-922337203685477.5807").unwrap();
    for currency in [jpy(), kwd()] {
        let high = Money::new(max, currency).unwrap();
        assert_eq!(high.round().unwrap_err(), MoneyError::Overflow);
        let low = Money::new(min, currency).unwrap();
        assert_eq!(low.round().unwrap_err(), MoneyError::Overflow);
    }
    let usd_high = Money::new(max, usd()).unwrap();
    assert_eq!(
        usd_high.round().unwrap().amount,
        Decimal::from_str("922337203685477.58").unwrap()
    );
}

#[test]
fn serialize_refuses_scale_above_four() {
    let product = money("10.00", usd())
        .mul_decimal(Decimal::from_str("0.3333").unwrap())
        .unwrap();
    assert!(product.amount.scale() > 4);
    assert!(serde_json::to_value(&product).is_err());

    let stored = money("12.50", usd());
    let value = serde_json::to_value(&stored).unwrap();
    assert_eq!(value["amount"], "12.50");
    let padded = Money::new(Decimal::from_str("1.230").unwrap(), usd()).unwrap();
    assert_eq!(serde_json::to_value(&padded).unwrap()["amount"], "1.230");
}

#[test]
fn to_minor_units_usd_and_jpy() {
    assert_eq!(money("1.23", usd()).to_minor_units().unwrap(), 123);
    assert_eq!(money("123", jpy()).to_minor_units().unwrap(), 123);
    assert_eq!(money("1.234", kwd()).to_minor_units().unwrap(), 1234);
}

#[test]
fn allocate_splits_remainder() {
    let parts = money("10.00", usd())
        .allocate(&[Decimal::from(1), Decimal::from(1), Decimal::from(1)])
        .unwrap();
    assert_eq!(
        parts,
        vec![
            money("3.34", usd()),
            money("3.33", usd()),
            money("3.33", usd())
        ]
    );
}

#[test]
fn fold_totals_sums_lines() {
    let folded = fold_totals(
        money("20.00", usd()),
        money("4.00", usd()),
        &[money("5.00", usd())],
        &[money("1.00", usd())],
        &[money("1.60", usd())],
        money("0.80", usd()),
    )
    .unwrap();
    assert_eq!(folded.total, money("21.60", usd()));
    assert_eq!(folded.included_tax, money("0.80", usd()));
}

#[test]
fn allocate_splits_very_large_amounts_exactly() {
    let usd = CurrencyCode::parse("USD").unwrap();
    let big = Decimal::from_str("400000000000000").unwrap();
    let total = Money::new(big, usd).unwrap();
    let parts = total.allocate(&[big, big]).unwrap();
    assert_eq!(
        parts[0].amount,
        Decimal::from_str("200000000000000").unwrap()
    );
    assert_eq!(parts[0], parts[1]);

    let odd = Money::new(Decimal::from_str("400000000000000.01").unwrap(), usd).unwrap();
    let weights = [
        big,
        Decimal::from_str("0.01").unwrap(),
        Decimal::MAX,
        Decimal::new(1, 28),
    ];
    let parts = odd.allocate(&weights).unwrap();
    let sum: Decimal = parts.iter().map(|p| p.amount).sum();
    assert_eq!(sum, odd.amount);
    assert_eq!(parts[0].amount, Decimal::from_str("2.02").unwrap());
}
