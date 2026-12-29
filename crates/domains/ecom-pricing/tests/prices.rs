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
        Pricing
            .copy_purchase(&mut tx, from, PurchaseRef::Order(order))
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
        price: money(price),
        compare_at_amount: compare_at.map(money),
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
    Pricing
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
    Pricing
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
        Pricing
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
        ports.pricing = std::sync::Arc::new(Pricing);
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
    assert!(Pricing.base_prices(&tx, &[gone]).await.unwrap()[&gone].is_empty());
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
    Pricing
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
        Pricing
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
            Pricing
                .apply_code(&mut tx, purchase.owner, "code")
                .await
                .unwrap();
            let out = Pricing.promotions(&mut tx, &purchase).await.unwrap();
            assert_eq!(out[0].promotion_id, coupon.id);
            tx.commit().await.unwrap();
            let order = Uuid::now_v7();
            shop.copy(purchase.owner, order).await.unwrap();
            if n % 2 == 0 {
                shop.consume(order, &[coupon.id, auto.id]).await.unwrap();
            } else {
                let mut tx = shop.tx().await;
                Pricing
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
