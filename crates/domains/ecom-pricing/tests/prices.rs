use ecom_db::Dialect;
use ecom_kernel::ports::dto::{
    AdjustmentTarget, BasePrice, FulfillmentView, LineBody, PromotionDiscount, PromotionPurchase,
    PurchaseRef,
};
use ecom_kernel::ports::{Ports, PricingPort};
use ecom_kernel::{Db, TenantContext, Tx};
use ecom_pricing::{Pricing, Promotion, PromotionInput};
use ecom_test_support::{TestDb, seed_two_stores, test_dialect};
use sea_orm::ConnectionTrait;
use serde_json::{Value, json};
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    db: Db,
    ctx: TenantContext,
    other: TenantContext,
}

fn id(id: Uuid) -> String {
    match test_dialect() {
        Dialect::Postgres => format!("'{id}'::uuid"),
        Dialect::Sqlite => format!("x'{}'", id.simple()),
    }
}

fn now() -> &'static str {
    match test_dialect() {
        Dialect::Postgres => "now()",
        Dialect::Sqlite => "datetime('now')",
    }
}

fn base(currency: &str, amount: &str) -> BasePrice {
    BasePrice {
        currency: currency.into(),
        amount: amount.into(),
    }
}

impl Shop {
    async fn new(currency: &str) -> Self {
        let test = TestDb::new().await;
        let stores = seed_two_stores(test.db()).await.unwrap();
        let shop = Self {
            db: Db::new(test.db().clone()),
            _db: test,
            ctx: TenantContext::new(stores.store_a, "test"),
            other: TenantContext::new(stores.store_b, "test"),
        };
        for ctx in [&shop.ctx, &shop.other] {
            let tx = shop.db.begin(ctx).await.unwrap();
            tx.conn()
                .execute_unprepared(&format!(
                    "INSERT INTO markets (id, store_id, name, currency, default_locale, default_country_code, is_default, created_at, updated_at) \
                     VALUES ({}, {}, 'Home', '{currency}', 'en', 'US', TRUE, {n}, {n})",
                    id(Uuid::now_v7()),
                    id(ctx.store_id()),
                    n = now()
                ))
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        shop
    }

    async fn tx(&self) -> Tx {
        self.db.begin(&self.ctx).await.unwrap()
    }
}

#[tokio::test]
async fn huge_price_is_invalid_price() {
    let shop = Shop::new("USD").await;
    let variant = Uuid::now_v7();
    for amount in [
        "100000000000000000000",
        "1e20",
        "922337203685477.59",
        "999999999999999999999999999999999",
        "-1",
        "1.001",
    ] {
        let mut tx = shop.tx().await;
        let err = Pricing
            .replace_base_prices(&mut tx, variant, &[base("USD", amount)])
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid_price", "{amount}");
    }
    let mut tx = shop.tx().await;
    Pricing
        .replace_base_prices(&mut tx, variant, &[base("USD", "922337203685477.58")])
        .await
        .unwrap();
    let read = Pricing.base_prices(&tx, &[variant]).await.unwrap();
    assert_eq!(read[&variant][0].amount, "922337203685477.58");
}

#[tokio::test]
async fn zero_decimal_prices_round_trip() {
    let shop = Shop::new("JPY").await;
    let variant = Uuid::now_v7();
    let mut tx = shop.tx().await;
    let err = Pricing
        .replace_base_prices(&mut tx, variant, &[base("JPY", "100.5")])
        .await
        .unwrap_err();
    assert_eq!(err.code, "invalid_price");
    Pricing
        .replace_base_prices(&mut tx, variant, &[base("JPY", "1500")])
        .await
        .unwrap();
    let read = Pricing.base_prices(&tx, &[variant]).await.unwrap();
    assert_eq!(read[&variant][0].amount, "1500");
    Pricing
        .replace_base_prices(&mut tx, variant, &read[&variant])
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

fn ports() -> Ports {
    let mut ports = Ports::unimplemented();
    ports.catalog_domain = std::sync::Arc::new(ecom_catalog::Catalog);
    ports
}

fn input(value: Value) -> PromotionInput {
    serde_json::from_value(value).unwrap()
}

fn percent(value: &str) -> Value {
    json!({"kind": "order_discount", "calculator": {"kind": "flat_percent_item_total", "config": {"percent": value}}})
}

fn flat(value: &str) -> Value {
    json!({"kind": "order_discount", "calculator": {"kind": "flat_rate", "config": {"amount": {"amount": value}}}})
}

fn line(product_id: Uuid, amount: &str) -> LineBody {
    LineBody {
        id: Uuid::now_v7(),
        variant_id: Uuid::now_v7(),
        product_id,
        quantity: 1,
        price: amount.into(),
        amount: amount.into(),
        name: "Tee".into(),
        sku: None,
        options_text: String::new(),
    }
}

fn cart(currency: &str, lines: Vec<LineBody>) -> PromotionPurchase {
    PromotionPurchase {
        owner: PurchaseRef::Cart(Uuid::now_v7()),
        currency: currency.into(),
        lines,
        fulfillments: Vec::new(),
    }
}

fn amounts(discounts: &[PromotionDiscount]) -> Vec<&str> {
    discounts.iter().map(|d| d.amount.as_str()).collect()
}

impl Shop {
    async fn promotion(&self, value: Value) -> Promotion {
        let mut tx = self.tx().await;
        let p = ecom_pricing::create_promotion(&mut tx, &ports(), input(value))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        p
    }

    async fn evaluate(&self, purchase: &PromotionPurchase) -> Vec<PromotionDiscount> {
        let mut tx = self.tx().await;
        let out = Pricing.promotions(&mut tx, purchase).await.unwrap();
        tx.commit().await.unwrap();
        out
    }

    async fn apply(&self, owner: PurchaseRef, code: &str) -> Result<Uuid, &'static str> {
        let mut tx = self.tx().await;
        let id = Pricing
            .apply_code(&mut tx, owner, code)
            .await
            .map_err(|e| e.code)?;
        tx.commit().await.unwrap();
        Ok(id)
    }

    async fn consume(&self, order: Uuid, promotions: &[Uuid]) -> Result<(), &'static str> {
        let mut tx = self.tx().await;
        Pricing
            .consume(&mut tx, order, promotions)
            .await
            .map_err(|e| e.code)?;
        tx.commit().await.unwrap();
        Ok(())
    }

    async fn get(&self, id: Uuid) -> Promotion {
        let tx = self.tx().await;
        ecom_pricing::get_promotion(&tx, id).await.unwrap()
    }

    async fn product(&self) -> Uuid {
        let product = Uuid::now_v7();
        let tx = self.tx().await;
        tx.conn()
            .execute_unprepared(&format!(
                "INSERT INTO products (id, store_id, name, slug, status, created_at, updated_at) \
                 VALUES ({}, {}, 'Tee', '{product}', 'active', {n}, {n})",
                id(product),
                id(self.ctx.store_id()),
                n = now()
            ))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        product
    }
}

#[tokio::test]
async fn automatic_percent_discount() {
    let shop = Shop::new("USD").await;
    let p = shop
        .promotion(json!({"name": "Ten off", "kind": "automatic", "actions": [percent("10")]}))
        .await;
    let purchase = cart(
        "USD",
        vec![line(Uuid::now_v7(), "30.00"), line(Uuid::now_v7(), "20.00")],
    );
    let out = shop.evaluate(&purchase).await;
    assert_eq!(amounts(&out), ["3.00", "2.00"]);
    assert_eq!(out[0].promotion_id, p.id);
    assert_eq!(out[0].label, "Promotion (Ten off)");
    assert_eq!(out[0].value_type.as_deref(), Some("percent"));
    assert_eq!(shop.evaluate(&purchase).await, out);
}

#[tokio::test]
async fn coupon_applies_only_with_code() {
    let shop = Shop::new("USD").await;
    let p = shop
        .promotion(json!({"name": "Five", "kind": "coupon_code", "code": " SAVE5 ", "actions": [flat("5.00")]}))
        .await;
    assert_eq!(p.code.as_deref(), Some("save5"));
    let purchase = cart("USD", vec![line(Uuid::now_v7(), "20.00")]);
    assert!(shop.evaluate(&purchase).await.is_empty());
    assert_eq!(
        shop.apply(purchase.owner, "nope").await,
        Err("coupon_code_not_found")
    );
    assert_eq!(shop.apply(purchase.owner, "SAVE5").await, Ok(p.id));
    let out = shop.evaluate(&purchase).await;
    assert_eq!(amounts(&out), ["5.00"]);
    assert_eq!(out[0].code.as_deref(), Some("save5"));
    let mut tx = shop.tx().await;
    Pricing
        .remove_code(&mut tx, purchase.owner, "save5")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(shop.evaluate(&purchase).await.is_empty());
}

#[tokio::test]
async fn item_total_minimum_blocks_discount() {
    let shop = Shop::new("USD").await;
    shop.promotion(json!({
        "name": "Big", "kind": "automatic",
        "rules": [{"kind": "item_total", "config": {"amount_min": "50.00", "operator_min": "gte"}}],
        "actions": [percent("10")],
    }))
    .await;
    assert!(
        shop.evaluate(&cart("USD", vec![line(Uuid::now_v7(), "49.99")]))
            .await
            .is_empty()
    );
    assert_eq!(
        amounts(
            &shop
                .evaluate(&cart("USD", vec![line(Uuid::now_v7(), "50.00")]))
                .await
        ),
        ["5.00"]
    );
}

#[tokio::test]
async fn product_rule_line_discount_and_free_shipping() {
    let shop = Shop::new("USD").await;
    let target = shop.product().await;
    shop.promotion(json!({
        "name": "Tee deal", "kind": "automatic",
        "rules": [
            {"kind": "currency", "config": {"currency": "usd"}},
            {"kind": "product", "config": {"match_policy": "any"}, "product_ids": [target]},
        ],
        "actions": [
            {"kind": "line_item_discount", "calculator": {"kind": "percent_on_line_item", "config": {"percent": "25"}}},
            {"kind": "free_shipping"},
        ],
    }))
    .await;
    let tee = line(target, "40.00");
    let tee_id = tee.id;
    let mut purchase = cart("USD", vec![tee, line(Uuid::now_v7(), "10.00")]);
    let shipment = Uuid::now_v7();
    purchase.fulfillments.push(FulfillmentView {
        id: shipment,
        fulfillment_type: "shipping".into(),
        currency: "USD".into(),
        cost: "7.00".into(),
        selected_delivery_rate_id: None,
        delivery_rates: Vec::new(),
    });
    let out = shop.evaluate(&purchase).await;
    assert_eq!(amounts(&out), ["10.00", "7.00"]);
    assert_eq!(out[0].target, AdjustmentTarget::Line(tee_id));
    assert_eq!(out[1].target, AdjustmentTarget::Fulfillment(shipment));
    purchase.currency = "EUR".into();
    assert!(shop.evaluate(&purchase).await.is_empty());

    let mut tx = shop.tx().await;
    let err = ecom_pricing::create_promotion(
        &mut tx,
        &ports(),
        input(json!({"name": "X", "kind": "automatic", "rules": [{"kind": "product", "product_ids": [Uuid::now_v7()]}]})),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "validation_error");
}

#[tokio::test]
async fn discounts_round_to_currency_decimals_and_clamp() {
    let shop = Shop::new("JPY").await;
    shop.promotion(json!({"name": "Yen", "kind": "automatic", "actions": [percent("15")]}))
        .await;
    let out = shop
        .evaluate(&cart(
            "JPY",
            vec![line(Uuid::now_v7(), "101"), line(Uuid::now_v7(), "202")],
        ))
        .await;
    assert_eq!(amounts(&out), ["15", "30"]);
    shop.promotion(json!({"name": "All", "kind": "automatic", "actions": [flat("100000")]}))
        .await;
    let out = shop
        .evaluate(&cart("JPY", vec![line(Uuid::now_v7(), "300")]))
        .await;
    assert_eq!(amounts(&out), ["300"]);
}

#[tokio::test]
async fn promotions_stay_in_their_store() {
    let shop = Shop::new("USD").await;
    let p = shop
        .promotion(json!({"name": "Mine", "code": "MINE", "actions": [percent("10")]}))
        .await;
    let mut tx = shop.db.begin(&shop.other).await.unwrap();
    assert_eq!(
        ecom_pricing::get_promotion(&tx, p.id)
            .await
            .unwrap_err()
            .code,
        "not_found"
    );
    let page = ecom_pricing::list_promotions(
        &tx,
        "",
        ecom_pricing::Paging {
            cursor: None,
            limit: 10,
        },
    )
    .await
    .unwrap();
    assert!(page.data.is_empty());
    let owner = PurchaseRef::Cart(Uuid::now_v7());
    assert_eq!(
        Pricing
            .apply_code(&mut tx, owner, "mine")
            .await
            .unwrap_err()
            .code,
        "coupon_code_not_found"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn promotion_usage_limit_once() {
    let shop = Shop::new("USD").await;
    let p = shop
        .promotion(
            json!({"name": "Once", "code": "ONCE", "usage_limit": 1, "actions": [percent("10")]}),
        )
        .await;
    let ids = [p.id];
    let (a, b) = tokio::join!(
        shop.consume(Uuid::now_v7(), &ids),
        shop.consume(Uuid::now_v7(), &ids)
    );
    assert_eq!(u8::from(a.is_ok()) + u8::from(b.is_ok()), 1);
    assert_eq!(a.err().or(b.err()), Some("promotion_limit_reached"));
    assert_eq!(shop.get(p.id).await.usage_count, 1);
    assert_eq!(
        shop.apply(PurchaseRef::Cart(Uuid::now_v7()), "once").await,
        Err("coupon_code_max_usage")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn promotion_redeem_replay() {
    let shop = Shop::new("USD").await;
    let p = shop
        .promotion(json!({"name": "Replay", "code": "AGAIN", "usage_limit": 1, "actions": [percent("10")]}))
        .await;
    let purchase = cart("USD", vec![line(Uuid::now_v7(), "10.00")]);
    let (a, b) = tokio::join!(
        shop.apply(purchase.owner, "again"),
        shop.apply(purchase.owner, "AGAIN")
    );
    assert_eq!((a, b), (Ok(p.id), Ok(p.id)));
    assert_eq!(amounts(&shop.evaluate(&purchase).await), ["1.00"]);

    let order = Uuid::now_v7();
    let mut tx = shop.tx().await;
    Pricing
        .copy_purchase(&mut tx, purchase.owner, PurchaseRef::Order(order))
        .await
        .unwrap();
    Pricing
        .copy_purchase(&mut tx, purchase.owner, PurchaseRef::Order(order))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let ids = [p.id, p.id];
    let (a, b) = tokio::join!(shop.consume(order, &ids), shop.consume(order, &ids));
    assert_eq!((a, b), (Ok(()), Ok(())));
    shop.consume(order, &ids).await.unwrap();
    assert_eq!(shop.get(p.id).await.usage_count, 1);

    let placed = PromotionPurchase {
        owner: PurchaseRef::Order(order),
        ..purchase
    };
    assert_eq!(amounts(&shop.evaluate(&placed).await), ["1.00"]);

    let mut tx = shop.tx().await;
    Pricing
        .release_purchase(&mut tx, placed.owner)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let after = shop.get(p.id).await;
    assert_eq!(after.usage_count, 0);
    assert!(after.can_be_deleted);
}

#[tokio::test]
async fn promotion_window_and_validation() {
    let shop = Shop::new("USD").await;
    let p = shop
        .promotion(json!({
            "name": "Later", "code": "LATER", "starts_at": "2999-01-01T02:00:00+02:00", "actions": [percent("10")],
        }))
        .await;
    assert_eq!(p.state, "scheduled");
    assert_eq!(p.starts_at, "2999-01-01T00:00:00.000Z");
    assert_eq!(
        shop.apply(PurchaseRef::Cart(Uuid::now_v7()), "later").await,
        Err("coupon_code_expired")
    );
    for (value, code) in [
        (json!({"name": "A", "code": "later"}), "code_taken"),
        (json!({"name": "A"}), "validation_error"),
        (
            json!({"name": "A", "kind": "automatic", "code": "x"}),
            "validation_error",
        ),
        (
            json!({"name": "A", "kind": "automatic", "actions": [percent("101")]}),
            "validation_error",
        ),
        (
            json!({"name": "A", "kind": "automatic", "actions": [percent("0")]}),
            "validation_error",
        ),
        (
            json!({"name": "A", "kind": "automatic", "actions": [{"kind": "gift_items"}]}),
            "unknown_kind",
        ),
        (
            json!({"name": "A", "kind": "automatic", "actions": [{"kind": "line_item_discount", "calculator": {"kind": "flat_percent_item_total", "config": {"percent": "5"}}}]}),
            "calculator_not_allowed",
        ),
        (
            json!({"name": "A", "kind": "automatic", "starts_at": "2030-01-02T00:00:00Z", "expires_at": "2030-01-01T00:00:00Z"}),
            "validation_error",
        ),
    ] {
        let mut tx = shop.tx().await;
        let err = ecom_pricing::create_promotion(&mut tx, &ports(), input(value.clone()))
            .await
            .unwrap_err();
        assert_eq!(err.code, code, "{value}");
    }
}
