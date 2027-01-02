use std::sync::{Arc, Mutex};

use ecom_fulfillment::{CalculatorInput, Fulfillment, MethodInput, ZoneInput};
use ecom_kernel::ports::FulfillmentPort;
use ecom_kernel::ports::dto::PurchaseView;
use ecom_kernel::{
    Db, EmptyPluginHost, PluginHost, PluginInvokeError, PluginSnapshot, Plugins, ProviderCall,
    ProviderInfo, TenantContext, Tx,
};
use ecom_test_support::{TestDb, seed_two_stores};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, Value};
use uuid::Uuid;

struct Fixture {
    _db: TestDb,
    db: Db,
    a: TenantContext,
    b: TenantContext,
}

async fn fixture() -> Fixture {
    let test_db = TestDb::new().await;
    let stores = seed_two_stores(test_db.db()).await.expect("stores");
    Fixture {
        db: Db::new(test_db.db().clone()),
        _db: test_db,
        a: TenantContext::new(stores.store_a, "test"),
        b: TenantContext::new(stores.store_b, "test"),
    }
}

fn offline(f: &Fixture) -> Fulfillment {
    Fulfillment::new(
        f.db.clone(),
        Arc::new(Plugins::new(Arc::new(EmptyPluginHost))),
    )
}

/// Runs SQL whose `$n` binds are ids.
async fn run(tx: &Tx, sql: &str, ids: &[Uuid]) {
    let mut text = sql.to_string();
    let (backend, values): (_, Vec<Value>) = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            for n in (1..=ids.len()).rev() {
                text = text.replace(&format!("${n}"), &format!("${n}::uuid"));
            }
            (
                DatabaseBackend::Postgres,
                ids.iter().map(|id| id.to_string().into()).collect(),
            )
        }
        ecom_db::Dialect::Sqlite => {
            text = text
                .replace('$', "?")
                .replace("now()", "datetime('now')")
                .replace("BYTES", "X'aa'")
                .replace("PRICE", "100000");
            (
                DatabaseBackend::Sqlite,
                ids.iter().map(|id| id.as_bytes().to_vec().into()).collect(),
            )
        }
    };
    let text = text
        .replace("BYTES", "decode('aa', 'hex')")
        .replace("PRICE", "10");
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(backend, text, values))
        .await
        .expect(sql);
}

async fn cart(f: &Fixture, ctx: &TenantContext, country: &str, quantity: i32) -> PurchaseView {
    let tx = f.db.begin(ctx).await.unwrap();
    let (store, cart, address) = (ctx.store_id(), Uuid::now_v7(), Uuid::now_v7());
    run(
        &tx,
        &format!(
            "INSERT INTO addresses (id, store_id, owner_type, city, country_code, created_at, updated_at) \
             VALUES ($1, $2, 'none', 'Austin', '{country}', now(), now())"
        ),
        &[address, store],
    )
    .await;
    run(
        &tx,
        "INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, currency, ship_address_id, created_at, updated_at) \
         VALUES ($1, $2, $1, $1, BYTES, 'USD', $3, now(), now())",
        &[cart, store, address],
    )
    .await;
    run(
        &tx,
        &format!(
            "INSERT INTO line_items (id, store_id, cart_id, variant_id, product_id, quantity, currency, price, name, match_key, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $4, {quantity}, 'USD', PRICE, 'Tee', BYTES, now(), now())"
        ),
        &[Uuid::now_v7(), store, cart, Uuid::now_v7()],
    )
    .await;
    tx.commit().await.unwrap();
    PurchaseView {
        id: cart,
        currency: "USD".into(),
        email: None,
        company_id: None,
        lines: Vec::new(),
    }
}

async fn zone(f: &Fixture, name: &str, countries: &[&str]) -> Uuid {
    let mut tx = f.db.begin(&f.a).await.unwrap();
    let zone = ecom_fulfillment::create_zone(
        &mut tx,
        ZoneInput {
            name: Some(name.into()),
            members: Some(countries.iter().map(|c| c.to_string()).collect()),
        },
    )
    .await
    .expect("zone");
    tx.commit().await.unwrap();
    zone.id
}

async fn method(f: &Fixture, name: &str, zone: Option<Uuid>, kind: &str, amount: &str) -> Uuid {
    let mut tx = f.db.begin(&f.a).await.unwrap();
    let method = ecom_fulfillment::create_method(
        &mut tx,
        MethodInput {
            name: Some(name.into()),
            delivery_zone_id: Some(zone),
            calculator: Some(CalculatorInput {
                kind: kind.into(),
                amount: amount.into(),
                currency: None,
            }),
            ..MethodInput::default()
        },
    )
    .await
    .expect("method");
    tx.commit().await.unwrap();
    method.id
}

#[tokio::test]
async fn quote_matches_zone() {
    let f = fixture().await;
    let us = zone(&f, "Domestic", &[" us "]).await;
    let flat = method(&f, "Flat", Some(us), "flat_rate", "5.00").await;
    let each = method(&f, "Each", Some(us), "per_item", "3.00").await;
    let fulfillment = offline(&f);

    let purchase = cart(&f, &f.a, "US", 2).await;
    let plan = fulfillment.quote(&f.a, &purchase).await.unwrap();
    let rates = &plan.parcels[0].rates;
    assert_eq!(rates.len(), 2);
    assert_eq!(
        (rates[0].delivery_method_id, rates[0].cost.as_str()),
        (flat, "5.00")
    );
    assert_eq!(
        (rates[1].delivery_method_id, rates[1].cost.as_str()),
        (each, "6.00")
    );

    let mut tx = f.db.begin(&f.a).await.unwrap();
    assert!(fulfillment.is_stale(&tx, purchase.id).await.unwrap());
    let chosen = fulfillment
        .plan(&mut tx, purchase.id, &plan, Some(each))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chosen.cost, "6.00");
    assert!(!fulfillment.is_stale(&tx, purchase.id).await.unwrap());
    assert!(
        fulfillment
            .requirements(&tx, purchase.id)
            .await
            .unwrap()
            .is_empty()
    );
    let views = fulfillment.fulfillments(&tx, purchase.id).await.unwrap();
    assert_eq!(views[0].selected_delivery_rate_id, Some(chosen.id));
    let other = views[0].delivery_rates[0].id;
    let picked = fulfillment
        .select_rate(&mut tx, purchase.id, views[0].id, other)
        .await
        .unwrap();
    assert_eq!(picked.delivery_method_id, flat);
    let err = fulfillment
        .select_rate(&mut tx, purchase.id, views[0].id, Uuid::now_v7())
        .await
        .unwrap_err();
    assert_eq!(err.code, "rate_not_on_fulfillment");
    assert_eq!(
        fulfillment.stock_lines(&tx, purchase.id).await.unwrap()[0].quantity,
        2
    );

    let order = Uuid::now_v7();
    run(
        &tx,
        "INSERT INTO orders (id, store_id, channel_id, market_id, token_hash, currency, number, cart_id, created_at, updated_at) \
         VALUES ($1, $2, $1, $1, BYTES, 'USD', 'R1', $3, now(), now())",
        &[order, f.a.store_id(), purchase.id],
    )
    .await;
    fulfillment.finalize(&mut tx, order).await.unwrap();
    fulfillment.finalize(&mut tx, order).await.unwrap();
    assert_eq!(
        fulfillment.fulfillments(&tx, order).await.unwrap()[0].selected_delivery_rate_id,
        Some(other)
    );
    assert!(
        fulfillment
            .fulfillments(&tx, purchase.id)
            .await
            .unwrap()
            .is_empty()
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn unmatched_country_has_no_methods() {
    let f = fixture().await;
    let us = zone(&f, "Domestic", &["US"]).await;
    let flat = method(&f, "Flat", Some(us), "flat_rate", "5.00").await;
    let fulfillment = offline(&f);
    let purchase = cart(&f, &f.a, "CA", 1).await;
    let plan = fulfillment.quote(&f.a, &purchase).await.unwrap();
    assert!(plan.parcels.is_empty());
    assert_eq!(plan.undeliverable.len(), 1);
    let mut tx = f.db.begin(&f.a).await.unwrap();
    assert_eq!(
        fulfillment
            .require_method(&tx, purchase.id, flat)
            .await
            .unwrap_err()
            .code,
        "delivery_unavailable"
    );
    assert!(
        fulfillment
            .plan(&mut tx, purchase.id, &plan, Some(flat))
            .await
            .unwrap()
            .is_none()
    );
    assert!(!fulfillment.is_stale(&tx, purchase.id).await.unwrap());
    assert_eq!(
        fulfillment.requirements(&tx, purchase.id).await.unwrap()[0].code,
        "delivery_unavailable"
    );

    ecom_fulfillment::update_zone(
        &mut tx,
        us,
        ZoneInput {
            name: None,
            members: Some(vec!["CA".into()]),
        },
    )
    .await
    .unwrap();
    assert!(fulfillment.is_stale(&tx, purchase.id).await.unwrap());
    let err = fulfillment
        .plan(&mut tx, purchase.id, &plan, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, "stale_object");
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn other_store_cannot_read_zones() {
    let f = fixture().await;
    let us = zone(&f, "Domestic", &["US"]).await;
    let flat = method(&f, "Flat", Some(us), "flat_rate", "5.00").await;
    let mut tx = f.db.begin(&f.b).await.unwrap();
    assert!(ecom_fulfillment::zones(&tx).await.unwrap().is_empty());
    assert_eq!(
        ecom_fulfillment::zone(&tx, us).await.unwrap_err().code,
        "not_found"
    );
    assert_eq!(
        ecom_fulfillment::method(&tx, flat).await.unwrap_err().code,
        "not_found"
    );
    let err = ecom_fulfillment::create_method(
        &mut tx,
        MethodInput {
            name: Some("Borrowed".into()),
            delivery_zone_id: Some(Some(us)),
            calculator: Some(CalculatorInput {
                kind: "flat_rate".into(),
                amount: "1".into(),
                currency: None,
            }),
            ..MethodInput::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.field, Some("delivery_zone_id"));
    tx.rollback().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn profiles_seed_once_under_concurrency() {
    let f = fixture().await;
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let (db, ctx) = (f.db.clone(), f.a.clone());
        tasks.push(tokio::spawn(async move {
            let mut tx = db.begin(&ctx).await.unwrap();
            let profiles = ecom_fulfillment::profiles(&mut tx).await.unwrap();
            tx.commit().await.unwrap();
            profiles.into_iter().map(|p| p.id).collect::<Vec<_>>()
        }));
    }
    let mut seen = Vec::new();
    for task in tasks {
        seen.push(task.await.unwrap());
    }
    assert!(seen.iter().all(|ids| ids.len() == 2 && *ids == seen[0]));
    let tx = f.db.begin_read(&f.a).await.unwrap();
    let methods = ecom_fulfillment::methods(&tx).await.unwrap();
    assert_eq!(methods.len(), 1);
    assert_eq!(methods[0].fulfillment_type, "digital");
    assert!(
        ecom_fulfillment::storefront_methods(&tx, None)
            .await
            .unwrap()
            .is_empty()
    );
    tx.commit().await.unwrap();
}

/// Records provider calls on their way to the real host.
struct Recorder {
    inner: Arc<Plugins>,
    calls: Mutex<Vec<ProviderCall>>,
}

#[async_trait::async_trait]
impl PluginHost for Recorder {
    fn snapshot(&self) -> PluginSnapshot {
        self.inner.snapshot()
    }
    async fn invoke_provider(
        &self,
        tenant: &TenantContext,
        call: ProviderCall,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        self.calls.lock().unwrap().push(call.clone());
        let mut answer = self.inner.invoke_provider(tenant, call).await?;
        // A changed answer proves the quote came from the guest.
        let cost = &mut answer[0][0]["cost"];
        cost["amount"] = if cost["currency"] == "JPY" {
            "725"
        } else {
            "7.25"
        }
        .into();
        Ok(answer)
    }
    async fn provider_info(&self, contract: &str, provider: &str) -> Option<ProviderInfo> {
        self.inner.provider_info(contract, provider).await
    }
}

#[tokio::test]
async fn shipping_guest_quotes_flat_rate() {
    let f = fixture().await;
    let us = zone(&f, "Domestic", &["US"]).await;
    method(&f, "Flat", Some(us), "flat_rate", "5.00").await;
    let plugins = ecom_test_support::fixture_plugins(&f.db).await;
    let info = plugins
        .provider_info("delivery_rate", "internal")
        .await
        .expect("shipping provider");
    assert_eq!(info.plugin_id, "ecom.shipping");

    let purchase = cart(&f, &f.a, "US", 1).await;
    let plan = Fulfillment::new(f.db.clone(), plugins.clone())
        .quote(&f.a, &purchase)
        .await
        .unwrap();
    assert_eq!(plan.parcels[0].rates[0].cost, "5.00");

    let recorder = Arc::new(Recorder {
        inner: plugins,
        calls: Mutex::default(),
    });
    let recorded = Fulfillment::new(f.db.clone(), Arc::new(Plugins::new(recorder.clone())));
    let plan = recorded.quote(&f.a, &purchase).await.unwrap();
    assert_eq!(plan.parcels[0].rates[0].cost, "7.25");
    let calls = recorder.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].contract, "delivery_rate");
    assert_eq!(calls[0].payload[0]["calculator_amount"]["amount"], "5.00");
}

#[tokio::test]
async fn shipping_guest_quotes_currencies_without_decimals() {
    let f = fixture().await;
    let tx = f.db.begin(&f.a).await.unwrap();
    run(
        &tx,
        "INSERT INTO markets (id, store_id, name, currency, default_locale, default_country_code, is_default, created_at, updated_at) \
         VALUES ($1, $2, 'Japan', 'JPY', 'ja', 'JP', TRUE, now(), now())",
        &[Uuid::now_v7(), f.a.store_id()],
    )
    .await;
    tx.commit().await.unwrap();
    method(&f, "Flat", None, "flat_rate", "500").await;
    let mut purchase = cart(&f, &f.a, "JP", 1).await;
    let tx = f.db.begin(&f.a).await.unwrap();
    run(
        &tx,
        "UPDATE carts SET currency = 'JPY' WHERE store_id = $1",
        &[f.a.store_id()],
    )
    .await;
    tx.commit().await.unwrap();
    purchase.currency = "JPY".into();

    let plugins = ecom_test_support::fixture_plugins(&f.db).await;
    let recorder = Arc::new(Recorder {
        inner: plugins,
        calls: Mutex::default(),
    });
    let recorded = Fulfillment::new(f.db.clone(), Arc::new(Plugins::new(recorder.clone())));
    let plan = recorded.quote(&f.a, &purchase).await.unwrap();
    assert_eq!(plan.parcels[0].rates[0].cost, "725.00");
    let calls = recorder.calls.lock().unwrap();
    assert_eq!(calls[0].payload[0]["calculator_amount"]["amount"], "500");
}

#[path = "delivery/fulfill.rs"]
mod fulfill;
#[path = "delivery/returns.rs"]
mod returns;
