use ecom_types::Money;

#[test]
fn money_json_amount_is_string() {
    let money = Money {
        amount: 12.50,
        currency: "USD".into(),
    };
    let value = serde_json::to_value(&money).expect("serialize money");
    assert!(
        value["amount"].is_string(),
        "JSON amount must be a decimal string, got {}",
        value["amount"]
    );
    assert_eq!(value["amount"], "12.50");
    assert_eq!(value["currency"], "USD");
}
