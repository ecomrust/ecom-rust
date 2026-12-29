use std::sync::Arc;
use std::time::Duration;

use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::{Db, Kernel, TenantContext};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, Statement};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    kernel_db: Db,
    store_id: Uuid,
    token: String,
    publishable: String,
    app: axum::Router,
}

async fn shop(email: &str, store: &str) -> Shop {
    build_shop(email, store, None).await
}

/// A scripted provider: declines while `decline` is set and records what it saw.
struct FakeProvider {
    db: Db,
    ctx: TenantContext,
    decline: std::sync::atomic::AtomicBool,
    calls: std::sync::Mutex<Vec<serde_json::Value>>,
    claimed: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl ecom_kernel::plugins::PluginHost for FakeProvider {
    fn snapshot(&self) -> ecom_kernel::PluginSnapshot {
        ecom_kernel::PluginSnapshot::default()
    }

    async fn invoke_payment_provider(
        &self,
        _provider: &str,
        _operation: &str,
        input: &str,
    ) -> Result<String, ecom_kernel::PluginInvokeError> {
        use std::sync::atomic::Ordering;
        self.calls
            .lock()
            .expect("lock")
            .push(serde_json::from_str(input).expect("input"));
        let tx = tokio::time::timeout(Duration::from_secs(5), self.db.begin(&self.ctx))
            .await
            .expect("complete holds no connection during the provider call")
            .expect("begin");
        let row = tx
            .conn()
            .query_one_raw(sql_for(
                &tx,
                "SELECT id FROM payments WHERE store_id = $1::uuid AND status = 'processing' AND order_id IS NOT NULL",
                "SELECT id FROM payments WHERE store_id = ? AND status = 'processing' AND order_id IS NOT NULL",
            ))
            .await
            .expect("claim");
        tx.commit().await.expect("commit");
        self.claimed.store(row.is_some(), Ordering::SeqCst);
        if self.decline.load(Ordering::SeqCst) {
            Ok(r#"{"outcome":"failed"}"#.into())
        } else {
            Ok(r#"{"outcome":"succeeded","reference":"fake"}"#.into())
        }
    }
}

async fn fake_shop(email: &str, store: &str) -> (Shop, Arc<FakeProvider>) {
    let slot = std::sync::OnceLock::new();
    let shop = build_shop(email, store, Some(&slot)).await;
    (shop, slot.into_inner().expect("fake provider"))
}

async fn build_shop(
    email: &str,
    store: &str,
    fake: Option<&std::sync::OnceLock<Arc<FakeProvider>>>,
) -> Shop {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: email.into(),
            password: "correct-horse".into(),
            first_name: "Pay".into(),
            last_name: "Later".into(),
            store_name: store.into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-complete-{}", setup.store_id));
    let plugins = if let Some(slot) = fake {
        let provider = Arc::new(FakeProvider {
            db: db.clone(),
            ctx: TenantContext::new(setup.store_id, "test"),
            decline: Default::default(),
            calls: Default::default(),
            claimed: Default::default(),
        });
        let _ = slot.set(provider.clone());
        Arc::new(ecom_kernel::Plugins::new(provider))
    } else {
        let host = ecom_plugin_host::Host::new(db.pool().clone()).expect("plugin host");
        host.install("bundled:ecom.payments")
            .await
            .expect("install payments");
        host.reload_installed().await.expect("reload payments");
        Arc::new(host.plugins())
    };
    let mut ports = ecom_app::commerce_ports(db.clone(), plugins.clone());
    ports.file = Arc::new(ecom_kernel::files::LocalFiles::new(db.clone(), files));
    let kernel = Kernel::with_ports(db.clone(), plugins, ports);
    let app = build_router(AppState::new(db.clone(), keys, kernel));
    Shop {
        _db: test_db,
        kernel_db: db,
        store_id: setup.store_id,
        token: setup.access_token,
        publishable: setup.publishable_key,
        app,
    }
}

async fn call(
    app: axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, String)],
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    let bytes = body
        .map(|value| serde_json::to_vec(&value).unwrap())
        .unwrap_or_default();
    if !bytes.is_empty() {
        builder = builder.header("content-type", "application/json");
    }
    let response = app
        .oneshot(builder.body(axum::body::Body::from(bytes)).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

fn store(shop: &Shop) -> Vec<(&'static str, String)> {
    vec![("x-ecom-api-key", shop.publishable.clone())]
}

fn guest(shop: &Shop, token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("x-ecom-api-key", shop.publishable.clone()),
        ("x-ecom-cart-token", token.to_string()),
    ]
}

fn admin(shop: &Shop) -> Vec<(&'static str, String)> {
    vec![
        ("authorization", format!("Bearer {}", shop.token)),
        ("x-ecom-store-id", shop.store_id.to_string()),
    ]
}

async fn live_variant(shop: &Shop, name: &str, stock: i32) -> Uuid {
    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/products",
        &admin(shop),
        Some(serde_json::json!({
            "name": name,
            "price": { "amount": "18.00", "currency": "USD" },
            "stock": stock
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().unwrap().to_string();
    let variant = created["default_variant_id"].as_str().unwrap().to_string();
    let (status, activated) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/products/{id}/activate"),
        &admin(shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{activated}");
    Uuid::parse_str(&variant).unwrap()
}

async fn create_cart(shop: &Shop) -> (String, String) {
    let (status, created) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/carts",
        &store(shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    (
        created["id"].as_str().unwrap().to_string(),
        created["token"].as_str().unwrap().to_string(),
    )
}

async fn default_method(shop: &Shop) -> String {
    let ctx = TenantContext::new(shop.store_id, "test");
    let tx = shop.kernel_db.begin_read(&ctx).await.expect("read");
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id FROM delivery_methods WHERE store_id = $1::uuid AND is_default"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT id FROM delivery_methods WHERE store_id = ? AND is_default = 1"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            [match tx.dialect() {
                ecom_db::Dialect::Postgres => shop.store_id.to_string().into(),
                ecom_db::Dialect::Sqlite => shop.store_id.as_bytes().to_vec().into(),
            }],
        ))
        .await
        .expect("method query")
        .expect("seeded method");
    tx.commit().await.expect("commit");
    uuid_text(&row)
}

fn uuid_text(row: &sea_orm::QueryResult) -> String {
    if let Ok(id) = row.try_get::<Uuid>("", "id") {
        return id.to_string();
    }
    if let Ok(raw) = row.try_get::<String>("", "id") {
        return raw;
    }
    let bytes: Vec<u8> = row.try_get("", "id").expect("id");
    Uuid::from_slice(&bytes).unwrap().to_string()
}

async fn fill_cart(shop: &Shop, variant: Uuid, quantity: i32) -> (String, String) {
    let (cart_id, token) = create_cart(shop).await;
    let (status, added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest(shop, &token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": quantity })),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    let method = default_method(shop).await;
    let (status, patched) = call(
        shop.app.clone(),
        "PATCH",
        &format!("/api/v1/store/carts/{cart_id}"),
        &guest(shop, &token),
        Some(serde_json::json!({
            "email": "buyer@example.com",
            "delivery_method_id": method,
            "shipping_address": {
                "first_name": "Ada",
                "last_name": "Buyer",
                "address1": "1 Main",
                "city": "Austin",
                "postal_code": "78701",
                "country_code": "US"
            }
        })),
    )
    .await;
    assert_eq!(status, 200, "{patched}");
    (cart_id, token)
}

async fn pay(shop: &Shop, cart_id: &str, token: &str, unknown: bool) {
    let body = if unknown {
        serde_json::json!({ "provider_data": { "outcome": "unknown" } })
    } else {
        serde_json::json!({})
    };
    let (status, paid) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/payments"),
        &guest(shop, token),
        Some(body),
    )
    .await;
    assert_eq!(status, 201, "{paid}");
}

#[tokio::test]
async fn guest_pays_later_and_receives_one_order() {
    let shop = shop("complete@example.com", "Complete Shop").await;
    let variant = live_variant(&shop, "Tote", 3).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    let (status, incomplete) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 422, "{incomplete}");
    assert_eq!(incomplete["error"]["code"], "checkout_incomplete");
    pay(&shop, &cart_id, &token, false).await;
    let (status, completed) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{completed}");
    assert_eq!(completed["kind"], "order");
    assert_eq!(completed["order"]["status"], "placed");
    let order_id = completed["order"]["id"].as_str().unwrap();
    let (status, shown) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/orders/{order_id}"),
        &guest(&shop, &token),
        None,
    )
    .await;
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["status"], "placed");
}

#[tokio::test]
async fn complete_replay_returns_the_same_order() {
    let shop = shop("replay@example.com", "Replay Shop").await;
    let variant = live_variant(&shop, "Replay Tote", 3).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let (status, first) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{first}");
    let (status, second) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{second}");
    assert_eq!(first["order"]["id"], second["order"]["id"]);
}

#[tokio::test]
async fn unknown_payment_stays_processing() {
    let shop = shop("unknown@example.com", "Unknown Shop").await;
    let variant = live_variant(&shop, "Unknown Tote", 3).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, true).await;
    let (status, body) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "provider_outcome_unknown");
    let ctx = TenantContext::new(shop.store_id, "test");
    let tx = shop.kernel_db.begin_read(&ctx).await.expect("read");
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT status, outcome_unknown FROM payments WHERE store_id = $1::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT status, outcome_unknown FROM payments WHERE store_id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            [match tx.dialect() {
                ecom_db::Dialect::Postgres => shop.store_id.to_string().into(),
                ecom_db::Dialect::Sqlite => shop.store_id.as_bytes().to_vec().into(),
            }],
        ))
        .await
        .expect("payment")
        .expect("row");
    let status: String = row.try_get("", "status").unwrap();
    assert_eq!(status, "processing");
    let unknown = row
        .try_get::<bool>("", "outcome_unknown")
        .or_else(|_| row.try_get::<i32>("", "outcome_unknown").map(|v| v != 0))
        .unwrap();
    assert!(unknown);
    tx.commit().await.expect("commit");
}

#[tokio::test]
async fn multi_line_complete_records_wasm_timing() {
    let shop = shop("timing@example.com", "Timing Shop").await;
    let variant = live_variant(&shop, "Timing Tote", 4).await;
    let (cart_id, token) = fill_cart(&shop, variant, 2).await;
    pay(&shop, &cart_id, &token, false).await;
    let (status, completed) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{completed}");
    let order_id = completed["order"]["id"].as_str().unwrap();
    let ctx = TenantContext::new(shop.store_id, "test");
    let tx = shop.kernel_db.begin_read(&ctx).await.expect("read");
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT wasm_provider_ms FROM payments WHERE store_id = $1::uuid AND order_id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT wasm_provider_ms FROM payments WHERE store_id = ? AND order_id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            [
                match tx.dialect() {
                    ecom_db::Dialect::Postgres => shop.store_id.to_string().into(),
                    ecom_db::Dialect::Sqlite => shop.store_id.as_bytes().to_vec().into(),
                },
                match tx.dialect() {
                    ecom_db::Dialect::Postgres => order_id.to_string().into(),
                    ecom_db::Dialect::Sqlite => Uuid::parse_str(order_id)
                        .unwrap()
                        .as_bytes()
                        .to_vec()
                        .into(),
                },
            ],
        ))
        .await
        .expect("timing")
        .expect("row");
    let ms: Option<i32> = row.try_get("", "wasm_provider_ms").ok();
    assert!(ms.unwrap_or(-1) >= 0, "{ms:?}");
    tx.commit().await.expect("commit");
}

#[tokio::test]
async fn staff_and_shopper_can_cancel_a_placed_order() {
    let shop = shop("cancel@example.com", "Cancel Shop").await;
    let variant = live_variant(&shop, "Cancel Tote", 3).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let (_, completed) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    let order_id = completed["order"]["id"].as_str().unwrap().to_string();
    let (status, listed) = call(
        shop.app.clone(),
        "GET",
        "/api/v1/admin/orders",
        &admin(&shop),
        None,
    )
    .await;
    assert_eq!(status, 200, "{listed}");
    let (status, canceled) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/orders/{order_id}/cancel"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{canceled}");
    assert_eq!(canceled["status"], "canceled");

    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let (status, completed) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{completed}");
    let order_id = completed["order"]["id"].as_str().unwrap();
    let (status, canceled) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/orders/{order_id}/cancel"),
        &admin(&shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{canceled}");
    assert_eq!(canceled["status"], "canceled");
}

async fn placed_order(shop: &Shop, variant: Uuid, quantity: i32) -> (String, String) {
    let (cart_id, token) = fill_cart(shop, variant, quantity).await;
    pay(shop, &cart_id, &token, false).await;
    let (status, completed) = complete(shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{completed}");
    (
        completed["order"]["id"].as_str().unwrap().to_string(),
        token,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_cancels_release_an_orders_stock_once() {
    use ecom_kernel::ports::InventoryPort;
    let (shop, _) = fake_shop("cancel-race@example.com", "Cancel Race Shop").await;
    let variant = live_variant(&shop, "Shared Tote", 20).await;
    let (bystander, _) = placed_order(&shop, variant, 5).await;
    for round in 0..8 {
        let (order_id, token) = placed_order(&shop, variant, 2).await;
        assert_eq!(allocated_count(&shop, variant).await, 7);
        let cancels: Vec<_> = (0..4)
            .map(|n| {
                let (surface, mut headers) = if n % 2 == 0 {
                    ("store", guest(&shop, &token))
                } else {
                    ("admin", admin(&shop))
                };
                headers.push(("idempotency-key", format!("cancel-{round}-{n}")));
                let path = format!("/api/v1/{surface}/orders/{order_id}/cancel");
                let app = shop.app.clone();
                tokio::spawn(async move {
                    call(app, "POST", &path, &headers, Some(serde_json::json!({}))).await
                })
            })
            .collect();
        let mut wins = 0;
        for cancel in cancels {
            let (status, body) = cancel.await.unwrap();
            if status == 200 {
                assert_eq!(body["status"], "canceled");
                wins += 1;
            } else {
                assert_eq!(status, 422, "{body}");
                assert_eq!(body["error"]["code"], "not_cancellable");
            }
        }
        assert_eq!(wins, 1, "round {round}");
        assert_eq!(allocated_count(&shop, variant).await, 5, "round {round}");
    }
    assert_eq!(
        count(&shop, "idempotency_keys", "status = 'completed'").await,
        32
    );
    assert_eq!(
        count(&shop, "stock_reservations", "order_id IS NOT NULL").await,
        1
    );

    // Releasing directly, without the cancel lock, is also safe to repeat.
    let inventory = ecom_inventory::Inventory::new(shop.kernel_db.clone());
    let order = Uuid::parse_str(&bystander).unwrap();
    let release = || async {
        let mut tx = shop
            .kernel_db
            .begin(&TenantContext::new(shop.store_id, "test"))
            .await
            .expect("begin");
        inventory.release(&mut tx, order).await.expect("release");
        tx.commit().await.expect("commit");
    };
    tokio::join!(release(), release());
    release().await;
    assert_eq!(allocated_count(&shop, variant).await, 0);
}

#[tokio::test]
async fn unknown_payment_refuses_cancel() {
    let shop = shop("inflight@example.com", "Inflight Shop").await;
    let variant = live_variant(&shop, "Hold Tote", 2).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, true).await;
    let _ = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    let ctx = TenantContext::new(shop.store_id, "test");
    let tx = shop.kernel_db.begin_read(&ctx).await.expect("read");
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => "SELECT id FROM orders WHERE store_id = $1::uuid",
        ecom_db::Dialect::Sqlite => "SELECT id FROM orders WHERE store_id = ?",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            [match tx.dialect() {
                ecom_db::Dialect::Postgres => shop.store_id.to_string().into(),
                ecom_db::Dialect::Sqlite => shop.store_id.as_bytes().to_vec().into(),
            }],
        ))
        .await
        .expect("order")
        .expect("draft");
    let order_id = uuid_text(&row);
    tx.commit().await.expect("commit");
    let (status, body) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/orders/{order_id}/cancel"),
        &admin(&shop),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "payment_in_flight");
}

#[tokio::test]
async fn concurrent_complete_of_the_last_unit_refuses_oversell() {
    if std::env::var("ECOM_TEST_DB").ok().as_deref() != Some("postgres") {
        return;
    }
    let shop = shop("race@example.com", "Race Shop").await;
    let variant = live_variant(&shop, "Last Unit", 1).await;
    let (cart_a, token_a) = fill_cart(&shop, variant, 1).await;
    let (cart_b, token_b) = create_cart(&shop).await;
    let (status, added) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_b}/items"),
        &guest(&shop, &token_b),
        Some(serde_json::json!({ "variant_id": variant, "quantity": 1 })),
    )
    .await;
    // Second cart may already be refused at add or later at complete.
    if status == 200 {
        let method = default_method(&shop).await;
        let _ = call(
            shop.app.clone(),
            "PATCH",
            &format!("/api/v1/store/carts/{cart_b}"),
            &guest(&shop, &token_b),
            Some(serde_json::json!({
                "email": "other@example.com",
                "delivery_method_id": method,
                "shipping_address": {
                    "first_name": "Bea",
                    "last_name": "Buyer",
                    "address1": "2 Main",
                    "city": "Austin",
                    "postal_code": "78701",
                    "country_code": "US"
                }
            })),
        )
        .await;
        let _ = pay_optional(&shop, &cart_b, &token_b).await;
    } else {
        assert_eq!(status, 422, "{added}");
    }
    pay(&shop, &cart_a, &token_a, false).await;
    let app_a = shop.app.clone();
    let app_b = shop.app.clone();
    let headers_a = guest(&shop, &token_a);
    let headers_b = guest(&shop, &token_b);
    let path_a = format!("/api/v1/store/carts/{cart_a}/complete");
    let path_b = format!("/api/v1/store/carts/{cart_b}/complete");
    let (left, right) = tokio::join!(
        call(
            app_a,
            "POST",
            &path_a,
            &headers_a,
            Some(serde_json::json!({}))
        ),
        call(
            app_b,
            "POST",
            &path_b,
            &headers_b,
            Some(serde_json::json!({}))
        ),
    );
    let wins = [left.0, right.0]
        .iter()
        .filter(|status| **status == 200)
        .count();
    assert_eq!(wins, 1, "left {left:?} right {right:?}");
}

async fn pay_optional(shop: &Shop, cart_id: &str, token: &str) {
    let _ = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/payments"),
        &guest(shop, token),
        Some(serde_json::json!({})),
    )
    .await;
}

async fn allocated_count(shop: &Shop, variant: Uuid) -> i32 {
    let ctx = TenantContext::new(shop.store_id, "test");
    let tx = shop.kernel_db.begin_read(&ctx).await.expect("read");
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT COALESCE(SUM(allocated_count), 0)::bigint AS allocated FROM stock_levels \
             WHERE store_id = $1::uuid AND variant_id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT COALESCE(SUM(allocated_count), 0) AS allocated FROM stock_levels \
             WHERE store_id = ? AND variant_id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            [
                match tx.dialect() {
                    ecom_db::Dialect::Postgres => shop.store_id.to_string().into(),
                    ecom_db::Dialect::Sqlite => shop.store_id.as_bytes().to_vec().into(),
                },
                match tx.dialect() {
                    ecom_db::Dialect::Postgres => variant.to_string().into(),
                    ecom_db::Dialect::Sqlite => variant.as_bytes().to_vec().into(),
                },
            ],
        ))
        .await
        .expect("allocated")
        .expect("row");
    let allocated: i64 = row.try_get("", "allocated").unwrap();
    tx.commit().await.expect("commit");
    allocated as i32
}

#[tokio::test]
async fn retry_complete_after_payment_moves_onto_the_draft() {
    let shop = shop("draft-retry@example.com", "Draft Retry Shop").await;
    let variant = live_variant(&shop, "Draft Tote", 3).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let (status, first) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{first}");
    let order_id = first["order"]["id"].as_str().unwrap().to_string();

    let ctx = TenantContext::new(shop.store_id, "test");
    let tx = shop.kernel_db.begin(&ctx).await.expect("begin");
    let reset_order = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE orders SET status = 'draft', completed_at = NULL WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE orders SET status = 'draft', completed_at = NULL WHERE store_id = ? AND id = ?"
        }
    };
    let reset_cart = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE carts SET completed_at = NULL WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE carts SET completed_at = NULL WHERE store_id = ? AND id = ?"
        }
    };
    let backend = match tx.dialect() {
        ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
    };
    let store: sea_orm::Value = match tx.dialect() {
        ecom_db::Dialect::Postgres => shop.store_id.to_string().into(),
        ecom_db::Dialect::Sqlite => shop.store_id.as_bytes().to_vec().into(),
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend,
            reset_order,
            [
                store.clone(),
                match tx.dialect() {
                    ecom_db::Dialect::Postgres => order_id.clone().into(),
                    ecom_db::Dialect::Sqlite => Uuid::parse_str(&order_id)
                        .unwrap()
                        .as_bytes()
                        .to_vec()
                        .into(),
                },
            ],
        ))
        .await
        .expect("reset order");
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend,
            reset_cart,
            [
                store,
                match tx.dialect() {
                    ecom_db::Dialect::Postgres => cart_id.clone().into(),
                    ecom_db::Dialect::Sqlite => Uuid::parse_str(&cart_id)
                        .unwrap()
                        .as_bytes()
                        .to_vec()
                        .into(),
                },
            ],
        ))
        .await
        .expect("reset cart");
    tx.commit().await.expect("commit");

    let (status, second) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{second}");
    assert_eq!(second["order"]["id"], order_id);
    assert_eq!(second["order"]["status"], "placed");
    assert_eq!(allocated_count(&shop, variant).await, 1);
}

type Complete = tokio::task::JoinHandle<(u16, serde_json::Value)>;

fn spawn_complete(shop: &Shop, cart_id: &str, token: &str) -> Complete {
    let app = shop.app.clone();
    let path = format!("/api/v1/store/carts/{cart_id}/complete");
    let headers = guest(shop, token);
    tokio::spawn(
        async move { call(app, "POST", &path, &headers, Some(serde_json::json!({}))).await },
    )
}

fn sql_for(tx: &ecom_kernel::Tx, postgres: &str, sqlite: &str) -> Statement {
    match tx.dialect() {
        ecom_db::Dialect::Postgres => Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Postgres,
            postgres,
            [tx.store_id().to_string().into()],
        ),
        ecom_db::Dialect::Sqlite => Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Sqlite,
            sqlite,
            [tx.store_id().as_bytes().to_vec().into()],
        ),
    }
}

async fn update_payments(shop: &Shop, postgres: &str, sqlite: &str) -> u64 {
    let ctx = TenantContext::new(shop.store_id, "test");
    let tx = shop.kernel_db.begin(&ctx).await.expect("begin");
    let result = tx
        .conn()
        .execute_raw(sql_for(&tx, postgres, sqlite))
        .await
        .expect("update payments");
    tx.commit().await.expect("commit");
    result.rows_affected()
}

async fn hold_claim(shop: &Shop) {
    let held = update_payments(
        shop,
        "UPDATE payments SET status = 'processing', operation = 'authorize', operation_id = id, \
         operation_started_at = now(), operation_sent_at = now(), previous_status = status, attempt = attempt + 1 \
         WHERE store_id = $1::uuid AND status = 'checkout'",
        "UPDATE payments SET status = 'processing', operation = 'authorize', operation_id = id, \
         operation_started_at = datetime('now'), operation_sent_at = datetime('now'), previous_status = status, \
         attempt = attempt + 1 WHERE store_id = ? AND status = 'checkout'",
    )
    .await;
    assert_eq!(held, 1);
}

/// Waits until a complete has moved the held claim onto its draft order.
async fn await_draft(shop: &Shop, waiters: &[Complete]) {
    let ctx = TenantContext::new(shop.store_id, "test");
    for _ in 0..600 {
        assert!(waiters.iter().all(|waiter| !waiter.is_finished()));
        let tx = shop.kernel_db.begin_read(&ctx).await.expect("read");
        let row = tx
            .conn()
            .query_one_raw(sql_for(
                &tx,
                "SELECT id FROM payments WHERE store_id = $1::uuid AND status = 'processing' AND order_id IS NOT NULL",
                "SELECT id FROM payments WHERE store_id = ? AND status = 'processing' AND order_id IS NOT NULL",
            ))
            .await
            .expect("draft payment");
        tx.commit().await.expect("commit");
        if row.is_some() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("complete never prepared a draft order");
}

// The provider compiles synchronously, so concurrent completes need their own threads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overlapping_complete_of_the_same_cart_allocates_once() {
    let shop = shop("overlap@example.com", "Overlap Shop").await;
    let variant = live_variant(&shop, "Overlap Tote", 5).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let left = spawn_complete(&shop, &cart_id, &token);
    let right = spawn_complete(&shop, &cart_id, &token);
    let (left, right) = (left.await.unwrap(), right.await.unwrap());
    assert_eq!(left.0, 200, "left {left:?}");
    assert_eq!(right.0, 200, "right {right:?}");
    assert_eq!(left.1["order"]["id"], right.1["order"]["id"]);
    assert_eq!(allocated_count(&shop, variant).await, 1);

    // Hold a claim in flight so every complete of this cart has to wait for it.
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    hold_claim(&shop).await;
    let waiters: Vec<Complete> = (0..3)
        .map(|_| spawn_complete(&shop, &cart_id, &token))
        .collect();
    await_draft(&shop, &waiters).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    let mut waiting = Vec::new();
    for waiter in waiters {
        if waiter.is_finished() {
            panic!(
                "complete returned while the claim was in flight: {:?}",
                waiter.await
            );
        }
        waiting.push(waiter);
    }
    let waiters = waiting;
    // Writing the held row proves the waiters keep no lock on it.
    let settled = update_payments(
        &shop,
        "UPDATE payments SET status = 'pending' WHERE store_id = $1::uuid AND status = 'processing'",
        "UPDATE payments SET status = 'pending' WHERE store_id = ? AND status = 'processing'",
    )
    .await;
    assert_eq!(settled, 1);
    let mut order_ids = Vec::new();
    for waiter in waiters {
        let done = waiter.await.unwrap();
        assert_eq!(done.0, 200, "waiter {done:?}");
        assert_eq!(done.1["order"]["status"], "placed");
        order_ids.push(done.1["order"]["id"].as_str().unwrap().to_string());
    }
    assert!(
        order_ids.iter().all(|id| id == &order_ids[0]),
        "{order_ids:?}"
    );
    assert_eq!(allocated_count(&shop, variant).await, 2);

    // A claim that the provider declines fails the waiting complete too.
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    hold_claim(&shop).await;
    let waiter = spawn_complete(&shop, &cart_id, &token);
    await_draft(&shop, std::slice::from_ref(&waiter)).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!waiter.is_finished());
    update_payments(
        &shop,
        "UPDATE payments SET status = 'failed' WHERE store_id = $1::uuid AND status = 'processing'",
        "UPDATE payments SET status = 'failed' WHERE store_id = ? AND status = 'processing'",
    )
    .await;
    let declined = waiter.await.unwrap();
    assert_eq!(declined.0, 422, "declined {declined:?}");
    assert_eq!(declined.1["error"]["code"], "payment_failed");

    // A claim abandoned past its lease becomes an unknown outcome.
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    hold_claim(&shop).await;
    update_payments(
        &shop,
        "UPDATE payments SET operation_started_at = now() - interval '11 minutes', \
         operation_sent_at = now() - interval '11 minutes' WHERE store_id = $1::uuid AND status = 'processing'",
        "UPDATE payments SET operation_started_at = datetime('now', '-11 minutes'), \
         operation_sent_at = datetime('now', '-11 minutes') WHERE store_id = ? AND status = 'processing'",
    )
    .await;
    let abandoned = spawn_complete(&shop, &cart_id, &token).await.unwrap();
    assert_eq!(abandoned.0, 409, "abandoned {abandoned:?}");
    assert_eq!(abandoned.1["error"]["code"], "provider_outcome_unknown");
    let unknown = update_payments(
        &shop,
        "UPDATE payments SET updated_at = updated_at WHERE store_id = $1::uuid \
         AND status = 'processing' AND outcome_unknown",
        "UPDATE payments SET updated_at = updated_at WHERE store_id = ? \
         AND status = 'processing' AND outcome_unknown = 1",
    )
    .await;
    assert_eq!(unknown, 1);
    assert_eq!(allocated_count(&shop, variant).await, 2);
}

async fn complete(shop: &Shop, cart_id: &str, token: &str) -> (u16, serde_json::Value) {
    call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &guest(shop, token),
        Some(serde_json::json!({})),
    )
    .await
}

async fn add_item(
    shop: &Shop,
    cart_id: &str,
    token: &str,
    variant: Uuid,
    quantity: i32,
) -> (u16, serde_json::Value) {
    call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/items"),
        &guest(shop, token),
        Some(serde_json::json!({ "variant_id": variant, "quantity": quantity })),
    )
    .await
}

async fn customer(shop: &Shop) -> String {
    let (status, registered) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/register",
        &store(shop),
        Some(serde_json::json!({ "email": "member@example.com", "password": "correct-horse" })),
    )
    .await;
    assert_eq!(status, 201, "{registered}");
    let (status, logged) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/store/auth/login",
        &store(shop),
        Some(serde_json::json!({ "email": "member@example.com", "password": "correct-horse" })),
    )
    .await;
    assert_eq!(status, 200, "{logged}");
    logged["access_token"].as_str().unwrap().to_string()
}

async fn assert_edits_refused(
    shop: &Shop,
    cart_id: &str,
    token: &str,
    variant: Uuid,
    access: &str,
    code: &str,
) {
    let mut member = guest(shop, token);
    member.push(("authorization", format!("Bearer {access}")));
    let edits = [
        (
            "POST",
            format!("/api/v1/store/carts/{cart_id}/items"),
            guest(shop, token),
            serde_json::json!({ "variant_id": variant, "quantity": 2 }),
        ),
        (
            "PATCH",
            format!("/api/v1/store/carts/{cart_id}"),
            guest(shop, token),
            serde_json::json!({ "email": "edited@example.com" }),
        ),
        (
            "POST",
            format!("/api/v1/store/carts/{cart_id}/associate"),
            member,
            serde_json::json!({}),
        ),
        (
            "POST",
            format!("/api/v1/store/carts/{cart_id}/payments"),
            guest(shop, token),
            serde_json::json!({}),
        ),
    ];
    for (method, path, headers, body) in edits {
        let (status, refused) = call(shop.app.clone(), method, &path, &headers, Some(body)).await;
        assert_eq!(status, 409, "{method} {path}: {refused}");
        assert_eq!(refused["error"]["code"], code, "{method} {path}");
    }
}

async fn count(shop: &Shop, table: &str, filter: &str) -> u64 {
    update_payments(
        shop,
        &format!(
            "UPDATE {table} SET updated_at = updated_at WHERE store_id = $1::uuid AND {filter}"
        ),
        &format!("UPDATE {table} SET updated_at = updated_at WHERE store_id = ? AND {filter}"),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn carts_refuse_edits_during_and_after_completion() {
    let (shop, _) = fake_shop("guards@example.com", "Guard Shop").await;
    let variant = live_variant(&shop, "Guard Tote", 10).await;
    let access = customer(&shop).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    hold_claim(&shop).await;
    let running = spawn_complete(&shop, &cart_id, &token);
    await_draft(&shop, std::slice::from_ref(&running)).await;

    assert_edits_refused(
        &shop,
        &cart_id,
        &token,
        variant,
        &access,
        "completion_in_progress",
    )
    .await;

    update_payments(
        &shop,
        "UPDATE payments SET status = 'pending' WHERE store_id = $1::uuid",
        "UPDATE payments SET status = 'pending' WHERE store_id = ?",
    )
    .await;
    let (status, placed) = running.await.unwrap();
    assert_eq!(status, 200, "{placed}");
    assert_eq!(placed["order"]["total"], "18.00");
    assert_edits_refused(&shop, &cart_id, &token, variant, &access, "cart_completed").await;
    assert_eq!(allocated_count(&shop, variant).await, 1);
    assert_eq!(
        count(&shop, "stock_reservations", "cart_id IS NOT NULL").await,
        0
    );

    let order_id = placed["order"]["id"].as_str().unwrap();
    let (status, canceled) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/orders/{order_id}/cancel"),
        &guest(&shop, &token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{canceled}");
    assert_eq!(allocated_count(&shop, variant).await, 0);

    // A paid draft that has not been finalized locks the cart for that payment.
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    update_payments(
        &shop,
        "UPDATE orders SET status = 'draft', completed_at = NULL WHERE store_id = $1::uuid AND status = 'placed'",
        "UPDATE orders SET status = 'draft', completed_at = NULL WHERE store_id = ? AND status = 'placed'",
    )
    .await;
    update_payments(
        &shop,
        "UPDATE carts SET completed_at = NULL, completing_at = now() - interval '1 hour' WHERE store_id = $1::uuid \
         AND id IN (SELECT cart_id FROM orders WHERE orders.store_id = $1::uuid AND status = 'draft')",
        "UPDATE carts SET completed_at = NULL, completing_at = datetime('now', '-1 hour') WHERE store_id = ? \
         AND id IN (SELECT cart_id FROM orders WHERE orders.store_id = carts.store_id AND status = 'draft')",
    )
    .await;
    assert_edits_refused(
        &shop,
        &cart_id,
        &token,
        variant,
        &access,
        "cart_locked_by_payment",
    )
    .await;

    // Even if cart lines drift from the paid draft, finalize allocates the draft's lines.
    update_payments(
        &shop,
        "UPDATE line_items SET quantity = 3 WHERE store_id = $1::uuid AND cart_id IS NOT NULL",
        "UPDATE line_items SET quantity = 3 WHERE store_id = ? AND cart_id IS NOT NULL",
    )
    .await;
    let (status, again) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["order"]["id"], placed["order"]["id"]);
    assert_eq!(allocated_count(&shop, variant).await, 1);
}

#[tokio::test]
async fn declined_payment_reopens_the_cart_for_retry_or_edit() {
    use std::sync::atomic::Ordering;
    let (shop, provider) = fake_shop("decline@example.com", "Decline Shop").await;
    let variant = live_variant(&shop, "Decline Tote", 10).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;

    provider.decline.store(true, Ordering::SeqCst);
    let (status, declined) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 422, "{declined}");
    assert_eq!(declined["error"]["code"], "payment_failed");
    assert!(provider.claimed.load(Ordering::SeqCst));
    assert_eq!(count(&shop, "orders", "1 = 1").await, 0);
    assert_eq!(count(&shop, "carts", "completing_at IS NOT NULL").await, 0);
    assert_eq!(
        count(
            &shop,
            "payments",
            "cart_id IS NOT NULL AND status = 'failed'"
        )
        .await,
        1
    );
    assert_eq!(
        count(&shop, "stock_reservations", "cart_id IS NOT NULL").await,
        1
    );

    // The same payment succeeds when the unchanged cart is retried.
    provider.decline.store(false, Ordering::SeqCst);
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(placed["order"]["total"], "18.00");
    assert_eq!(
        count(&shop, "payments", "attempt = 2 AND status = 'pending'").await,
        1
    );
    assert_eq!(provider.calls.lock().unwrap().len(), 2);

    // After a decline the shopper can edit the cart or choose another payment.
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    provider.decline.store(true, Ordering::SeqCst);
    let (status, declined) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 422, "{declined}");
    let (status, edited) = add_item(&shop, &cart_id, &token, variant, 1).await;
    assert_eq!(status, 200, "{edited}");
    assert_eq!(edited["total"], "36.00");
    pay(&shop, &cart_id, &token, false).await;
    provider.decline.store(false, Ordering::SeqCst);
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(placed["order"]["total"], "36.00");
    assert_eq!(allocated_count(&shop, variant).await, 3);

    // A draft abandoned before payment stops holding the cart once its claim expires.
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    hold_claim(&shop).await;
    let running = spawn_complete(&shop, &cart_id, &token);
    await_draft(&shop, std::slice::from_ref(&running)).await;
    running.abort();
    let _ = running.await;
    update_payments(
        &shop,
        "UPDATE payments SET status = 'checkout' WHERE store_id = $1::uuid AND status = 'processing'",
        "UPDATE payments SET status = 'checkout' WHERE store_id = ? AND status = 'processing'",
    )
    .await;
    let (status, refused) = add_item(&shop, &cart_id, &token, variant, 1).await;
    assert_eq!(status, 409, "{refused}");
    update_payments(
        &shop,
        "UPDATE carts SET completing_at = now() - interval '6 minutes' WHERE store_id = $1::uuid AND completing_at IS NOT NULL",
        "UPDATE carts SET completing_at = datetime('now', '-6 minutes') WHERE store_id = ? AND completing_at IS NOT NULL",
    )
    .await;
    let (status, edited) = add_item(&shop, &cart_id, &token, variant, 1).await;
    assert_eq!(status, 200, "{edited}");
    assert_eq!(count(&shop, "orders", "status = 'draft'").await, 0);
}

#[tokio::test]
async fn completion_charges_the_current_order_total() {
    let (shop, provider) = fake_shop("coverage@example.com", "Coverage Shop").await;
    let variant = live_variant(&shop, "Coverage Tote", 10).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let (status, edited) = add_item(&shop, &cart_id, &token, variant, 2).await;
    assert_eq!(status, 200, "{edited}");
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert!(provider.claimed.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(placed["order"]["total"], "54.00");
    assert_eq!(provider.calls.lock().unwrap()[0]["amount"], "54.00");
    let matched = update_payments(
        &shop,
        "UPDATE payments SET updated_at = updated_at WHERE store_id = $1::uuid AND amount = 54",
        "UPDATE payments SET updated_at = updated_at WHERE store_id = ? AND amount = 540000",
    )
    .await;
    assert_eq!(matched, 1);

    // A payment already in flight cannot be resized, so a mismatch stops before the provider.
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let (status, edited) = add_item(&shop, &cart_id, &token, variant, 1).await;
    assert_eq!(status, 200, "{edited}");
    hold_claim(&shop).await;
    let (status, refused) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["error"]["code"], "cart_changed");
    assert_eq!(count(&shop, "orders", "status = 'draft'").await, 0);
    assert_eq!(count(&shop, "carts", "completing_at IS NOT NULL").await, 0);
    assert_eq!(provider.calls.lock().unwrap().len(), 1);
}
