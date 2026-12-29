use ecom_db::Dialect;
use ecom_kernel::ports::PricingPort;
use ecom_kernel::ports::dto::BasePrice;
use ecom_kernel::{Db, TenantContext, Tx};
use ecom_pricing::Pricing;
use ecom_test_support::{TestDb, seed_two_stores, test_dialect};
use sea_orm::ConnectionTrait;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    db: Db,
    ctx: TenantContext,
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
        };
        for ctx in [&shop.ctx] {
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
