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
        let err = Pricing::default()
            .replace_base_prices(&mut tx, variant, &[base("USD", amount)])
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid_price", "{amount}");
    }
    let mut tx = shop.tx().await;
    Pricing::default()
        .replace_base_prices(&mut tx, variant, &[base("USD", "922337203685477.58")])
        .await
        .unwrap();
    let read = Pricing::default()
        .base_prices(&tx, &[variant])
        .await
        .unwrap();
    assert_eq!(read[&variant][0].amount, "922337203685477.58");
}

#[tokio::test]
async fn zero_decimal_prices_round_trip() {
    let shop = Shop::new("JPY").await;
    let variant = Uuid::now_v7();
    let mut tx = shop.tx().await;
    let err = Pricing::default()
        .replace_base_prices(&mut tx, variant, &[base("JPY", "100.5")])
        .await
        .unwrap_err();
    assert_eq!(err.code, "invalid_price");
    Pricing::default()
        .replace_base_prices(&mut tx, variant, &[base("JPY", "1500")])
        .await
        .unwrap();
    let read = Pricing::default()
        .base_prices(&tx, &[variant])
        .await
        .unwrap();
    assert_eq!(read[&variant][0].amount, "1500");
    Pricing::default()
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
        seller_id: None,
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
        let out = Pricing::default()
            .promotions(&mut tx, purchase)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        out
    }

    async fn apply(&self, owner: PurchaseRef, code: &str) -> Result<Uuid, &'static str> {
        let mut tx = self.tx().await;
        let id = Pricing::default()
            .apply_code(&mut tx, owner, code)
            .await
            .map_err(|e| e.code)?;
        tx.commit().await.unwrap();
        Ok(id)
    }

    async fn consume(&self, order: Uuid, promotions: &[Uuid]) -> Result<(), &'static str> {
        let mut tx = self.tx().await;
        Pricing::default()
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
    Pricing::default()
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
async fn free_shipping_skips_free_delivery() {
    let shop = Shop::new("USD").await;
    let p = shop
        .promotion(
            json!({"name": "Ship", "kind": "automatic", "actions": [{"kind": "free_shipping"}]}),
        )
        .await;
    let mut purchase = cart("USD", vec![line(Uuid::now_v7(), "10.00")]);
    let shipment = |cost: &str| FulfillmentView {
        id: Uuid::now_v7(),
        fulfillment_type: "shipping".into(),
        currency: "USD".into(),
        cost: cost.into(),
        selected_delivery_rate_id: None,
        delivery_rates: Vec::new(),
    };
    purchase.fulfillments.push(shipment("0.00"));
    assert!(shop.evaluate(&purchase).await.is_empty());
    let tx = shop.tx().await;
    assert!(
        !Pricing::default()
            .eligible(&tx, &purchase, p.id)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    let paid = shipment("4.00");
    let paid_id = paid.id;
    purchase.fulfillments.push(paid);
    let out = shop.evaluate(&purchase).await;
    assert_eq!(amounts(&out), ["4.00"]);
    assert_eq!(out[0].target, AdjustmentTarget::Fulfillment(paid_id));
    let tx = shop.tx().await;
    assert!(
        Pricing::default()
            .eligible(&tx, &purchase, p.id)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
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
        Pricing::default()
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
    Pricing::default()
        .copy_purchase(
            &mut tx,
            purchase.owner,
            PurchaseRef::Order(order),
            &Default::default(),
        )
        .await
        .unwrap();
    Pricing::default()
        .copy_purchase(
            &mut tx,
            purchase.owner,
            PurchaseRef::Order(order),
            &Default::default(),
        )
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
    Pricing::default()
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

impl Shop {
    async fn sql(&self, sql: &str) {
        let tx = self.tx().await;
        tx.conn().execute_unprepared(sql).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn variant(&self) -> Uuid {
        let product = self.product().await;
        let variant = Uuid::now_v7();
        self.sql(&format!(
            "INSERT INTO variants (id, store_id, product_id, sku, created_at, updated_at) \
             VALUES ({}, {}, {}, '{variant}', {n}, {n})",
            id(variant),
            id(self.ctx.store_id()),
            id(product),
            n = now()
        ))
        .await;
        variant
    }

    async fn price(&self, variant: Uuid) -> Option<ecom_pricing::Price> {
        let tx = self.tx().await;
        ecom_pricing::list_prices(
            &tx,
            &ports(),
            Some(variant),
            ecom_pricing::Paging {
                cursor: None,
                limit: 5,
            },
        )
        .await
        .unwrap()
        .data
        .pop()
    }

    async fn redemption(&self, order: Uuid) -> Vec<String> {
        let tx = self.tx().await;
        let backend = match test_dialect() {
            Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
            Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
        };
        tx.conn()
            .query_all_raw(sea_orm::Statement::from_string(
                backend,
                format!(
                    "SELECT status FROM promotion_redemptions WHERE store_id = {} AND order_id = {}",
                    id(self.ctx.store_id()),
                    id(order)
                ),
            ))
            .await
            .unwrap()
            .iter()
            .map(|r| r.try_get::<String>("", "status").unwrap())
            .collect()
    }

    async fn copy(&self, from: PurchaseRef, order: Uuid) -> Result<(), &'static str> {
        let mut tx = self.tx().await;
        Pricing::default()
            .copy_purchase(
                &mut tx,
                from,
                PurchaseRef::Order(order),
                &Default::default(),
            )
            .await
            .map_err(|e| e.code)?;
        tx.commit().await.unwrap();
        Ok(())
    }
}

fn row(variant_id: Uuid, price: &str, compare_at: Option<&str>) -> ecom_pricing::PriceRow {
    let money = |amount: &str| ecom_pricing::MoneyInput {
        amount: amount.into(),
        currency: None,
    };
    ecom_pricing::PriceRow {
        variant_id,
        price: Some(money(price)),
        compare_at_amount: compare_at.map(money),
        price_list_id: None,
        min_quantity: 1,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copy_purchase_reserves_usage_before_payment() {
    let shop = Shop::new("USD").await;
    let p = shop
        .promotion(json!({"name": "Once", "kind": "automatic", "usage_limit": 1, "actions": [percent("10")]}))
        .await;
    let a = cart("USD", vec![line(Uuid::now_v7(), "10.00")]);
    let b = cart("USD", vec![line(Uuid::now_v7(), "10.00")]);
    assert_eq!(shop.evaluate(&a).await.len(), 1);
    assert_eq!(shop.evaluate(&b).await.len(), 1);
    let (oa, ob) = (Uuid::now_v7(), Uuid::now_v7());
    let (ra, rb) = tokio::join!(shop.copy(a.owner, oa), shop.copy(b.owner, ob));
    assert_eq!(u8::from(ra.is_ok()) + u8::from(rb.is_ok()), 1);
    assert_eq!(ra.err().or(rb.err()), Some("promotion_limit_reached"));
    let (winner, won, loser, lost) = if ra.is_ok() {
        (a.owner, oa, b.owner, ob)
    } else {
        (b.owner, ob, a.owner, oa)
    };
    assert_eq!(shop.redemption(won).await, ["reserved"]);
    shop.copy(winner, won).await.unwrap();
    assert_eq!(shop.redemption(won).await, ["reserved"]);

    let mut tx = shop.tx().await;
    Pricing::default()
        .release_purchase(&mut tx, PurchaseRef::Order(won))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(shop.redemption(won).await.is_empty());

    shop.copy(loser, lost).await.unwrap();
    shop.consume(lost, &[p.id]).await.unwrap();
    shop.copy(loser, lost).await.unwrap();
    assert_eq!(shop.redemption(lost).await, ["consumed"]);
}

#[tokio::test]
async fn consume_drops_unused_reservations() {
    let shop = Shop::new("USD").await;
    shop.promotion(json!({"name": "Auto", "kind": "automatic", "actions": [percent("10")]}))
        .await;
    let purchase = cart("USD", vec![line(Uuid::now_v7(), "10.00")]);
    shop.evaluate(&purchase).await;
    let order = Uuid::now_v7();
    shop.copy(purchase.owner, order).await.unwrap();
    assert_eq!(shop.redemption(order).await, ["reserved"]);
    shop.consume(order, &[]).await.unwrap();
    assert!(shop.redemption(order).await.is_empty());
}

#[tokio::test]
async fn very_large_order_discount_splits_exactly() {
    let shop = Shop::new("USD").await;
    shop.promotion(json!({"name": "Half", "kind": "automatic", "actions": [percent("50")]}))
        .await;
    let big = "400000000000000.00";
    let out = shop
        .evaluate(&cart(
            "USD",
            vec![line(Uuid::now_v7(), big), line(Uuid::now_v7(), big)],
        ))
        .await;
    assert_eq!(amounts(&out), ["200000000000000.00", "200000000000000.00"]);
}

#[tokio::test]
async fn trailing_zeros_are_accepted() {
    let shop = Shop::new("JPY").await;
    let variant = shop.variant().await;
    let mut tx = shop.tx().await;
    Pricing::default()
        .replace_base_prices(&mut tx, variant, &[base("JPY", "1500.00")])
        .await
        .unwrap();
    ecom_pricing::bulk_upsert(
        &mut tx,
        &ports(),
        &[row(variant, "1200.0", Some("1500.00"))],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let price = shop.price(variant).await.unwrap();
    assert_eq!(price.price.amount.to_string(), "1200");
    assert_eq!(price.compare_at_amount.unwrap().amount.to_string(), "1500");
    let p = shop
        .promotion(json!({
            "name": "Yen", "kind": "automatic",
            "rules": [{"kind": "item_total", "config": {"amount_min": "1000.00"}}],
            "actions": [flat("100.00")],
        }))
        .await;
    assert_eq!(p.rules[0].config["amount_min"], "1000");
    assert_eq!(
        p.actions[0].calculator.as_ref().unwrap().config["amount"]["amount"],
        "100"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn editor_save_keeps_concurrent_compare_at() {
    let shop = Shop::new("USD").await;
    let variant = shop.variant().await;
    let mut tx = shop.tx().await;
    ecom_pricing::bulk_upsert(&mut tx, &ports(), &[row(variant, "10", Some("20"))])
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut bulk = shop.tx().await;
    ecom_pricing::bulk_upsert(&mut bulk, &ports(), &[row(variant, "10", Some("30"))])
        .await
        .unwrap();
    let (db, ctx) = (shop.db.clone(), shop.ctx.clone());
    let editor = tokio::spawn(async move {
        let mut tx = db.begin(&ctx).await.unwrap();
        if test_dialect() == Dialect::Sqlite {
            // SQLite writers take the lock before reading, as catalog writes do.
            tx.conn()
                .execute_unprepared("UPDATE variants SET sku = sku WHERE 0")
                .await
                .unwrap();
        }
        Pricing::default()
            .replace_base_prices(&mut tx, variant, &[base("USD", "12")])
            .await
            .unwrap();
        tx.commit().await.unwrap();
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    bulk.commit().await.unwrap();
    editor.await.unwrap();
    let price = shop.price(variant).await.unwrap();
    assert_eq!(price.price.amount.to_string(), "12");
    assert_eq!(price.compare_at_amount.unwrap().amount.to_string(), "30");
}

#[tokio::test]
async fn prices_of_deleted_variants_are_hidden() {
    let shop = Shop::new("USD").await;
    let ports = {
        let mut ports = ports();
        ports.pricing = std::sync::Arc::new(Pricing::default());
        ports
    };
    let (old, kept, gone) = (
        shop.variant().await,
        shop.variant().await,
        shop.variant().await,
    );
    let mut tx = shop.tx().await;
    let rows: Vec<_> = [old, kept, gone]
        .into_iter()
        .map(|v| row(v, "5", None))
        .collect();
    ecom_pricing::bulk_upsert(&mut tx, &ports, &rows)
        .await
        .unwrap();
    let product =
        ecom_kernel::ports::CatalogDomainPort::variants(&ecom_catalog::Catalog, &tx, &[gone])
            .await
            .unwrap()[&gone]
            .product_id;
    ecom_catalog::destroy_product(&mut tx, &ports, product)
        .await
        .unwrap();
    assert!(Pricing::default().base_prices(&tx, &[gone]).await.unwrap()[&gone].is_empty());
    tx.commit().await.unwrap();

    // Variants deleted before deletion cleared their prices, on both sides of the kept one.
    let newer = shop.variant().await;
    let mut tx = shop.tx().await;
    ecom_pricing::bulk_upsert(&mut tx, &ports, &[row(newer, "5", None)])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for v in [old, newer] {
        shop.sql(&format!(
            "UPDATE variants SET deleted_at = {} WHERE id = {}",
            now(),
            id(v)
        ))
        .await;
    }
    let tx = shop.tx().await;
    let page = ecom_pricing::list_prices(
        &tx,
        &ports,
        None,
        ecom_pricing::Paging {
            cursor: None,
            limit: 1,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        page.data.iter().map(|p| p.variant_id).collect::<Vec<_>>(),
        [kept]
    );
    assert_eq!(page.next_cursor, None);
}

#[tokio::test]
async fn bad_dates_and_codes_are_not_internal_errors() {
    let shop = Shop::new("USD").await;
    for date in ["0000-01-01T00:00:00Z", "0001-01-01T00:00:00+01:00"] {
        let mut tx = shop.tx().await;
        let err = ecom_pricing::create_promotion(
            &mut tx,
            &ports(),
            input(json!({"name": "A", "kind": "automatic", "starts_at": date})),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "validation_error", "{date}");
    }
    let mut tx = shop.tx().await;
    Pricing::default()
        .remove_code(&mut tx, PurchaseRef::Cart(Uuid::now_v7()), "a\0b")
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_carts_share_promotion_locks() {
    let shop = std::sync::Arc::new(Shop::new("USD").await);
    let auto = shop
        .promotion(json!({"name": "Auto", "kind": "automatic", "actions": [percent("10")]}))
        .await;
    let coupon = shop
        .promotion(json!({"name": "Code", "code": "CODE", "actions": [percent("20")]}))
        .await;

    if test_dialect() == Dialect::Postgres {
        // An open evaluation does not block another cart's evaluation.
        let mut held = shop.tx().await;
        Pricing::default()
            .promotions(&mut held, &cart("USD", vec![line(Uuid::now_v7(), "10.00")]))
            .await
            .unwrap();
        let other = cart("USD", vec![line(Uuid::now_v7(), "10.00")]);
        let out = tokio::time::timeout(std::time::Duration::from_secs(2), shop.evaluate(&other))
            .await
            .expect("evaluation waited on another cart");
        assert_eq!(out.len(), 1);
        held.commit().await.unwrap();
    }

    let mut tasks = Vec::new();
    for n in 0..8 {
        let shop = shop.clone();
        tasks.push(tokio::spawn(async move {
            let purchase = cart("USD", vec![line(Uuid::now_v7(), "10.00")]);
            let mut tx = shop.tx().await;
            Pricing::default()
                .apply_code(&mut tx, purchase.owner, "code")
                .await
                .unwrap();
            let out = Pricing::default()
                .promotions(&mut tx, &purchase)
                .await
                .unwrap();
            assert_eq!(out[0].promotion_id, coupon.id);
            tx.commit().await.unwrap();
            let order = Uuid::now_v7();
            shop.copy(purchase.owner, order).await.unwrap();
            if n % 2 == 0 {
                shop.consume(order, &[coupon.id, auto.id]).await.unwrap();
            } else {
                let mut tx = shop.tx().await;
                Pricing::default()
                    .release_purchase(&mut tx, PurchaseRef::Order(order))
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(shop.get(coupon.id).await.usage_count, 4);
    assert_eq!(shop.get(auto.id).await.usage_count, 4);
}

mod taxes {
    use super::*;
    use ecom_kernel::ports::dto::{TaxDestination, TaxQuote, TaxRequest, TaxTarget, TaxableItem};
    use ecom_pricing::{TaxCategoryInput, TaxRateInput};

    fn paging() -> ecom_pricing::Paging {
        ecom_pricing::Paging {
            cursor: None,
            limit: 50,
        }
    }

    impl Shop {
        async fn taxer(&self) -> std::sync::Arc<Pricing> {
            let plugins = ecom_test_support::fixture_plugins(&self.db).await;
            let pricing = std::sync::Arc::new(Pricing::new(self.db.clone(), plugins.clone()));
            let mut ports = Ports::unimplemented();
            ports.pricing = pricing.clone();
            ecom_kernel::Kernel::with_ports(self.db.clone(), plugins, ports);
            pricing
        }

        async fn rate(&self, value: Value) -> ecom_pricing::TaxRate {
            let mut tx = self.tx().await;
            let input: TaxRateInput = serde_json::from_value(value).unwrap();
            let rate = ecom_pricing::create_tax_rate(&mut tx, input).await.unwrap();
            tx.commit().await.unwrap();
            rate
        }

        async fn stored_taxes(&self, owner: PurchaseRef, quotes: &[TaxQuote]) -> Vec<String> {
            let mut tx = self.tx().await;
            Pricing::default()
                .store_taxes(&mut tx, owner, "USD", quotes)
                .await
                .unwrap();
            let PurchaseRef::Cart(cart) = owner else {
                unreachable!()
            };
            let rows = tx
                .conn()
                .query_all_raw(sea_orm::Statement::from_string(
                    tx.conn().get_database_backend(),
                    format!(
                        "SELECT CAST(amount AS TEXT) AS amount FROM tax_lines WHERE cart_id = {}",
                        id(cart)
                    ),
                ))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            rows.iter()
                .map(|r| {
                    let raw: String = r.try_get("", "amount").unwrap();
                    match test_dialect() {
                        Dialect::Postgres => raw,
                        Dialect::Sqlite => {
                            ecom_db::DbDecimal::<4>::from_sqlite_integer(raw.parse().unwrap())
                                .0
                                .to_string()
                        }
                    }
                })
                .collect()
        }
    }

    fn request(currency: &str, amount: &str) -> TaxRequest {
        TaxRequest {
            owner: PurchaseRef::Cart(Uuid::now_v7()),
            currency: currency.into(),
            destination: None,
            items: vec![TaxableItem {
                target: TaxTarget::Line(Uuid::now_v7()),
                product_id: None,
                sku: None,
                quantity: 1,
                amount: amount.into(),
                discount: "0".into(),
                tax_category_id: None,
            }],
        }
    }

    #[tokio::test]
    async fn exclusive_tax_line() {
        let shop = Shop::new("USD").await;
        let pricing = shop.taxer().await;
        let req = request("USD", "20.00");
        assert!(pricing.taxes(&shop.ctx, &req).await.unwrap().is_empty());

        let rate = shop
            .rate(json!({"name": "Sales", "rate": "0.1", "country_code": "us"}))
            .await;
        assert_eq!(rate.country_code.as_deref(), Some("US"));
        let quotes = pricing.taxes(&shop.ctx, &req).await.unwrap();
        assert_eq!(quotes.len(), 1);
        let q = &quotes[0];
        assert_eq!(
            (q.amount.as_str(), q.rate.as_str(), q.included),
            ("2.00", "0.1", false)
        );
        assert_eq!(q.country_code.as_deref(), Some("US"));
        assert_eq!(q.label, "Sales 10%");
        let mut tx = shop.tx().await;
        let hidden = serde_json::from_value(json!({"show_rate_in_label": false})).unwrap();
        ecom_pricing::update_tax_rate(&mut tx, rate.id, hidden)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            pricing.taxes(&shop.ctx, &req).await.unwrap()[0].label,
            "Sales"
        );
        assert_eq!(q.tax_rate_id, Some(rate.id));
        assert_eq!(shop.stored_taxes(req.owner, &quotes).await, ["2.0000"]);
        assert_eq!(shop.stored_taxes(req.owner, &quotes).await, ["2.0000"]);

        let mut abroad = request("USD", "20.00");
        abroad.destination = Some(TaxDestination {
            country_code: "CA".into(),
            ..Default::default()
        });
        assert!(pricing.taxes(&shop.ctx, &abroad).await.unwrap().is_empty());

        let mut discounted = request("USD", "20.00");
        discounted.items[0].discount = "5.00".into();
        assert_eq!(
            pricing.taxes(&shop.ctx, &discounted).await.unwrap()[0].amount,
            "1.50"
        );

        let us = TaxDestination {
            country_code: "US".into(),
            ..Default::default()
        };
        assert_eq!(
            pricing
                .tax_rates_for(&shop.ctx, &us, &[rate.tax_category_id])
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            pricing
                .tax_rates_for(&shop.other, &us, &[rate.tax_category_id])
                .await
                .unwrap()
                .is_empty()
        );
        assert!(pricing.taxes(&shop.other, &req).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn inclusive_tax_extracted() {
        let shop = Shop::new("USD").await;
        shop.sql("UPDATE markets SET tax_inclusive = TRUE").await;
        let pricing = shop.taxer().await;
        shop.rate(json!({"name": "VAT", "rate": "0.1"})).await;
        let quotes = pricing
            .taxes(&shop.ctx, &request("USD", "20.00"))
            .await
            .unwrap();
        let q = &quotes[0];
        assert!(q.included);
        assert_eq!(
            (q.amount.as_str(), q.pre_tax_amount.as_str()),
            ("1.82", "18.18")
        );
        let usd = ecom_types::CurrencyCode::parse("USD").unwrap();
        let money = |a: &str| ecom_types::Money::parse(a, usd).unwrap();
        let fold =
            ecom_types::fold_totals(money("20.00"), money("0"), &[], &[], &[], money(&q.amount))
                .unwrap();
        assert_eq!(fold.total, money("20.00"));
        assert_eq!(fold.included_tax, money("1.82"));
    }

    #[tokio::test]
    async fn zero_decimal_tax_and_category_rules() {
        let shop = Shop::new("JPY").await;
        let pricing = shop.taxer().await;
        let mut tx = shop.tx().await;
        let listed = ecom_pricing::list_tax_categories(&mut tx, paging())
            .await
            .unwrap();
        assert_eq!(listed.data.len(), 1);
        let default = listed.data[0].id;
        assert!(listed.data[0].is_default);
        let err = ecom_pricing::destroy_tax_category(&mut tx, &ports(), default)
            .await
            .unwrap_err();
        assert_eq!(err.code, "cannot_delete_default_tax_category");
        let reduced = ecom_pricing::create_tax_category(
            &mut tx,
            TaxCategoryInput {
                name: Some(" Reduced ".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(reduced.name, "Reduced");
        let err = ecom_pricing::create_tax_category(
            &mut tx,
            TaxCategoryInput {
                name: Some("reduced".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "name_taken");
        tx.commit().await.unwrap();

        let rate = shop
            .rate(json!({"name": "Food", "rate": "0.08", "tax_category_id": reduced.id}))
            .await;
        let variant = shop.variant().await;
        shop.sql(&format!(
            "UPDATE variants SET tax_category_id = {} WHERE id = {}",
            id(reduced.id),
            id(variant)
        ))
        .await;
        let tx = shop.tx().await;
        assert_eq!(
            ports()
                .catalog_domain
                .tax_categories(&tx, &[variant])
                .await
                .unwrap()[&variant],
            reduced.id
        );
        tx.commit().await.unwrap();

        let mut req = request("JPY", "1005");
        req.items[0].tax_category_id = Some(reduced.id);
        assert_eq!(
            pricing.taxes(&shop.ctx, &req).await.unwrap()[0].amount,
            "80"
        );

        let mut tx = shop.tx().await;
        ecom_pricing::destroy_tax_category(&mut tx, &ports(), reduced.id)
            .await
            .unwrap();
        assert_eq!(
            ecom_pricing::get_tax_rate(&tx, rate.id)
                .await
                .unwrap_err()
                .code,
            "not_found"
        );
        assert!(
            ports()
                .catalog_domain
                .tax_categories(&tx, &[variant])
                .await
                .unwrap()
                .is_empty()
        );
        tx.commit().await.unwrap();
        assert!(pricing.taxes(&shop.ctx, &req).await.unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_default_category_changes_keep_one_default() {
        let shop = std::sync::Arc::new(Shop::new("USD").await);
        let mut tasks = Vec::new();
        for n in 0..6 {
            let shop = shop.clone();
            tasks.push(tokio::spawn(async move {
                let mut tx = shop.tx().await;
                ecom_pricing::create_tax_category(
                    &mut tx,
                    TaxCategoryInput {
                        name: Some(format!("C{n}")),
                        is_default: Some(true),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                tx.commit().await.unwrap();
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        let mut tx = shop.tx().await;
        let listed = ecom_pricing::list_tax_categories(&mut tx, paging())
            .await
            .unwrap();
        assert_eq!(listed.data.len(), 7);
        assert_eq!(listed.data.iter().filter(|c| c.is_default).count(), 1);
    }
}
