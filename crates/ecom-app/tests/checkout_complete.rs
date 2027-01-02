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
    ports: ecom_kernel::Ports,
    keys: AuthKeys,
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
    blocked: std::sync::atomic::AtomicBool,
    tax: std::sync::OnceLock<Arc<ecom_kernel::Plugins>>,
    /// Tax quotes that wait for a release, one per quote, in arrival order.
    tax_holds: std::sync::Mutex<std::collections::VecDeque<tokio::sync::oneshot::Receiver<()>>>,
    tax_held: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl ecom_kernel::plugins::PluginHost for FakeProvider {
    fn snapshot(&self) -> ecom_kernel::PluginSnapshot {
        ecom_kernel::PluginSnapshot::default()
    }

    async fn invoke_provider(
        &self,
        tenant: &TenantContext,
        call: ecom_kernel::ProviderCall,
    ) -> Result<serde_json::Value, ecom_kernel::PluginInvokeError> {
        match self.tax.get() {
            Some(host) if call.contract == "tax" => {
                let quote = host.invoke_provider(tenant, call).await;
                let hold = self.tax_holds.lock().unwrap().pop_front();
                if let Some(hold) = hold {
                    self.tax_held.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = hold.await;
                }
                quote
            }
            _ => Err(ecom_kernel::PluginInvokeError::unavailable()),
        }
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
        while self.blocked.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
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
            blocked: Default::default(),
            tax: Default::default(),
            tax_holds: Default::default(),
            tax_held: Default::default(),
        });
        let _ = slot.set(provider.clone());
        Arc::new(ecom_kernel::Plugins::new(provider))
    } else {
        ecom_test_support::fixture_plugins(&db).await
    };
    let mut ports = ecom_api::commerce_ports(db.clone(), plugins.clone());
    ports.file = Arc::new(ecom_kernel::files::LocalFiles::new(db.clone(), files));
    let kernel = Kernel::with_ports(db.clone(), plugins, ports.clone());
    let app = build_router(AppState::new(db.clone(), keys.clone(), kernel));
    Shop {
        _db: test_db,
        kernel_db: db,
        store_id: setup.store_id,
        token: setup.access_token,
        publishable: setup.publishable_key,
        app,
        ports,
        keys,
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
    if unknown {
        let mut tx = begin(shop).await;
        let cart = Uuid::parse_str(cart_id).unwrap();
        let data = serde_json::json!({ "outcome": "unknown" });
        ecom_payments::create_for_cart(&mut tx, &shop.ports, cart, None, Some(data))
            .await
            .expect("seed unknown outcome");
        tx.commit().await.expect("commit");
        return;
    }
    let body = serde_json::json!({});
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

async fn free_cart(shop: &Shop) -> (String, String) {
    let variant = live_variant(shop, "Free Tote", 3).await;
    update_payments(
        shop,
        "UPDATE prices SET amount = 0 WHERE store_id = $1::uuid",
        "UPDATE prices SET amount = 0 WHERE store_id = ?",
    )
    .await;
    fill_cart(shop, variant, 1).await
}

#[tokio::test]
async fn zero_total_cart_completes() {
    let (shop, provider) = fake_shop("free@example.com", "Free Shop").await;
    let (cart_id, token) = free_cart(&shop).await;
    let cart = cart_of(&shop, &cart_id, &token).await;
    assert_eq!(cart["total"], "0.00", "{cart}");
    assert_eq!(cart["requirements"], serde_json::json!([]), "{cart}");
    let (status, payment) = as_store(
        &shop,
        "POST",
        &format!("/carts/{cart_id}/payments"),
        &token,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{payment}");
    assert_eq!(payment["status"], "not_required");
    assert!(payment["id"].is_null());

    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(placed["order"]["status"], "placed");
    assert_eq!(placed["order"]["payments"], serde_json::json!([]));
    assert_eq!(placed["order"]["payment_status"], "none");
    assert!(provider.calls.lock().unwrap().is_empty());
    assert_eq!(count(&shop, "payments", "id IS NOT NULL").await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn zero_total_complete_replay() {
    let (shop, _) = fake_shop("free-replay@example.com", "Free Replay").await;
    let (cart_id, token) = free_cart(&shop).await;
    let (a, b) = tokio::join!(complete(&shop, &cart_id, &token), complete(&shop, &cart_id, &token));
    assert_eq!(a.0, 200, "{}", a.1);
    assert_eq!(b.0, 200, "{}", b.1);
    let (status, again) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(a.1["order"]["id"], b.1["order"]["id"]);
    assert_eq!(a.1["order"]["id"], again["order"]["id"]);
    assert_eq!(count(&shop, "orders", "id IS NOT NULL").await, 1);
}

#[tokio::test]
async fn cart_that_became_free_drops_its_payment() {
    let (shop, provider) = fake_shop("became-free@example.com", "Became Free").await;
    let variant = live_variant(&shop, "Was Paid", 3).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    for table in ["prices", "line_items"] {
        let col = if table == "prices" { "amount" } else { "price" };
        update_payments(
            &shop,
            &format!("UPDATE {table} SET {col} = 0 WHERE store_id = $1::uuid"),
            &format!("UPDATE {table} SET {col} = 0 WHERE store_id = ?"),
        )
        .await;
    }
    update_payments(
        &shop,
        "UPDATE carts SET item_total = 0, total = 0 WHERE store_id = $1::uuid",
        "UPDATE carts SET item_total = 0, total = 0 WHERE store_id = ?",
    )
    .await;
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert!(provider.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn complete_after_payment_finishes_order() {
    let (shop, provider) = fake_shop("after@example.com", "After Shop").await;
    let variant = live_variant(&shop, "After Tote", 3).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let cart = Uuid::parse_str(&cart_id).unwrap();
    let ctx = TenantContext::new(shop.store_id, "system:payments");
    let settled = shop.ports.payment.process(&ctx, cart).await.unwrap();
    assert_eq!(settled.status, "pending");

    shop.ports
        .cart
        .complete_after_payment(&shop.kernel_db, &shop.ports, &ctx, cart)
        .await
        .unwrap();
    let read = cart_of(&shop, &cart_id, &token).await;
    let order = read["order_id"].as_str().expect("order id").to_string();
    let (_, shown) = as_admin(&shop, "GET", &format!("/orders/{order}"), None).await;
    assert_eq!(shown["status"], "placed", "{shown}");
    assert_eq!(allocated_count(&shop, variant).await, 1);
    assert_eq!(count(&shop, "payments", "order_id IS NOT NULL AND status = 'pending'").await, 1);

    shop.ports
        .cart
        .complete_after_payment(&shop.kernel_db, &shop.ports, &ctx, cart)
        .await
        .unwrap();
    assert_eq!(count(&shop, "orders", "id IS NOT NULL").await, 1);
    assert_eq!(provider.calls.lock().unwrap().len(), 1);
}

async fn payment_of(shop: &Shop, order: &str) -> Uuid {
    let (_, payments) = as_admin(shop, "GET", &format!("/orders/{order}/payments"), None).await;
    Uuid::parse_str(payments["data"][0]["id"].as_str().unwrap()).unwrap()
}

fn jobs_of(shop: &Shop) -> ecom_jobs::Jobs {
    let plugins = Arc::new(ecom_kernel::Plugins::new(Arc::new(ecom_kernel::EmptyPluginHost)));
    let kernel = Kernel::with_ports(shop.kernel_db.clone(), plugins, shop.ports.clone());
    ecom_app::job_handlers(&kernel, &ecom_app::Config::default().jobs)
}

#[tokio::test]
async fn offline_guest_captures_refunds_and_voids() {
    let shop = shop("lifecycle@example.com", "Lifecycle Shop").await;
    let variant = live_variant(&shop, "Lifecycle Tote", 3).await;
    let ctx = TenantContext::new(shop.store_id, "test");
    let (order, _) = placed_order(&shop, variant, 1).await;
    let payment = payment_of(&shop, &order).await;
    let path = format!("/orders/{order}");
    let captured = shop.ports.payment.capture(&ctx, &shop.ports, payment, None).await.unwrap();
    assert_eq!(captured.status, "completed");
    assert_eq!(as_admin(&shop, "GET", &path, None).await.1["payment_status"], "paid");

    let mut tx = begin(&shop).await;
    let plan = ecom_kernel::ports::dto::RefundPlan {
        order: Uuid::parse_str(&order).unwrap(),
        amount: "5".into(),
        tax: None,
        payment: Some(payment),
        reason: None,
        return_id: None,
    };
    shop.ports.payment.reserve_refunds(&mut tx, &plan).await.unwrap();
    tx.commit().await.unwrap();
    // The queued job sends a refund its caller never executed.
    update_payments(
        &shop,
        "UPDATE outbox_events SET available_at = now() WHERE store_id = $1::uuid",
        "UPDATE outbox_events SET available_at = datetime('now') WHERE store_id = ?",
    )
    .await;
    jobs_of(&shop).run_once().await.unwrap();
    assert_eq!(count(&shop, "refunds", "status = 'completed'").await, 1);
    assert_eq!(as_admin(&shop, "GET", &path, None).await.1["payment_status"], "partially_refunded");

    let (other, _) = placed_order(&shop, variant, 1).await;
    let payment = payment_of(&shop, &other).await;
    assert_eq!(shop.ports.payment.void(&ctx, &shop.ports, payment).await.unwrap().status, "void");
    assert_eq!(as_admin(&shop, "GET", &format!("/orders/{other}"), None).await.1["payment_status"], "none");
}

#[tokio::test]
async fn cancel_settles_gateway_payments_after_commit() {
    let shop = shop("gateway-cancel@example.com", "Gateway Cancel").await;
    let variant = live_variant(&shop, "Gateway Tote", 3).await;
    let (order, _) = placed_order(&shop, variant, 1).await;
    // Any provider other than the offline one is settled outside the cancel transaction.
    update_payments(
        &shop,
        "UPDATE payment_methods SET provider = 'ecom.fixture:gateway' WHERE store_id = $1::uuid",
        "UPDATE payment_methods SET provider = 'ecom.fixture:gateway' WHERE store_id = ?",
    )
    .await;
    let (status, canceled) = as_admin(&shop, "POST", &format!("/orders/{order}/cancel"), None).await;
    assert_eq!(status, 200, "{canceled}");
    assert_eq!(count(&shop, "payments", "status = 'pending'").await, 1);
    let queued = update_payments(
        &shop,
        "UPDATE outbox_events SET name = name WHERE store_id = $1::uuid AND kind = 'job' AND name = 'orders.settle_cancellation'",
        "UPDATE outbox_events SET name = name WHERE store_id = ? AND kind = 'job' AND name = 'orders.settle_cancellation'",
    )
    .await;
    assert_eq!(queued, 1);
    // The provider is missing, so settlement fails and leaves the payment for a retry.
    assert!(jobs_of(&shop).run_once().await.is_err());
    assert_eq!(count(&shop, "payments", "status = 'pending'").await, 1);
    update_payments(
        &shop,
        "UPDATE payment_methods SET provider = 'ecom.payments' WHERE store_id = $1::uuid",
        "UPDATE payment_methods SET provider = 'ecom.payments' WHERE store_id = ?",
    )
    .await;
    update_payments(
        &shop,
        "UPDATE outbox_events SET available_at = now() WHERE store_id = $1::uuid",
        "UPDATE outbox_events SET available_at = datetime('now') WHERE store_id = ?",
    )
    .await;
    jobs_of(&shop).run_once().await.unwrap();
    assert_eq!(count(&shop, "payments", "status = 'void'").await, 1);
}

async fn refund(shop: &Shop, order: &str, amount: &str, send: bool) {
    let ctx = TenantContext::new(shop.store_id, "test");
    let mut tx = begin(shop).await;
    let plan = ecom_kernel::ports::dto::RefundPlan {
        order: Uuid::parse_str(order).unwrap(),
        amount: amount.into(),
        tax: None,
        payment: None,
        reason: None,
        return_id: None,
    };
    let ids = shop.ports.payment.reserve_refunds(&mut tx, &plan).await.unwrap();
    tx.commit().await.unwrap();
    if send {
        shop.ports.payment.execute_refunds(&ctx, &shop.ports, &ids).await.unwrap();
    }
}

async fn fulfill(shop: &Shop, order: &str) -> (u16, serde_json::Value) {
    let base = format!("/orders/{order}/fulfillments");
    let (status, listed) = as_admin(shop, "GET", &base, None).await;
    assert_eq!(status, 200, "{listed}");
    let id = listed["data"][0]["id"].as_str().unwrap();
    as_admin(shop, "POST", &format!("{base}/{id}/fulfill"), None).await
}

async fn charged_shop(email: &str) -> Shop {
    let (shop, _) = fake_shop(email, "Charged Shop").await;
    update_payments(
        &shop,
        "UPDATE payment_methods SET capture_method = 'checkout' WHERE store_id = $1::uuid",
        "UPDATE payment_methods SET capture_method = 'checkout' WHERE store_id = ?",
    )
    .await;
    shop
}

#[tokio::test]
async fn refunded_orders_cannot_be_fulfilled() {
    let shop = shop("refunded@example.com", "Refunded Shop").await;
    let variant = live_variant(&shop, "Refunded Tote", 5).await;
    let ctx = TenantContext::new(shop.store_id, "test");
    let mut orders = Vec::new();
    for _ in 0..4 {
        let (order, _) = placed_order(&shop, variant, 1).await;
        let payment = payment_of(&shop, &order).await;
        shop.ports.payment.capture(&ctx, &shop.ports, payment, None).await.unwrap();
        orders.push((order, payment));
    }
    let refused = |(status, out): (u16, serde_json::Value)| {
        assert_eq!((status, out["error"]["code"].as_str()), (422, Some("order_not_paid")), "{out}");
    };

    refund(&shop, &orders[0].0, "18", true).await;
    refused(fulfill(&shop, &orders[0].0).await);

    refund(&shop, &orders[1].0, "18", false).await;
    refused(fulfill(&shop, &orders[1].0).await);

    let mut tx = begin(&shop).await;
    ecom_payments::lifecycle::claim_void(&mut tx, &shop.ports, orders[2].1).await.unwrap();
    tx.commit().await.unwrap();
    refused(fulfill(&shop, &orders[2].0).await);
    // Once that unsent claim is abandoned, canceling the order releases it.
    update_payments(
        &shop,
        "UPDATE payments SET operation_started_at = now() - interval '5 minutes' WHERE store_id = $1::uuid",
        "UPDATE payments SET operation_started_at = datetime('now', '-5 minutes') WHERE store_id = ?",
    )
    .await;
    let (status, canceled) = as_admin(&shop, "POST", &format!("/orders/{}/cancel", orders[2].0), None).await;
    assert_eq!(status, 200, "{canceled}");
    assert_eq!(canceled["payment_status"], "paid");

    refund(&shop, &orders[3].0, "5", true).await;
    let (status, out) = fulfill(&shop, &orders[3].0).await;
    assert_eq!(status, 200, "{out}");
}

#[tokio::test]
async fn charged_orders_are_paid_and_only_staff_cancel_them() {
    let shop = charged_shop("charged@example.com").await;
    let variant = live_variant(&shop, "Charged Tote", 3).await;
    let (order, token) = placed_order(&shop, variant, 1).await;
    let path = format!("/orders/{order}");
    assert_eq!(as_store(&shop, "GET", &path, &token, None).await.1["payment_status"], "paid");
    let (status, refused) = as_store(&shop, "POST", &format!("{path}/cancel"), &token, None).await;
    assert_eq!((status, refused["error"]["code"].as_str()), (422, Some("not_cancellable")), "{refused}");
    let (status, canceled) = as_admin(&shop, "POST", &format!("{path}/cancel"), None).await;
    assert_eq!(status, 200, "{canceled}");
    assert_eq!(canceled["payment_status"], "paid");
}

#[tokio::test]
async fn payment_amounts_use_currency_decimals_on_both_surfaces() {
    let (shop, _) = fake_shop("decimals@example.com", "Decimals Shop").await;
    let variant = live_variant(&shop, "Half Tote", 3).await;
    update_payments(
        &shop,
        "UPDATE prices SET amount = 10.5 WHERE store_id = $1::uuid",
        "UPDATE prices SET amount = 105000 WHERE store_id = ?",
    )
    .await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    let (_, paid) = as_store(&shop, "POST", &format!("/carts/{cart_id}/payments"), &token, Some(serde_json::json!({}))).await;
    assert_eq!(paid["amount"], "10.50");
    let (_, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(placed["order"]["payment_status"], "authorized");
    assert_eq!(placed["order"]["payments"][0]["amount"], "10.50");
    let id = placed["order"]["id"].as_str().unwrap();
    let (_, staff) = as_admin(&shop, "GET", &format!("/orders/{id}/payments"), None).await;
    assert_eq!(staff["data"][0]["amount"], "10.50");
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

// Several workers let the concurrent completes truly interleave.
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
    let (_, cart) = call(shop.app.clone(), "GET", &format!("/api/v1/store/carts/{cart_id}"), &guest(shop, token), None).await;
    let line = cart["items"][0]["id"].as_str().expect("line");
    let edits = [
        (
            "PATCH",
            format!("/api/v1/store/carts/{cart_id}/items/{line}"),
            guest(shop, token),
            serde_json::json!({ "quantity": 2 }),
        ),
        (
            "DELETE",
            format!("/api/v1/store/carts/{cart_id}/items/{line}"),
            guest(shop, token),
            serde_json::json!({}),
        ),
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
    // Drop the domain future itself, as a crash would; the API never cancels completion.
    let ctx = TenantContext::new(shop.store_id, "test");
    let running = ecom_checkout::complete(
        &shop.kernel_db,
        &shop.ports,
        &ctx,
        Uuid::parse_str(&cart_id).unwrap(),
        Some(&token),
        None,
        None,
    );
    tokio::select! {
        done = running => panic!("complete returned while the claim was in flight: {done:?}"),
        () = await_draft(&shop, &[]) => {}
    }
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

async fn begin(shop: &Shop) -> ecom_kernel::Tx {
    shop.kernel_db
        .begin(&TenantContext::new(shop.store_id, "test"))
        .await
        .expect("begin")
}

async fn eventually(shop: &Shop, table: &str, filter: &str, wanted: u64) {
    for _ in 0..500 {
        if count(shop, table, filter).await == wanted {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{table} where {filter} never reached {wanted}");
}

#[tokio::test]
async fn guest_and_customer_completions_share_a_pool() {
    let (shop, _) = fake_shop("mixed@example.com", "Mixed Shop").await;
    let variant = live_variant(&shop, "Mixed Tote", 20).await;
    let access = customer(&shop).await;
    let mut carts = Vec::new();
    for member in [false, true, false] {
        let (cart_id, token) = fill_cart(&shop, variant, 1).await;
        pay(&shop, &cart_id, &token, false).await;
        if member {
            let mut headers = guest(&shop, &token);
            headers.push(("authorization", format!("Bearer {access}")));
            let path = format!("/api/v1/store/carts/{cart_id}/associate");
            let (status, body) = call(
                shop.app.clone(),
                "POST",
                &path,
                &headers,
                Some(serde_json::json!({})),
            )
            .await;
            assert_eq!(status, 200, "{body}");
        }
        carts.push((cart_id, token));
    }

    // One transaction pins a single connection, so every insert reuses one prepared statement.
    let mut tx = begin(&shop).await;
    for (cart_id, _) in &carts {
        ecom_orders::create_from_cart(&mut tx, Uuid::parse_str(cart_id).unwrap())
            .await
            .expect("draft");
    }
    tx.rollback().await.expect("rollback");

    for (cart_id, token) in &carts {
        let (status, placed) = complete(&shop, cart_id, token).await;
        assert_eq!(status, 200, "{placed}");
    }
    assert_eq!(count(&shop, "orders", "customer_id IS NOT NULL").await, 1);
    assert_eq!(count(&shop, "orders", "status = 'placed'").await, 3);
}

async fn unreserved_cart(shop: &Shop, variants: &[Uuid]) -> (String, String) {
    let (cart_id, token) = create_cart(shop).await;
    for &variant in variants {
        let (status, added) = add_item(shop, &cart_id, &token, variant, 1).await;
        assert_eq!(status, 200, "{added}");
    }
    (cart_id, token)
}

fn enter_checkout(shop: &Shop, cart: &(String, String), method: &str) -> Complete {
    let app = shop.app.clone();
    let path = format!("/api/v1/store/carts/{}", cart.0);
    let headers = guest(shop, &cart.1);
    let body = serde_json::json!({
        "email": "buyer@example.com",
        "delivery_method_id": method,
        "shipping_address": { "address1": "1 Main", "city": "Austin", "country_code": "US" }
    });
    tokio::spawn(async move { call(app, "PATCH", &path, &headers, Some(body)).await })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_edits_and_completes_across_carts_do_not_deadlock() {
    let (shop, _) = fake_shop("lock-order@example.com", "Lock Order Shop").await;
    let mut variants = Vec::new();
    for name in ["North", "South", "East"] {
        variants.push(live_variant(&shop, name, 500).await);
    }
    variants.sort();
    let reversed: Vec<Uuid> = variants.iter().rev().copied().collect();
    let method = default_method(&shop).await;
    let postgres = ecom_test_support::test_dialect() == ecom_db::Dialect::Postgres;
    for round in 0..4 {
        let buyer = unreserved_cart(&shop, &variants).await;
        let (status, body) = enter_checkout(&shop, &buyer, &method).await.unwrap();
        assert_eq!(status, 200, "{body}");
        pay(&shop, &buyer.0, &buyer.1, false).await;
        // A paid draft goes straight to allocation when completed.
        let mut tx = begin(&shop).await;
        ecom_orders::create_from_cart(&mut tx, Uuid::parse_str(&buyer.0).unwrap())
            .await
            .expect("draft");
        tx.conn()
            .execute_raw(sql_for(
                &tx,
                "UPDATE payments SET status = 'pending' WHERE store_id = $1::uuid AND status = 'checkout'",
                "UPDATE payments SET status = 'pending' WHERE store_id = ? AND status = 'checkout'",
            ))
            .await
            .expect("paid");
        tx.commit().await.expect("commit");
        let held = unreserved_cart(&shop, &variants).await;
        let (status, body) = enter_checkout(&shop, &held, &method).await.unwrap();
        assert_eq!(status, 200, "{body}");
        let forward = unreserved_cart(&shop, &variants).await;
        let backward = unreserved_cart(&shop, &reversed).await;
        let running = [
            enter_checkout(&shop, &backward, &method),
            spawn_complete(&shop, &buyer.0, &buyer.1),
            enter_checkout(&shop, &forward, &method),
            enter_checkout(&shop, &held, &method),
        ];
        for request in running {
            let (status, body) = request.await.unwrap();
            assert_eq!(status, 200, "round {round}: {body}");
        }
    }
    assert_eq!(count(&shop, "stock_levels", "reserved_count = 12").await, 3);
    assert_eq!(
        count(&shop, "stock_reservations", "cart_id IS NOT NULL").await,
        36
    );

    // Replacing holds drops the ones no longer wanted, and release frees the rest.
    let (cart_id, token) = unreserved_cart(&shop, &reversed).await;
    let (status, body) = enter_checkout(&shop, &(cart_id.clone(), token), &method)
        .await
        .unwrap();
    assert_eq!(status, 200, "{body}");
    let cart = Uuid::parse_str(&cart_id).unwrap();
    if postgres {
        // Holding only higher levels, then reserving a lower one, must still lock the lowest first.
        let mut tx = begin(&shop).await;
        let higher: Vec<_> = reversed[..2]
            .iter()
            .map(|&variant_id| ecom_kernel::ports::dto::StockLine {
                variant_id,
                quantity: 1,
                location_id: None,
            })
            .collect();
        shop.ports
            .inventory
            .release(&mut tx, cart)
            .await
            .expect("release");
        shop.ports
            .inventory
            .reserve(&mut tx, cart, &higher)
            .await
            .expect("higher");
        tx.commit().await.expect("commit");
        let mut tx = begin(&shop).await;
        let lowest = [ecom_kernel::ports::dto::StockLine {
            variant_id: variants[0],
            quantity: 1,
            location_id: None,
        }];
        let holder = begin(&shop).await;
        holder
            .conn()
            .execute_unprepared(&format!(
                "SELECT id FROM stock_levels WHERE store_id = '{}' AND variant_id = '{}' FOR UPDATE",
                shop.store_id, variants[0]
            ))
            .await
            .expect("hold lowest");
        let reserving = {
            let inventory = shop.ports.inventory.clone();
            tokio::spawn(async move {
                inventory
                    .reserve(&mut tx, cart, &lowest)
                    .await
                    .expect("reserve");
                tx.rollback().await.expect("rollback");
            })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!reserving.is_finished());
        for variant in &variants[1..] {
            holder
                .conn()
                .execute_unprepared(&format!(
                    "SELECT id FROM stock_levels WHERE store_id = '{}' AND variant_id = '{variant}' FOR UPDATE NOWAIT",
                    shop.store_id
                ))
                .await
                .expect("higher levels stay unlocked while waiting for a lower one");
        }
        holder.rollback().await.expect("rollback");
        reserving.await.unwrap();
    }
    let mut tx = begin(&shop).await;
    let keep = [ecom_kernel::ports::dto::StockLine {
        variant_id: variants[0],
        quantity: 1,
        location_id: None,
    }];
    shop.ports
        .inventory
        .reserve(&mut tx, cart, &keep)
        .await
        .expect("reserve");
    tx.commit().await.expect("commit");
    assert_eq!(
        count(&shop, "stock_reservations", "cart_id IS NOT NULL").await,
        37
    );
    let mut tx = begin(&shop).await;
    shop.ports
        .inventory
        .release(&mut tx, cart)
        .await
        .expect("release");
    tx.commit().await.expect("commit");
    assert_eq!(count(&shop, "stock_levels", "reserved_count = 12").await, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn completion_finishes_after_the_client_disconnects() {
    use std::sync::atomic::Ordering;
    use tokio::io::AsyncWriteExt;
    let (shop, provider) = fake_shop("disconnect@example.com", "Disconnect Shop").await;
    let variant = live_variant(&shop, "Disconnect Tote", 5).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = shop.app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    for key in [Some("dropped-complete"), None] {
        let (cart_id, token) = fill_cart(&shop, variant, 1).await;
        pay(&shop, &cart_id, &token, false).await;
        let path = format!("/api/v1/store/carts/{cart_id}/complete");
        let before = provider.calls.lock().unwrap().len();
        provider.blocked.store(true, Ordering::SeqCst);
        let idem = key
            .map(|key| format!("idempotency-key: {key}\r\n"))
            .unwrap_or_default();
        let request = format!(
            "POST {path} HTTP/1.1\r\nhost: localhost\r\nx-ecom-api-key: {}\r\n\
             x-ecom-cart-token: {token}\r\n{idem}content-type: application/json\r\n\
             content-length: 2\r\n\r\n{{}}",
            shop.publishable
        );
        let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
        conn.write_all(request.as_bytes()).await.unwrap();
        eventually(&shop, "payments", "status = 'processing'", 1).await;
        while provider.calls.lock().unwrap().len() == before {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(conn);
        // Give the server time to notice the closed connection.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let placed = count(&shop, "orders", "status = 'placed'").await;
        provider.blocked.store(false, Ordering::SeqCst);
        eventually(&shop, "orders", "status = 'placed'", placed + 1).await;
        assert_eq!(provider.calls.lock().unwrap().len(), before + 1);

        if let Some(key) = key {
            eventually(&shop, "idempotency_keys", "status = 'completed'", 1).await;
            let mut builder = axum::http::Request::builder()
                .method("POST")
                .uri(&path)
                .header("content-type", "application/json")
                .header("idempotency-key", key);
            for (name, value) in guest(&shop, &token) {
                builder = builder.header(name, value);
            }
            let response = shop
                .app
                .clone()
                .oneshot(builder.body(axum::body::Body::from("{}")).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            assert_eq!(response.headers()["idempotent-replayed"], "true");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_first_orders_of_a_store_get_distinct_numbers() {
    let (shop, _) = fake_shop("numbers@example.com", "Numbers Shop").await;
    let variant = live_variant(&shop, "Numbers Tote", 50).await;
    assert_eq!(count(&shop, "number_sequences", "1 = 1").await, 0);

    // Keep each draft's transaction open so the first inserts overlap.
    let mut drafts = Vec::new();
    for _ in 0..4 {
        let (cart_id, _) = create_cart(&shop).await;
        drafts.push(Uuid::parse_str(&cart_id).unwrap());
    }
    let racing: Vec<_> = drafts
        .into_iter()
        .map(|cart| {
            let db = shop.kernel_db.clone();
            let ctx = TenantContext::new(shop.store_id, "test");
            tokio::spawn(async move {
                let mut tx = db.begin(&ctx).await.expect("begin");
                ecom_orders::create_from_cart(&mut tx, cart)
                    .await
                    .expect("draft");
                tokio::time::sleep(Duration::from_millis(50)).await;
                tx.commit().await.expect("commit");
            })
        })
        .collect();
    for draft in racing {
        draft.await.unwrap();
    }
    assert_eq!(count(&shop, "number_sequences", "value = 1004").await, 1);
    update_payments(
        &shop,
        "DELETE FROM orders WHERE store_id = $1::uuid",
        "DELETE FROM orders WHERE store_id = ?",
    )
    .await;
    update_payments(
        &shop,
        "DELETE FROM number_sequences WHERE store_id = $1::uuid",
        "DELETE FROM number_sequences WHERE store_id = ?",
    )
    .await;

    let mut carts = Vec::new();
    for _ in 0..6 {
        let (cart_id, token) = fill_cart(&shop, variant, 1).await;
        pay(&shop, &cart_id, &token, false).await;
        carts.push((cart_id, token));
    }
    let running: Vec<_> = carts
        .iter()
        .map(|(cart_id, token)| spawn_complete(&shop, cart_id, token))
        .collect();
    let mut numbers = std::collections::BTreeSet::new();
    for request in running {
        let (status, placed) = request.await.unwrap();
        assert_eq!(status, 200, "{placed}");
        numbers.insert(placed["order"]["number"].as_str().unwrap().to_string());
    }
    let expected: std::collections::BTreeSet<String> =
        (1001..1007).map(|n| format!("R{n}")).collect();
    assert_eq!(numbers, expected);
}

/// Orders that can interfere with one `for_cart` lookup of a completion.
/// The `for_cart` lookup under the cart lock of an open cart's completion.
/// Refreshing totals looks six times and preflight once.
const LOCKED_LOOKUP: usize = 7;

struct InterferingOrders {
    lookups: std::sync::atomic::AtomicUsize,
    at: usize,
    interfere: Interference,
    looked_up: Option<Arc<std::sync::atomic::AtomicUsize>>,
}

enum Interference {
    None,
    MissingDraft,
    Decline,
    Archive,
    DropPromotions,
}

#[async_trait::async_trait]
impl ecom_kernel::ports::OrderPort for InterferingOrders {
    async fn create_from_cart(
        &self,
        tx: &mut ecom_kernel::Tx,
        cart: &ecom_kernel::ports::dto::PurchaseView,
    ) -> Result<ecom_kernel::ports::dto::PlacedOrders, ecom_kernel::ports::dto::WorkflowError> {
        ecom_orders::Orders.create_from_cart(tx, cart).await
    }

    async fn for_cart(
        &self,
        tx: &ecom_kernel::Tx,
        cart: Uuid,
    ) -> Result<Option<ecom_kernel::ports::dto::PlacedOrders>, ecom_kernel::ports::dto::WorkflowError>
    {
        use std::sync::atomic::Ordering;
        let lookup = self.lookups.fetch_add(1, Ordering::SeqCst);
        if lookup == self.at {
            match self.interfere {
                Interference::None => {}
                Interference::MissingDraft => {
                    return Ok(Some(ecom_kernel::ports::dto::PlacedOrders::one(
                        Uuid::now_v7(),
                    )));
                }
                Interference::DropPromotions => {
                    tx.conn()
                        .execute_raw(sql_for(
                            tx,
                            "UPDATE promotions SET expires_at = starts_at WHERE store_id = $1::uuid",
                            "UPDATE promotions SET expires_at = starts_at WHERE store_id = ?",
                        ))
                        .await
                        .expect("drop promotions");
                }
                Interference::Archive => {
                    tx.conn()
                        .execute_raw(sql_for(
                            tx,
                            "UPDATE products SET status = 'archived' WHERE store_id = $1::uuid",
                            "UPDATE products SET status = 'archived' WHERE store_id = ?",
                        ))
                        .await
                        .expect("archive");
                }
                Interference::Decline => {
                    // Stands in for a sibling whose attempt failed before this lock was taken.
                    tx.conn()
                        .execute_raw(sql_for(
                            tx,
                            "UPDATE payments SET status = 'failed', attempt = attempt + 1 WHERE store_id = $1::uuid",
                            "UPDATE payments SET status = 'failed', attempt = attempt + 1 WHERE store_id = ?",
                        ))
                        .await
                        .expect("decline");
                }
            }
        }
        if lookup == 0 {
            if let Some(seen) = &self.looked_up {
                seen.fetch_add(1, Ordering::SeqCst);
            }
        }
        ecom_orders::Orders.for_cart(tx, cart).await
    }

    async fn complete(
        &self,
        tx: &mut ecom_kernel::Tx,
        id: Uuid,
    ) -> Result<ecom_kernel::ports::dto::PlacedOrders, ecom_kernel::ports::dto::WorkflowError> {
        ecom_orders::Orders.complete(tx, id).await
    }

    async fn order(
        &self,
        tx: &ecom_kernel::Tx,
        id: Uuid,
    ) -> Result<ecom_kernel::ports::dto::PurchaseView, ecom_kernel::ports::dto::WorkflowError> {
        ecom_orders::Orders.order(tx, id).await
    }
}

fn interfering(shop: &Shop, orders: InterferingOrders) -> ecom_kernel::Ports {
    let mut ports = shop.ports.clone();
    ports.order = Arc::new(orders);
    ports
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn burst_of_completes_charges_a_declined_payment_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (shop, provider) = fake_shop("burst@example.com", "Burst Shop").await;
    let variant = live_variant(&shop, "Burst Tote", 10).await;
    let ctx = TenantContext::new(shop.store_id, "test");

    // Pause between preflight and the lock while a sibling attempt is declined.
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let ports = interfering(
        &shop,
        InterferingOrders {
            lookups: AtomicUsize::new(0),
            at: LOCKED_LOOKUP,
            interfere: Interference::Decline,
            looked_up: None,
        },
    );
    let err = ecom_checkout::complete(
        &shop.kernel_db,
        &ports,
        &ctx,
        Uuid::parse_str(&cart_id).unwrap(),
        Some(&token),
        None,
        None,
    )
    .await
    .expect_err("overlapped decline");
    assert_eq!(err.code, "payment_failed");
    assert_eq!(provider.calls.lock().unwrap().len(), 0);

    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    provider.decline.store(true, Ordering::SeqCst);
    provider.blocked.store(true, Ordering::SeqCst);
    let preflighted = Arc::new(AtomicUsize::new(0));
    let burst: Vec<_> = (0..3)
        .map(|_| {
            let ports = interfering(
                &shop,
                InterferingOrders {
                    lookups: AtomicUsize::new(0),
                    at: 0,
                    interfere: Interference::None,
                    looked_up: Some(preflighted.clone()),
                },
            );
            let (db, ctx, token) = (shop.kernel_db.clone(), ctx.clone(), token.clone());
            let cart = Uuid::parse_str(&cart_id).unwrap();
            tokio::spawn(async move {
                ecom_checkout::complete(&db, &ports, &ctx, cart, Some(&token), None, None).await
            })
        })
        .collect();
    // Every request of the burst has started before the provider answers.
    while preflighted.load(Ordering::SeqCst) < 3 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    provider.blocked.store(false, Ordering::SeqCst);
    for request in burst {
        let err = request.await.unwrap().expect_err("declined");
        assert_eq!(err.code, "payment_failed");
    }
    assert_eq!(provider.calls.lock().unwrap().len(), 1);

    // A later retry is a new attempt.
    provider.decline.store(false, Ordering::SeqCst);
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(provider.calls.lock().unwrap().len(), 2);
}

async fn expire_holds(shop: &Shop) {
    update_payments(
        shop,
        "UPDATE stock_reservations SET expires_at = now() - interval '1 minute' WHERE store_id = $1::uuid",
        "UPDATE stock_reservations SET expires_at = datetime('now', '-1 minute') WHERE store_id = ?",
    )
    .await;
}

#[tokio::test]
async fn expired_cart_holds_free_their_stock() {
    let (shop, _) = fake_shop("expiry@example.com", "Expiry Shop").await;
    let variant = live_variant(&shop, "Expiry Tote", 1).await;
    let ctx = TenantContext::new(shop.store_id, "test");
    let query = [ecom_kernel::ports::dto::StockQuery {
        variant_id: variant,
        quantity: 1,
    }];

    let (stale, stale_token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &stale, &stale_token, false).await;
    let held = shop
        .ports
        .inventory
        .availability(&ctx, &query)
        .await
        .unwrap();
    assert_eq!(held[0].available, 0);
    expire_holds(&shop).await;
    let freed = shop
        .ports
        .inventory
        .availability(&ctx, &query)
        .await
        .unwrap();
    assert_eq!(freed[0].available, 1);

    // Another cart can take the unit, and locking the level removes the expired hold.
    let (other, _) = fill_cart(&shop, variant, 1).await;
    assert_eq!(
        count(&shop, "stock_reservations", "cart_id IS NOT NULL").await,
        1
    );
    assert_eq!(count(&shop, "stock_levels", "reserved_count = 1").await, 1);

    // The cart whose own hold expired is judged on what is left.
    let (status, short) = complete(&shop, &stale, &stale_token).await;
    assert_eq!(status, 422, "{short}");
    expire_holds(&shop).await;
    let (status, placed) = complete(&shop, &stale, &stale_token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(allocated_count(&shop, variant).await, 1);
    assert_eq!(count(&shop, "stock_levels", "reserved_count = 0").await, 1);
    assert_eq!(
        count(&shop, "stock_reservations", "cart_id IS NOT NULL").await,
        0
    );

    // Order allocations survive expiry, and cancel still releases them.
    expire_holds(&shop).await;
    let mut tx = begin(&shop).await;
    let line = [ecom_kernel::ports::dto::StockLine {
        variant_id: variant,
        quantity: 1,
        location_id: None,
    }];
    let err = shop
        .ports
        .inventory
        .reserve(&mut tx, Uuid::parse_str(&other).unwrap(), &line)
        .await
        .expect_err("still allocated");
    assert_eq!(err.code, "insufficient_stock");
    tx.commit().await.expect("commit");
    assert_eq!(
        count(&shop, "stock_reservations", "order_id IS NOT NULL").await,
        1
    );
    let order_id = placed["order"]["id"].as_str().unwrap();
    let (status, canceled) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/orders/{order_id}/cancel"),
        &guest(&shop, &stale_token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{canceled}");
    assert_eq!(allocated_count(&shop, variant).await, 0);

    // Releasing an expired hold frees it once.
    let (rest, _) = fill_cart(&shop, variant, 1).await;
    expire_holds(&shop).await;
    let mut tx = begin(&shop).await;
    shop.ports
        .inventory
        .release(&mut tx, Uuid::parse_str(&rest).unwrap())
        .await
        .expect("release");
    tx.commit().await.expect("commit");
    assert_eq!(count(&shop, "stock_levels", "reserved_count = 0").await, 1);
}

#[tokio::test]
async fn checkout_counts_only_default_location_stock() {
    let (shop, _) = fake_shop("locations@example.com", "Locations Shop").await;
    let variant = live_variant(&shop, "Located Tote", 1).await;
    let (status, other) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/stock_locations",
        &admin(&shop),
        Some(serde_json::json!({ "name": "Annex" })),
    )
    .await;
    assert_eq!(status, 201, "{other}");
    let (status, body) = call(
        shop.app.clone(),
        "POST",
        "/api/v1/admin/stock_levels/bulk_upsert",
        &admin(&shop),
        Some(serde_json::json!({ "stock_levels": [
            { "variant_id": variant, "stock_location_id": other["id"], "count_on_hand": 10 }
        ] })),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let (cart_id, token) = create_cart(&shop).await;
    let (status, refused) = add_item(&shop, &cart_id, &token, variant, 2).await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["error"]["code"], "out_of_stock");

    // Stock leaving the default location after checkout began stops completion before payment.
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let mut tx = begin(&shop).await;
    let location = shop
        .ports
        .inventory
        .ensure_default_location(&mut tx, None, "")
        .await
        .unwrap();
    shop.ports
        .inventory
        .upsert_levels(
            &mut tx,
            &[ecom_kernel::ports::dto::LevelUpsert {
                variant_id: variant,
                location_id: location,
                count_on_hand: 0,
            }],
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let (status, short) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 422, "{short}");
    assert_eq!(short["error"]["code"], "checkout_incomplete", "{short}");
    assert_eq!(count(&shop, "orders", "status = 'placed'").await, 0);
}

#[tokio::test]
async fn untracked_variants_check_out_without_holds() {
    let (shop, _) = fake_shop("untracked@example.com", "Untracked Shop").await;
    let variant = live_variant(&shop, "Untracked Tote", 0).await;
    update_payments(
        &shop,
        "UPDATE variants SET track_inventory = FALSE WHERE store_id = $1::uuid",
        "UPDATE variants SET track_inventory = 0 WHERE store_id = ?",
    )
    .await;
    placed_order(&shop, variant, 3).await;
    assert_eq!(count(&shop, "stock_reservations", "1 = 1").await, 0);
    assert_eq!(allocated_count(&shop, variant).await, 0);
}

#[tokio::test]
async fn admin_cancel_marks_its_idempotency_claim_committed() {
    let (shop, _) = fake_shop("admin-key@example.com", "Admin Key Shop").await;
    let variant = live_variant(&shop, "Admin Key Tote", 3).await;
    let (order_id, _) = placed_order(&shop, variant, 1).await;
    let owner = sea_orm::Database::connect(shop._db.owner_url())
        .await
        .expect("owner");
    match ecom_test_support::test_dialect() {
        ecom_db::Dialect::Postgres => {
            owner
                .execute_unprepared(
                    "CREATE FUNCTION keep_committed() RETURNS trigger AS $$ BEGIN \
                     RAISE EXCEPTION 'claim was not committed'; END $$ LANGUAGE plpgsql; \
                     CREATE TRIGGER keep_committed BEFORE UPDATE ON idempotency_keys FOR EACH ROW \
                     WHEN (NEW.status = 'completed' AND OLD.status = 'in_progress') \
                     EXECUTE FUNCTION keep_committed();",
                )
                .await
                .expect("trigger");
        }
        ecom_db::Dialect::Sqlite => {
            owner
                .execute_unprepared(
                    "CREATE TRIGGER keep_committed BEFORE UPDATE ON idempotency_keys \
                     WHEN NEW.status = 'completed' AND OLD.status = 'in_progress' \
                     BEGIN SELECT RAISE(ABORT, 'claim was not committed'); END;",
                )
                .await
                .expect("trigger");
        }
    }
    owner.close().await.expect("close");
    let mut headers = admin(&shop);
    headers.push(("idempotency-key", "admin-cancel".into()));
    let (status, canceled) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/admin/orders/{order_id}/cancel"),
        &headers,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{canceled}");
    assert_eq!(
        count(&shop, "idempotency_keys", "status = 'completed'").await,
        1
    );
}

#[tokio::test]
async fn preflight_tolerates_a_discarded_draft() {
    let (shop, _) = fake_shop("discarded@example.com", "Discarded Shop").await;
    let variant = live_variant(&shop, "Discarded Tote", 3).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let ports = interfering(
        &shop,
        InterferingOrders {
            lookups: Default::default(),
            at: LOCKED_LOOKUP - 1,
            interfere: Interference::MissingDraft,
            looked_up: None,
        },
    );
    let placed = ecom_checkout::complete(
        &shop.kernel_db,
        &ports,
        &TenantContext::new(shop.store_id, "test"),
        Uuid::parse_str(&cart_id).unwrap(),
        Some(&token),
        None,
        None,
    )
    .await
    .expect("complete");
    assert_eq!(placed.status, "placed");
}

async fn cart_of(shop: &Shop, cart_id: &str, token: &str) -> serde_json::Value {
    let (status, cart) = call(shop.app.clone(), "GET", &format!("/api/v1/store/carts/{cart_id}"), &guest(shop, token), None).await;
    assert_eq!(status, 200, "{cart}");
    cart
}

async fn as_admin(shop: &Shop, method: &str, path: &str, body: Option<serde_json::Value>) -> (u16, serde_json::Value) {
    call(shop.app.clone(), method, &format!("/api/v1/admin{path}"), &admin(shop), body).await
}

async fn as_store(shop: &Shop, method: &str, path: &str, token: &str, body: Option<serde_json::Value>) -> (u16, serde_json::Value) {
    call(shop.app.clone(), method, &format!("/api/v1/store{path}"), &guest(shop, token), body).await
}

#[tokio::test]
async fn cart_reads_report_completion_and_unknown_outcomes() {
    let (shop, provider) = fake_shop("reads@example.com", "Reads Shop").await;
    let variant = live_variant(&shop, "Reads Tote", 5).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    let (status, paid) = as_store(
        &shop,
        "POST",
        &format!("/carts/{cart_id}/payments"),
        &token,
        Some(serde_json::json!({ "provider_data": { "outcome": "unknown" } })),
    )
    .await;
    assert_eq!(status, 201, "{paid}");
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(provider.calls.lock().unwrap()[0]["provider_data"], serde_json::json!({}));
    let cart = cart_of(&shop, &cart_id, &token).await;
    assert!(cart["completed_at"].as_str().unwrap().ends_with('Z'), "{cart}");
    assert_eq!(cart["order_id"], placed["order"]["id"]);
    assert_eq!(cart["payments"][0]["status"], "pending");

    let product = cart["items"][0]["product_id"].as_str().unwrap().to_string();
    let other = live_variant(&shop, "Gone Tote", 5).await;
    let (gone_id, gone_token) = fill_cart(&shop, other, 1).await;
    pay(&shop, &gone_id, &gone_token, false).await;
    let gone = cart_of(&shop, &gone_id, &gone_token).await["items"][0]["product_id"].as_str().unwrap().to_string();
    for id in [&product, &gone] {
        let (status, out) = as_admin(&shop, "DELETE", &format!("/products/{id}"), None).await;
        assert!(status < 300, "{out}");
    }
    let (_, read) = as_store(&shop, "GET", &format!("/carts/{cart_id}"), &token, None).await;
    assert_eq!(read, cart);
    let (status, refused) = complete(&shop, &gone_id, &gone_token).await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["error"]["code"], "checkout_incomplete");
    assert_eq!(refused["error"]["details"]["requirements"][0]["code"], "not_orderable");
    assert_eq!(provider.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn unknown_outcome_shows_on_the_cart_read() {
    let shop = shop("unknownread@example.com", "Unknown Read").await;
    let variant = live_variant(&shop, "Unknown Tote", 2).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, true).await;
    let (status, out) = complete(&shop, &cart_id, &token).await;
    assert_eq!(out["error"]["code"], "provider_outcome_unknown", "{status} {out}");
    let cart = cart_of(&shop, &cart_id, &token).await;
    let payment = &cart["payments"][0];
    assert_eq!(payment["status"], "processing");
    assert_eq!(payment["outcome_unknown"], true);
    assert!(payment.get("provider_data").is_none() && payment.get("metadata").is_none());
    assert!(cart["order_id"].is_null());

    let (_, listed) = as_admin(&shop, "GET", "/orders", None).await;
    let draft = &listed["data"][0];
    assert_eq!(draft["status"], "draft", "{listed}");
    assert_eq!(draft["payment_status"], "processing");
    let id = draft["id"].as_str().unwrap();
    let (status, detail) = as_admin(&shop, "GET", &format!("/orders/{id}"), None).await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["payment_status"], "processing");
    let (status, payments) = as_admin(&shop, "GET", &format!("/orders/{id}/payments"), None).await;
    assert_eq!(status, 200, "{payments}");
    assert_eq!(payments["data"][0]["status"], "processing");
    assert_eq!(payments["data"][0]["outcome_unknown"], true);
    assert_eq!(payments["data"][0]["payment_method"]["name"], "Pay later");
    assert_eq!(as_store(&shop, "GET", &format!("/orders/{id}"), &token, None).await.0, 404);
}

#[tokio::test]
async fn orders_show_lines_totals_and_payments() {
    let (shop, _) = fake_shop("orders@example.com", "Orders Shop").await;
    let variant = live_variant(&shop, "Order Tote", 5).await;
    let (_, products) = as_admin(&shop, "GET", "/products", None).await;
    let product = products["data"][0]["id"].as_str().expect("product").to_string();
    let (_, size) = as_admin(&shop, "POST", "/option_types", Some(serde_json::json!({"label": "Size", "values": ["M"]}))).await;
    let (status, out) = as_admin(
        &shop,
        "PATCH",
        &format!("/products/{product}/variants/{variant}"),
        Some(serde_json::json!({"options": [{"option_type_id": size["id"], "option_value_id": size["values"][0]["id"]}]})),
    )
    .await;
    assert_eq!(status, 200, "{out}");

    let (cart_id, token) = fill_cart(&shop, variant, 2).await;
    pay(&shop, &cart_id, &token, false).await;
    pay(&shop, &cart_id, &token, false).await;
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    let order = &placed["order"];
    let id = order["id"].as_str().unwrap().to_string();
    assert_eq!(order["items"][0]["options_text"], "Size: M");
    assert_eq!(order["items"][0]["amount"], "36.00");
    assert_eq!(order["item_total"], "36.00");
    assert_eq!(order["delivery_total"], "0.00");
    assert_eq!(order["discount_total"], "0.00");
    assert_eq!(order["additional_tax_total"], "0.00");
    assert!(order["completed_at"].is_string() && order["created_at"].is_string());
    assert!(order["canceled_at"].is_null());
    assert_eq!(order["payments"].as_array().unwrap().len(), 1, "{order}");
    let path = format!("/orders/{id}");
    assert_eq!(&as_store(&shop, "GET", &path, &token, None).await.1, order);

    // A draft with no payment in flight stays hidden.
    let (other_id, other_token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &other_id, &other_token, false).await;
    let mut tx = begin(&shop).await;
    let hidden = ecom_orders::create_from_cart(&mut tx, Uuid::parse_str(&other_id).unwrap()).await.unwrap().order_id;
    tx.commit().await.unwrap();
    assert_eq!(as_admin(&shop, "GET", &format!("/orders/{hidden}"), None).await.0, 404);
    assert_eq!(as_admin(&shop, "GET", &format!("/orders/{hidden}/payments"), None).await.0, 404);
    assert_eq!(as_store(&shop, "GET", &format!("/orders/{hidden}"), &other_token, None).await.0, 404);

    let (_, listed) = as_admin(&shop, "GET", "/orders", None).await;
    assert_eq!(listed["data"].as_array().unwrap().len(), 1, "{listed}");
    let row = &listed["data"][0];
    assert_eq!(row["fulfillment_status"], "unfulfilled");
    assert_eq!(row["item_total"], "36.00");
    assert_eq!(row["completed_at"], order["completed_at"]);
    let (_, detail) = as_admin(&shop, "GET", &path, None).await;
    assert_eq!(detail["items"], order["items"]);
    assert!(detail.get("payments").is_none());
    let (_, payments) = as_admin(&shop, "GET", &format!("{path}/payments"), None).await;
    let mut staff_view = payments["data"][0].clone();
    for key in ["can_capture", "can_void", "refundable_amount", "needs_review"] {
        assert!(staff_view.as_object_mut().unwrap().remove(key).is_some(), "{key}");
    }
    assert_eq!(staff_view, order["payments"][0]);
    assert_eq!(payments["data"][0]["status"], "pending");

    let (status, out) = as_admin(&shop, "DELETE", &format!("/products/{product}"), None).await;
    assert!(status < 300, "{out}");
    assert_eq!(&as_store(&shop, "GET", &path, &token, None).await.1, order);
    let (status, canceled) = as_store(&shop, "POST", &format!("{path}/cancel"), &token, None).await;
    assert_eq!(status, 200, "{canceled}");
    assert_eq!(canceled["items"], order["items"]);
    assert!(canceled["canceled_at"].is_string());
    assert_eq!(canceled["payments"][0]["status"], "void");
    assert_eq!(canceled["payments"].as_array().unwrap().len(), 1);
    assert_eq!(allocated_count(&shop, variant).await, 0);

    update_payments(
        &shop,
        r#"UPDATE roles SET is_owner = FALSE, permissions = '["read_orders"]'::jsonb WHERE store_id = $1::uuid"#,
        r#"UPDATE roles SET is_owner = 0, permissions = '["read_orders"]' WHERE store_id = ?"#,
    )
    .await;
    let (status, detail) = as_admin(&shop, "GET", &path, None).await;
    assert_eq!(status, 200, "{detail}");
    assert!(detail.get("payments").is_none());
    assert_eq!(as_admin(&shop, "GET", &format!("{path}/payments"), None).await.0, 403);
}

fn spawn_store(shop: &Shop, method: &'static str, path: String, token: &str, key: Option<&str>, body: Option<serde_json::Value>) -> Complete {
    let app = shop.app.clone();
    let mut headers = guest(shop, token);
    if let Some(key) = key {
        headers.push(("idempotency-key", key.to_string()));
    }
    tokio::spawn(async move { call(app, method, &format!("/api/v1/store{path}"), &headers, body).await })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn line_edits_race_completion_and_cancellation() {
    let (shop, _) = fake_shop("racelines@example.com", "Race Lines").await;
    let first = live_variant(&shop, "Race A", 100).await;
    let second = live_variant(&shop, "Race B", 100).await;
    let mut placed_ids = Vec::new();
    for round in 0..8 {
        let (cart_id, token) = fill_cart(&shop, first, 2).await;
        let (_, cart) = add_item(&shop, &cart_id, &token, second, 2).await;
        pay(&shop, &cart_id, &token, false).await;
        let line = cart["items"][round % 2]["id"].as_str().unwrap();
        let path = format!("/carts/{cart_id}/items/{line}");
        let edit = match round % 3 {
            0 => spawn_store(&shop, "DELETE", path, &token, None, None),
            1 => spawn_store(&shop, "PATCH", path, &token, None, Some(serde_json::json!({"quantity": 3}))),
            _ => spawn_store(&shop, "PATCH", path, &token, None, Some(serde_json::json!({"quantity": 1}))),
        };
        let done = spawn_complete(&shop, &cart_id, &token);
        let cancels: Vec<_> = placed_ids
            .drain(..)
            .map(|(id, token): (String, String)| spawn_store(&shop, "POST", format!("/orders/{id}/cancel"), &token, None, None))
            .collect();
        let (edited, out) = edit.await.unwrap();
        assert!(matches!(edited, 200 | 409), "{edited} {out}");
        let (mut status, mut placed) = done.await.unwrap();
        if status == 409 {
            assert_eq!(placed["error"]["code"], "cart_changed", "{placed}");
            (status, placed) = complete(&shop, &cart_id, &token).await;
        }
        assert_eq!(status, 200, "{placed}");
        for cancel in cancels {
            let (status, out) = cancel.await.unwrap();
            assert_eq!(status, 200, "{out}");
            assert_eq!(out["payments"][0]["status"], "void");
        }
        let cart = cart_of(&shop, &cart_id, &token).await;
        let order = &placed["order"];
        assert_eq!(order["total"], cart["total"]);
        assert_eq!(order["payments"][0]["amount"], cart["total"]);
        assert_eq!(order["items"].as_array().unwrap().len(), cart["items"].as_array().unwrap().len());
        placed_ids.push((order["id"].as_str().unwrap().to_string(), token));
    }
    let (status, _) = as_store(&shop, "POST", &format!("/orders/{}/cancel", placed_ids[0].0), &placed_ids[0].1, None).await;
    assert_eq!(status, 200);
    assert_eq!(count(&shop, "stock_reservations", "1 = 1").await, 0);
    assert_eq!(count(&shop, "stock_levels", "reserved_count <> 0 OR allocated_count <> 0").await, 0);
    assert_eq!(count(&shop, "payments", "status <> 'void'").await, 0);

    // Concurrent retries of one keyed edit apply once.
    let (cart_id, token) = fill_cart(&shop, first, 1).await;
    let line = cart_of(&shop, &cart_id, &token).await["items"][0]["id"].as_str().unwrap().to_string();
    let path = format!("/carts/{cart_id}/items/{line}");
    let runs: Vec<_> = (0..6).map(|_| spawn_store(&shop, "DELETE", path.clone(), &token, Some("same"), None)).collect();
    for run in runs {
        let (status, out) = run.await.unwrap();
        assert!(matches!(status, 200 | 409), "{status} {out}");
    }
    let (status, out) = spawn_store(&shop, "DELETE", path, &token, Some("same"), None).await.unwrap();
    assert_eq!(status, 200, "{out}");
    assert_eq!(count(&shop, "stock_reservations", "1 = 1").await, 0);
}

#[tokio::test]
async fn replaced_payments_survive_rollback_and_retry() {
    use std::sync::atomic::Ordering;
    let (shop, provider) = fake_shop("voids@example.com", "Void Shop").await;
    let variant = live_variant(&shop, "Void Tote", 5).await;
    let plain = live_variant(&shop, "Plain Tote", 5).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    // Mixed optional option snapshots on one pooled statement.
    update_payments(
        &shop,
        "UPDATE line_items SET options_text = 'Size: S' WHERE store_id = $1::uuid",
        "UPDATE line_items SET options_text = 'Size: S' WHERE store_id = ?",
    )
    .await;
    add_item(&shop, &cart_id, &token, plain, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    pay(&shop, &cart_id, &token, false).await;
    let left = "cart_id IS NOT NULL AND status = 'void'";
    provider.decline.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        let (status, out) = complete(&shop, &cart_id, &token).await;
        assert_eq!(out["error"]["code"], "payment_failed", "{status} {out}");
        assert_eq!(count(&shop, "payments", left).await, 1);
        assert_eq!(count(&shop, "payments", "order_id IS NOT NULL").await, 0);
    }
    provider.decline.store(false, Ordering::SeqCst);
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(placed["order"]["payments"].as_array().unwrap().len(), 1);
    assert_eq!(placed["order"]["items"][0]["options_text"], "Size: S");
    assert_eq!(placed["order"]["items"][1]["options_text"], "");
    assert_eq!(count(&shop, "payments", left).await, 1);

    // A product archived between preflight and the cart lock is refused under the lock.
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let ports = interfering(
        &shop,
        InterferingOrders { lookups: Default::default(), at: LOCKED_LOOKUP, interfere: Interference::Archive, looked_up: None },
    );
    let calls = provider.calls.lock().unwrap().len();
    let err = ecom_checkout::complete(
        &shop.kernel_db,
        &ports,
        &TenantContext::new(shop.store_id, "test"),
        Uuid::parse_str(&cart_id).unwrap(),
        Some(&token),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "checkout_incomplete");
    assert_eq!(provider.calls.lock().unwrap().len(), calls);
    assert_eq!(count(&shop, "orders", "status = 'draft'").await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overlapping_complete_ignores_an_archive_during_payment() {
    use std::sync::atomic::Ordering;
    let (shop, provider) = fake_shop("overlaparchive@example.com", "Overlap Archive").await;
    let variant = live_variant(&shop, "Overlap Tote", 5).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    provider.blocked.store(true, Ordering::SeqCst);
    let first = spawn_complete(&shop, &cart_id, &token);
    eventually(&shop, "payments", "status = 'processing'", 1).await;
    update_payments(
        &shop,
        "UPDATE products SET status = 'archived' WHERE store_id = $1::uuid",
        "UPDATE products SET status = 'archived' WHERE store_id = ?",
    )
    .await;
    let cart = cart_of(&shop, &cart_id, &token).await;
    assert_eq!(cart["requirements"][0]["code"], "not_orderable");
    let second = spawn_complete(&shop, &cart_id, &token);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!second.is_finished());
    provider.blocked.store(false, Ordering::SeqCst);
    let (status, placed) = first.await.unwrap();
    assert_eq!(status, 200, "{placed}");
    let (status, joined) = second.await.unwrap();
    assert_eq!(status, 200, "{joined}");
    assert_eq!(joined["order"]["id"], placed["order"]["id"]);

    // A paid draft resumes to placement even though its product is archived.
    update_payments(&shop, "UPDATE orders SET status = 'draft', completed_at = NULL WHERE store_id = $1::uuid", "UPDATE orders SET status = 'draft', completed_at = NULL WHERE store_id = ?").await;
    update_payments(&shop, "UPDATE carts SET completed_at = NULL WHERE store_id = $1::uuid", "UPDATE carts SET completed_at = NULL WHERE store_id = ?").await;
    let (status, resumed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{resumed}");
    assert_eq!(resumed["order"]["id"], placed["order"]["id"]);
    assert_eq!(resumed["order"]["status"], "placed");
}

#[tokio::test]
async fn unpaid_fresh_draft_does_not_charge_an_archived_product() {
    let (shop, provider) = fake_shop("leftover@example.com", "Leftover").await;
    let variant = live_variant(&shop, "Leftover Tote", 5).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let cart = Uuid::parse_str(&cart_id).unwrap();
    let mut tx = begin(&shop).await;
    ecom_orders::create_from_cart(&mut tx, cart).await.unwrap();
    tx.commit().await.unwrap();
    let claimed = update_payments(
        &shop,
        "UPDATE carts SET completing_at = now() WHERE store_id = $1::uuid",
        "UPDATE carts SET completing_at = datetime('now') WHERE store_id = ?",
    )
    .await;
    assert_eq!(claimed, 1);
    assert_eq!(count(&shop, "payments", "order_id IS NOT NULL AND status = 'checkout'").await, 1);

    // Archived between preflight and the cart lock. The refresh looks up this live draft once.
    let ports = interfering(
        &shop,
        InterferingOrders { lookups: Default::default(), at: 2, interfere: Interference::Archive, looked_up: None },
    );
    let ctx = TenantContext::new(shop.store_id, "test");
    let err = ecom_checkout::complete(&shop.kernel_db, &ports, &ctx, cart, Some(&token), None, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, "checkout_incomplete");

    update_payments(
        &shop,
        "UPDATE products SET status = 'archived' WHERE store_id = $1::uuid",
        "UPDATE products SET status = 'archived' WHERE store_id = ?",
    )
    .await;
    let (status, refused) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["error"]["code"], "checkout_incomplete");
    assert_eq!(refused["error"]["details"]["requirements"][0]["code"], "not_orderable");
    assert!(provider.calls.lock().unwrap().is_empty());
    assert_eq!(count(&shop, "payments", "status = 'checkout'").await, 1);
}

#[tokio::test]
async fn shared_assembly_places_order() {
    let (shop, provider) = fake_shop("assembly@example.com", "Assembly Shop").await;
    let variant = live_variant(&shop, "Tote", 3).await;
    let (order_id, token) = placed_order(&shop, variant, 1).await;
    assert!(!provider.calls.lock().expect("lock").is_empty());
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
async fn seeded_standard_method_still_completes() {
    let shop = shop("standard@example.com", "Standard Shop").await;
    let variant = live_variant(&shop, "Mug", 3).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    let (status, cart) = call(
        shop.app.clone(),
        "GET",
        &format!("/api/v1/store/carts/{cart_id}"),
        &guest(&shop, &token),
        None,
    )
    .await;
    assert_eq!(status, 200, "{cart}");
    assert_eq!(cart["delivery_total"], "0.00");
    assert_eq!(cart["total"], "18.00");
    pay(&shop, &cart_id, &token, false).await;
    let (status, completed) = call(
        shop.app.clone(),
        "POST",
        &format!("/api/v1/store/carts/{cart_id}/complete"),
        &guest(&shop, &token),
        Some(serde_json::json!({ "expected_total": "18.00" })),
    )
    .await;
    assert_eq!(status, 200, "{completed}");
    let order = Uuid::parse_str(completed["order"]["id"].as_str().unwrap()).unwrap();
    let tx = shop
        .kernel_db
        .begin_read(&TenantContext::new(shop.store_id, "test"))
        .await
        .unwrap();
    let fulfillments = shop.ports.fulfillment.fulfillments(&tx, order).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(fulfillments.len(), 1);
    let rate = &fulfillments[0].delivery_rates[0];
    assert!(rate.selected);
    assert_eq!(rate.name, "Standard");
}

/// Reports the delivery quote stale from a chosen check until it is requoted.
struct StalingFulfillment {
    inner: Arc<dyn ecom_kernel::ports::FulfillmentPort>,
    checks: std::sync::atomic::AtomicUsize,
    stale: std::sync::atomic::AtomicBool,
    requotes: std::sync::atomic::AtomicUsize,
    at: usize,
    always: bool,
    bump: std::sync::atomic::AtomicBool,
}

type Outcome<T> = Result<T, ecom_kernel::ports::dto::WorkflowError>;

#[async_trait::async_trait]
impl ecom_kernel::ports::FulfillmentPort for StalingFulfillment {
    async fn quote(
        &self,
        tenant: &TenantContext,
        purchase: &ecom_kernel::ports::dto::PurchaseView,
    ) -> Outcome<ecom_kernel::ports::dto::DeliveryPlan> {
        self.inner.quote(tenant, purchase).await
    }
    async fn requirements(&self, tx: &ecom_kernel::Tx, owner: Uuid) -> Outcome<Vec<ecom_kernel::ports::dto::Requirement>> {
        if self.stale.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(vec![ecom_kernel::ports::dto::Requirement { code: "delivery_unavailable".into() }]);
        }
        self.inner.requirements(tx, owner).await
    }
    async fn finalize(&self, tx: &mut ecom_kernel::Tx, order: Uuid) -> Outcome<()> {
        self.inner.finalize(tx, order).await
    }
    async fn stock_lines(&self, tx: &ecom_kernel::Tx, owner: Uuid) -> Outcome<Vec<ecom_kernel::ports::dto::StockLine>> {
        self.inner.stock_lines(tx, owner).await
    }
    async fn plan(
        &self,
        tx: &mut ecom_kernel::Tx,
        cart: Uuid,
        plan: &ecom_kernel::ports::dto::DeliveryPlan,
        method: Option<Uuid>,
    ) -> Outcome<Option<ecom_kernel::ports::dto::DeliveryRateView>> {
        use std::sync::atomic::Ordering;
        self.requotes.fetch_add(1, Ordering::SeqCst);
        self.stale.store(self.always, Ordering::SeqCst);
        self.inner.plan(tx, cart, plan, method).await
    }
    async fn is_stale(&self, tx: &ecom_kernel::Tx, cart: Uuid) -> Outcome<bool> {
        use std::sync::atomic::Ordering;
        if self.checks.fetch_add(1, Ordering::SeqCst) == self.at {
            self.stale.store(true, Ordering::SeqCst);
        }
        Ok(self.stale.load(Ordering::SeqCst) || self.inner.is_stale(tx, cart).await?)
    }
    async fn fulfillments(&self, tx: &ecom_kernel::Tx, owner: Uuid) -> Outcome<Vec<ecom_kernel::ports::dto::FulfillmentView>> {
        if self.bump.swap(false, std::sync::atomic::Ordering::SeqCst) {
            // Stands in for an edit committed while the cart body is read.
            tx.conn()
                .execute_raw(sql_for(
                    tx,
                    "UPDATE carts SET total = 20, item_total = 20, lock_version = lock_version + 1 WHERE store_id = $1::uuid",
                    "UPDATE carts SET total = 200000, item_total = 200000, lock_version = lock_version + 1 WHERE store_id = ?",
                ))
                .await
                .expect("bump");
        }
        self.inner.fulfillments(tx, owner).await
    }
    async fn transfer_owner(&self, tx: &mut ecom_kernel::Tx, cart: Uuid, order: Uuid) -> Outcome<()> {
        self.inner.transfer_owner(tx, cart, order).await
    }
    async fn return_to_cart(&self, tx: &mut ecom_kernel::Tx, order: Uuid, cart: Uuid) -> Outcome<()> {
        self.inner.return_to_cart(tx, order, cart).await
    }
    async fn status_summary(&self, tx: &ecom_kernel::Tx, order: Uuid) -> Outcome<ecom_kernel::ports::dto::FulfillmentSummary> {
        self.inner.status_summary(tx, order).await
    }
}

#[tokio::test]
async fn completion_requotes_a_delivery_quote_staled_midway() {
    let (shop, _) = fake_shop("stalequote@example.com", "Stale Quote").await;
    let variant = live_variant(&shop, "Stale Tote", 10).await;
    let ctx = TenantContext::new(shop.store_id, "test");
    // Refreshing totals checks three times; then preflight checks, then the cart lock.
    for (at, always) in [(3, false), (4, false), (3, true)] {
        let (cart_id, token) = fill_cart(&shop, variant, 1).await;
        pay(&shop, &cart_id, &token, false).await;
        let staling = Arc::new(StalingFulfillment {
            inner: shop.ports.fulfillment.clone(),
            checks: Default::default(),
            stale: Default::default(),
            requotes: Default::default(),
            at,
            always,
            bump: Default::default(),
        });
        let mut ports = shop.ports.clone();
        ports.fulfillment = staling.clone();
        let result = ecom_checkout::complete(
            &shop.kernel_db,
            &ports,
            &ctx,
            Uuid::parse_str(&cart_id).unwrap(),
            Some(&token),
            None,
            None,
        )
        .await;
        let requotes = staling.requotes.load(std::sync::atomic::Ordering::SeqCst);
        if always {
            assert_eq!(result.expect_err("quote stays stale").code, "cart_changed");
            assert!(requotes > 1);
        } else {
            assert_eq!(result.expect("completion requotes").status, "placed");
            assert_eq!(requotes, 1);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn placed_order_has_fulfillment() {
    use std::sync::atomic::Ordering;
    let (shop, provider) = fake_shop("fulfill@example.com", "Fulfill Shop").await;
    let variant = live_variant(&shop, "Fulfill Tote", 10).await;
    let (cart_id, token) = fill_cart(&shop, variant, 2).await;
    pay(&shop, &cart_id, &token, false).await;
    let before = cart_of(&shop, &cart_id, &token).await["fulfillments"][0]["id"].clone();
    assert!(before.is_string());

    // While the payment runs, the draft owns the fulfillment and the cart still shows it.
    provider.decline.store(true, Ordering::SeqCst);
    provider.blocked.store(true, Ordering::SeqCst);
    let attempt = spawn_complete(&shop, &cart_id, &token);
    eventually(&shop, "fulfillments", "order_id IS NOT NULL", 1).await;
    assert_eq!(count(&shop, "fulfillment_items", "quantity = 2").await, 1);
    assert_eq!(cart_of(&shop, &cart_id, &token).await["fulfillments"][0]["id"], before);
    provider.blocked.store(false, Ordering::SeqCst);
    let (status, declined) = attempt.await.unwrap();
    assert_eq!(status, 422, "{declined}");

    assert_eq!(count(&shop, "fulfillments", "1 = 1").await, 0);
    assert_eq!(count(&shop, "fulfillment_items", "1 = 1").await, 0);
    assert_eq!(count(&shop, "delivery_rates", "order_id IS NOT NULL").await, 0);
    assert_eq!(cart_of(&shop, &cart_id, &token).await["fulfillments"][0]["id"], before);

    // An abandoned draft returns its fulfillment when the cart is edited.
    let cart = Uuid::parse_str(&cart_id).unwrap();
    let mut tx = begin(&shop).await;
    let draft = ecom_orders::create_from_cart(&mut tx, cart).await.unwrap().order_id;
    shop.ports.fulfillment.transfer_owner(&mut tx, cart, draft).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = begin(&shop).await;
    shop.ports.cart.lock_for_edit(&mut tx, cart).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(count(&shop, "fulfillments", "1 = 1").await, 0);
    assert_eq!(count(&shop, "delivery_rates", "order_id IS NOT NULL").await, 0);

    provider.decline.store(false, Ordering::SeqCst);
    let (first, second) = tokio::join!(complete(&shop, &cart_id, &token), complete(&shop, &cart_id, &token));
    assert_eq!(first.0, 200, "{}", first.1);
    assert_eq!(second.0, 200, "{}", second.1);
    assert_eq!(first.1["order"]["id"], second.1["order"]["id"]);
    assert_eq!(count(&shop, "fulfillments", "status = 'unfulfilled'").await, 1);
    assert_eq!(count(&shop, "fulfillment_items", "finalized AND quantity = 2").await, 1);
    assert_eq!(count(&shop, "orders", "fulfillment_status = 'unfulfilled'").await, 1);
    let order = Uuid::parse_str(first.1["order"]["id"].as_str().unwrap()).unwrap();
    let tx = begin(&shop).await;
    let views = shop.ports.fulfillment.fulfillments(&tx, order).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(serde_json::json!(views[0].id), before);
}

async fn tax_rate(shop: &Shop, name: &str, rate: &str) -> Uuid {
    let mut tx = begin(shop).await;
    let input = serde_json::from_value(serde_json::json!({"name": name, "rate": rate})).unwrap();
    let created = ecom_pricing::create_tax_rate(&mut tx, input).await.unwrap();
    tx.commit().await.unwrap();
    created.tax_category_id
}

async fn surcharge(shop: &Shop, amount: &str) {
    let (_, store) = as_admin(shop, "GET", "/store", None).await;
    let (status, out) = as_admin(
        shop,
        "PATCH",
        "/store",
        Some(serde_json::json!({"lock_version": store["lock_version"], "order_surcharge": {"label": "Handling", "amount": {"amount": amount}}})),
    )
    .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["order_surcharge"]["label"], "Handling");
}

async fn promotion(shop: &Shop, body: serde_json::Value) -> String {
    let (status, out) = as_admin(shop, "POST", "/promotions", Some(body)).await;
    assert_eq!(status, 201, "{out}");
    out["id"].as_str().unwrap().into()
}

fn percent_off(percent: &str) -> serde_json::Value {
    serde_json::json!([{"kind": "order_discount", "calculator": {"kind": "flat_percent_item_total", "config": {"percent": percent}}}])
}

/// Checks that the displayed rows add up to the total and returns the total.
fn summed(body: &serde_json::Value) -> String {
    let currency = body["currency"].as_str().unwrap();
    let code = ecom_types::CurrencyCode::parse(currency).unwrap();
    let money = |v: &serde_json::Value| {
        let raw = ecom_types::parse_canonical_amount(v.as_str().unwrap_or_else(|| panic!("{body}"))).unwrap();
        ecom_types::Money::new(raw.normalize(), code).unwrap()
    };
    let rows = |key: &str| body[key].as_array().unwrap_or_else(|| panic!("{key}: {body}")).clone();
    let mut total = money(&body["item_total"]).checked_add(money(&body["delivery_total"])).unwrap();
    for d in rows("discounts") {
        total = total.checked_sub(money(&d["amount"])).unwrap();
    }
    for f in rows("fees") {
        total = total.checked_add(money(&f["amount"])).unwrap();
    }
    for t in rows("tax_lines").iter().filter(|t| t["included"] == false) {
        total = total.checked_add(money(&t["amount"])).unwrap();
    }
    assert_eq!(total.amount, money(&body["total"]).amount, "{body}");
    for key in ["fee_total", "included_tax_total", "amount_due", "discount_total", "additional_tax_total"] {
        ecom_types::Money::parse(body[key].as_str().unwrap(), code).unwrap_or_else(|e| panic!("{key} {e}: {body}"));
    }
    body["total"].as_str().unwrap().into()
}

#[tokio::test]
async fn typed_totals_usd_jpy_kwd() {
    for (currency, price, fee, delivery, expected) in [
        ("USD", "19.99", "1.25", "5.00", "46.46"),
        ("JPY", "1999", "125", "500", "4646"),
        ("KWD", "19.999", "1.255", "5.000", "46.479"),
    ] {
        let shop = shop("totals@example.com", "Totals").await;
        update_payments(
            &shop,
            &format!("UPDATE markets SET currency = '{currency}' WHERE store_id = $1::uuid"),
            &format!("UPDATE markets SET currency = '{currency}' WHERE store_id = ?"),
        )
        .await;
        let category = tax_rate(&shop, "Sales", "0.1").await;
        price_delivery(&shop, delivery).await;
        surcharge(&shop, fee).await;
        let promo = promotion(&shop, serde_json::json!({"name": "Ten", "kind": "automatic", "actions": percent_off("10")})).await;
        let (status, product) = as_admin(
            &shop,
            "POST",
            "/products",
            Some(serde_json::json!({"name": "Tote", "price": {"amount": price, "currency": currency}, "stock": 10, "tax_category_id": category})),
        )
        .await;
        assert_eq!(status, 201, "{product}");
        let pid = product["id"].as_str().unwrap();
        as_admin(&shop, "POST", &format!("/products/{pid}/activate"), Some(serde_json::json!({}))).await;
        let variant = Uuid::parse_str(product["default_variant_id"].as_str().unwrap()).unwrap();
        let (cart_id, token) = fill_cart(&shop, variant, 2).await;
        let cart = cart_of(&shop, &cart_id, &token).await;
        assert_eq!(cart["currency"], currency);
        assert_eq!(cart["totals_stale"], false);
        assert_eq!(cart["discounts"].as_array().unwrap().len(), 1, "{cart}");
        assert_eq!(cart["fees"][0]["amount"], fee);
        assert_eq!(cart["delivery_total"], delivery);
        assert_eq!(cart["tax_lines"][0]["name"], "Sales 10%");
        assert_eq!(
            count(
                &shop,
                "tax_lines",
                "fulfillment_id IS NOT NULL AND amount > 0"
            )
            .await,
            1
        );
        assert_eq!(cart["tax_lines"][0]["rate"], "0.1");
        assert_eq!(cart["amount_due"], expected);
        let total = summed(&cart);
        assert_eq!(ecom_types::parse_canonical_amount(&total).unwrap(), ecom_types::parse_canonical_amount(expected).unwrap());

        pay(&shop, &cart_id, &token, false).await;
        let (status, placed) = complete(&shop, &cart_id, &token).await;
        assert_eq!(status, 200, "{placed}");
        let order = &placed["order"];
        assert_eq!(summed(order), total);
        assert_eq!(order["tax_lines"][0]["amount"], cart["tax_lines"][0]["amount"]);
        assert_eq!(count(&shop, "line_items", "order_id IS NOT NULL AND tax_category_id IS NOT NULL AND discount_total > 0 AND additional_tax_total > 0 AND pre_tax_amount > 0").await, 1);
        assert_eq!(count(&shop, "promotion_redemptions", "status = 'consumed'").await, 1);
        assert_eq!(count(&shop, "tax_lines", "order_id IS NOT NULL AND fulfillment_id IS NOT NULL").await, 1);
        assert_eq!(count(&shop, "fulfillments", "order_id IS NOT NULL AND additional_tax_total > 0 AND pre_tax_amount = cost AND discount_total = 0").await, 1);

        // Replacing the promotion's actions leaves the stored discount readable.
        let (status, out) = as_admin(&shop, "PATCH", &format!("/promotions/{promo}"), Some(serde_json::json!({"actions": percent_off("20")}))).await;
        assert_eq!(status, 200, "{out}");
        let path = format!("/orders/{}", order["id"].as_str().unwrap());
        let (_, detail) = as_admin(&shop, "GET", &path, None).await;
        assert_eq!(detail["discounts"], order["discounts"]);
        assert_eq!(summed(&detail), total);

        let fees = format!("{path}/fees");
        let (status, added) = as_admin(&shop, "POST", &fees, Some(serde_json::json!({"label": "Rush", "amount": {"amount": fee}}))).await;
        assert_eq!(status, 201, "{added}");
        let one = format!("{fees}/{}", added["id"].as_str().unwrap());
        let (status, out) = as_admin(&shop, "PATCH", &one, Some(serde_json::json!({"label": "Express"}))).await;
        assert_eq!((status, &out["label"]), (200, &serde_json::json!("Express")));
        let (_, detail) = as_admin(&shop, "GET", &path, None).await;
        assert_eq!(detail["fees"].as_array().unwrap().len(), 2);
        summed(&detail);
        assert_eq!(as_admin(&shop, "DELETE", &one, None).await.0, 204);
        let (_, detail) = as_admin(&shop, "GET", &path, None).await;
        assert_eq!(summed(&detail), total);

        let (status, canceled) = as_admin(&shop, "POST", &format!("{path}/cancel"), None).await;
        assert_eq!(status, 200, "{canceled}");
        assert_eq!(summed(&canceled), total);
        assert_eq!(count(&shop, "promotion_redemptions", "1 = 1").await, 0);
    }
}

#[tokio::test]
async fn rollback_restores_total_children() {
    use std::sync::atomic::Ordering;
    let (shop, provider) = fake_shop("rollback@example.com", "Rollback").await;
    let host = ecom_test_support::fixture_plugins(&shop.kernel_db).await;
    ecom_kernel::Kernel::with_ports(shop.kernel_db.clone(), host.clone(), shop.ports.clone());
    let _ = provider.tax.set(host);
    tax_rate(&shop, "Sales", "0.1").await;
    surcharge(&shop, "2.00").await;
    promotion(&shop, serde_json::json!({"name": "Once", "kind": "automatic", "usage_limit": 1, "actions": percent_off("50")})).await;
    let variant = live_variant(&shop, "Rollback Tote", 5).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    let before = cart_of(&shop, &cart_id, &token).await;
    assert_eq!(summed(&before), "12.10");
    pay(&shop, &cart_id, &token, false).await;

    provider.decline.store(true, Ordering::SeqCst);
    provider.blocked.store(true, Ordering::SeqCst);
    let running = spawn_complete(&shop, &cart_id, &token);
    await_draft(&shop, &[]).await;
    for table in ["discounts", "fees", "tax_lines"] {
        assert!(count(&shop, table, "order_id IS NOT NULL").await > 0, "{table}");
    }
    assert_eq!(count(&shop, "promotion_redemptions", "status = 'reserved'").await, 1);
    provider.blocked.store(false, Ordering::SeqCst);
    let (status, declined) = running.await.unwrap();
    assert_eq!(status, 422, "{declined}");
    for table in ["discounts", "fees", "tax_lines", "promotion_redemptions"] {
        assert_eq!(count(&shop, table, "order_id IS NOT NULL").await, 0, "{table}");
    }
    let after = cart_of(&shop, &cart_id, &token).await;
    // Completion recalculates the cart, which stores new rows with the same values.
    let values = |v: &serde_json::Value| {
        let mut v = v.clone();
        for row in v.as_array_mut().into_iter().flatten() {
            row.as_object_mut().unwrap().remove("id");
        }
        v
    };
    for key in ["discounts", "fees", "tax_lines", "total"] {
        assert_eq!(values(&after[key]), values(&before[key]), "{key}");
    }

    let (status, edited) = add_item(&shop, &cart_id, &token, variant, 1).await;
    assert_eq!(status, 200, "{edited}");
    assert_eq!(summed(&edited), "22.00");
    provider.decline.store(false, Ordering::SeqCst);
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(summed(&placed["order"]), "22.00");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recalculate_replay_keeps_total() {
    let shop = shop("replay@example.com", "Replay").await;
    update_payments(
        &shop,
        "UPDATE markets SET tax_inclusive = TRUE WHERE store_id = $1::uuid",
        "UPDATE markets SET tax_inclusive = 1 WHERE store_id = ?",
    )
    .await;
    tax_rate(&shop, "VAT", "0.2").await;
    surcharge(&shop, "3.00").await;
    promotion(&shop, serde_json::json!({"name": "Ten", "kind": "automatic", "actions": percent_off("10")})).await;
    let variant = live_variant(&shop, "Replay Tote", 5).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    let id = Uuid::parse_str(&cart_id).unwrap();
    let ctx = TenantContext::new(shop.store_id, "test");

    let mut tx = begin(&shop).await;
    let edited = ecom_checkout::update(&mut tx, &shop.ports, id, Default::default()).await.unwrap();
    assert!(edited.totals_stale);
    tx.commit().await.unwrap();
    let read = cart_of(&shop, &cart_id, &token).await;
    assert_eq!(read["totals_stale"], false);
    assert_eq!(summed(&read), "19.20");
    assert_eq!(read["included_tax_total"], "3.20");
    assert_eq!(read["tax_lines"][0]["included"], true);

    let stale = || update_payments(&shop, "UPDATE carts SET totals_stale = TRUE WHERE store_id = $1::uuid", "UPDATE carts SET totals_stale = 1 WHERE store_id = ?");
    stale().await;
    let (a, b) = tokio::join!(
        ecom_checkout::recalculate_totals(&shop.kernel_db, &shop.ports, &ctx, id),
        ecom_checkout::recalculate_totals(&shop.kernel_db, &shop.ports, &ctx, id),
    );
    a.unwrap();
    b.unwrap();
    let again = cart_of(&shop, &cart_id, &token).await;
    assert_eq!(again["totals_stale"], false);
    assert_eq!(summed(&again), "19.20");
    assert_eq!(again["fees"], read["fees"]);
    assert_eq!(count(&shop, "discounts", "1 = 1").await, 1);
    assert_eq!(count(&shop, "tax_lines", "1 = 1").await, 2);

    pay(&shop, &cart_id, &token, false).await;
    stale().await;
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(summed(&placed["order"]), "19.20");
}

#[tokio::test]
async fn lost_promotion_is_refused_before_payment() {
    let (shop, provider) = fake_shop("lost@example.com", "Lost").await;
    promotion(&shop, serde_json::json!({"name": "Gone", "kind": "automatic", "actions": percent_off("50")})).await;
    let variant = live_variant(&shop, "Lost Tote", 5).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    // The promotion expires after completion refreshed the totals.
    let ports = interfering(
        &shop,
        InterferingOrders { lookups: Default::default(), at: LOCKED_LOOKUP, interfere: Interference::DropPromotions, looked_up: None },
    );
    let ctx = TenantContext::new(shop.store_id, "test");
    let refused = ecom_checkout::complete(&shop.kernel_db, &ports, &ctx, Uuid::parse_str(&cart_id).unwrap(), Some(&token), None, None)
        .await
        .unwrap_err();
    assert_eq!(refused.code, "coupon_code_unavailable");
    update_payments(&shop, "UPDATE promotions SET expires_at = starts_at WHERE store_id = $1::uuid", "UPDATE promotions SET expires_at = starts_at WHERE store_id = ?").await;
    ecom_checkout::refresh_totals(&shop.kernel_db, &shop.ports, &ctx, Uuid::parse_str(&cart_id).unwrap()).await.unwrap();
    assert!(provider.calls.lock().unwrap().is_empty());
    assert_eq!(count(&shop, "orders", "1 = 1").await, 0);
    let cart = cart_of(&shop, &cart_id, &token).await;
    assert_eq!(summed(&cart), "18.00");
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
}

async fn price_delivery(shop: &Shop, amount: &str) {
    let method = default_method(shop).await;
    let (status, out) = as_admin(
        shop,
        "PATCH",
        &format!("/delivery_methods/{method}"),
        Some(serde_json::json!({"calculator": {"kind": "flat_rate", "amount": amount}})),
    )
    .await;
    assert_eq!(status, 200, "{out}");
}

#[tokio::test]
async fn checkout_uses_fresh_totals() {
    let shop = shop("fresh@example.com", "Fresh").await;
    tax_rate(&shop, "Sales", "0.1").await;
    let promo = promotion(
        &shop,
        serde_json::json!({"name": "Most", "kind": "automatic", "actions": percent_off("90")}),
    )
    .await;
    let variant = live_variant(&shop, "Fresh Tote", 10).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    assert_eq!(summed(&cart_of(&shop, &cart_id, &token).await), "1.98");

    let (status, out) = as_admin(
        &shop,
        "PATCH",
        &format!("/promotions/{promo}"),
        Some(serde_json::json!({"actions": percent_off("10")})),
    )
    .await;
    assert_eq!(status, 200, "{out}");
    let (_, rates) = as_admin(&shop, "GET", "/tax_rates", None).await;
    let rate = rates["data"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{rates}"));
    assert_eq!(
        as_admin(&shop, "DELETE", &format!("/tax_rates/{rate}"), None)
            .await
            .0,
        204
    );

    // Payment creation prices the payment with the new settings.
    let (status, paid) = as_store(
        &shop,
        "POST",
        &format!("/carts/{cart_id}/payments"),
        &token,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(
        (status, &paid["amount"]),
        (201, &serde_json::json!("16.20")),
        "{paid}"
    );

    surcharge(&shop, "2.00").await;
    let (status, changed) = as_store(
        &shop,
        "POST",
        &format!("/carts/{cart_id}/complete"),
        &token,
        Some(serde_json::json!({"expected_total": "16.20"})),
    )
    .await;
    assert_eq!(
        (status, &changed["error"]["code"]),
        (409, &serde_json::json!("cart_changed")),
        "{changed}"
    );
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(summed(&placed["order"]), "18.20");
    assert_eq!(placed["order"]["tax_lines"], serde_json::json!([]));
    assert_eq!(placed["order"]["payments"][0]["amount"], "18.20");

    // A retried completion replays even after settings change again.
    surcharge(&shop, "4.00").await;
    let (status, again) = as_store(
        &shop,
        "POST",
        &format!("/carts/{cart_id}/complete"),
        &token,
        Some(serde_json::json!({"expected_total": "18.20"})),
    )
    .await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["order"]["id"], placed["order"]["id"]);
    assert_eq!(summed(&again["order"]), "18.20");
    assert_eq!(count(&shop, "carts", "totals_stale").await, 0);
}

#[tokio::test]
async fn cart_discounted_to_zero_completes_without_payment() {
    let (shop, provider) = fake_shop("gratis@example.com", "Gratis").await;
    let variant = live_variant(&shop, "Gratis Tote", 5).await;
    promotion(
        &shop,
        serde_json::json!({"name": "Gift", "code": "GIFT", "actions": percent_off("100")}),
    )
    .await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    let (status, cart) = as_store(
        &shop,
        "POST",
        &format!("/carts/{cart_id}/discount_codes"),
        &token,
        Some(serde_json::json!({"code": "gift"})),
    )
    .await;
    assert_eq!(status, 200, "{cart}");
    assert_eq!(summed(&cart), "0.00");
    assert_eq!(cart["discount_total"], "18.00");
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(placed["order"]["status"], "placed");
    assert_eq!(summed(&placed["order"]), "0.00");
    assert_eq!(placed["order"]["payments"], serde_json::json!([]));
    assert_eq!(placed["order"]["payment_status"], "none");
    assert_eq!(
        count(&shop, "promotion_redemptions", "status = 'consumed'").await,
        1
    );

    // A promotion that starts after the cart was priced still makes it free.
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    assert_eq!(summed(&cart_of(&shop, &cart_id, &token).await), "18.00");
    let promo = promotion(
        &shop,
        serde_json::json!({"name": "All", "kind": "automatic", "actions": percent_off("100")}),
    )
    .await;
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(summed(&placed["order"]), "0.00");
    assert_eq!(placed["order"]["payments"], serde_json::json!([]));
    assert!(provider.calls.lock().unwrap().is_empty());

    // A cart that stopped being free needs a payment.
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    assert_eq!(summed(&cart_of(&shop, &cart_id, &token).await), "0.00");
    let (status, out) = as_admin(
        &shop,
        "PATCH",
        &format!("/promotions/{promo}"),
        Some(serde_json::json!({"actions": percent_off("50")})),
    )
    .await;
    assert_eq!(status, 200, "{out}");
    let (status, refused) = complete(&shop, &cart_id, &token).await;
    assert_eq!(
        (status, &refused["error"]["code"]),
        (422, &serde_json::json!("checkout_incomplete")),
        "{refused}"
    );
    assert_eq!(summed(&cart_of(&shop, &cart_id, &token).await), "9.00");
}

#[tokio::test]
async fn cart_reads_notice_stale_and_changed_bodies() {
    let (shop, _) = fake_shop("bodies@example.com", "Bodies").await;
    let variant = live_variant(&shop, "Bodies Tote", 5).await;
    let (cart_id, _) = fill_cart(&shop, variant, 1).await;
    let id = Uuid::parse_str(&cart_id).unwrap();

    let mut tx = begin(&shop).await;
    let stale = ecom_checkout::update(&mut tx, &shop.ports, id, Default::default())
        .await
        .unwrap();
    assert!(stale.totals_stale);
    tx.commit().await.unwrap();
    let ctx = TenantContext::new(shop.store_id, "test");
    ecom_checkout::refresh_delivery(&shop.kernel_db, &shop.ports, &ctx, id)
        .await
        .unwrap();
    let tx = begin(&shop).await;
    assert!(
        !ecom_checkout::delivery_stale(&tx, &shop.ports, id)
            .await
            .unwrap()
    );
    assert!(
        ecom_checkout::body_stale(&tx, &shop.ports, &stale)
            .await
            .unwrap()
    );
    let fresh = ecom_checkout::get(&tx, &shop.ports, id, false)
        .await
        .unwrap();
    assert!(
        !ecom_checkout::body_stale(&tx, &shop.ports, &fresh)
            .await
            .unwrap()
    );

    let mut ports = shop.ports.clone();
    ports.fulfillment = Arc::new(StalingFulfillment {
        inner: shop.ports.fulfillment.clone(),
        checks: Default::default(),
        stale: Default::default(),
        requotes: Default::default(),
        at: usize::MAX,
        always: false,
        bump: true.into(),
    });
    let reread = ecom_checkout::get(&tx, &ports, id, false).await.unwrap();
    assert_eq!(reread.total, "20.00");
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn malformed_country_codes_leave_carts_readable() {
    let shop = shop("country@example.com", "Country").await;
    tax_rate(&shop, "Sales", "0.1").await;
    let variant = live_variant(&shop, "Country Tote", 5).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    let address = |code: &str| serde_json::json!({"shipping_address": {"first_name": "Ada", "last_name": "Buyer", "address1": "1 Main", "city": "Austin", "postal_code": "78701", "country_code": code}});
    let path = format!("/carts/{cart_id}");
    for bad in ["12", "U1", "é"] {
        let (status, out) = as_store(&shop, "PATCH", &path, &token, Some(address(bad))).await;
        assert_eq!(status, 422, "{bad} {out}");
    }

    // A code stored before this check falls back to the market's default country.
    update_payments(
        &shop,
        "UPDATE addresses SET country_code = '12' WHERE store_id = $1::uuid",
        "UPDATE addresses SET country_code = '12' WHERE store_id = ?",
    )
    .await;
    update_payments(
        &shop,
        "UPDATE carts SET totals_stale = TRUE WHERE store_id = $1::uuid",
        "UPDATE carts SET totals_stale = 1 WHERE store_id = ?",
    )
    .await;
    let cart = cart_of(&shop, &cart_id, &token).await;
    assert_eq!(cart["totals_stale"], false);
    assert_eq!(summed(&cart), "19.80");

    let (status, fixed) = as_store(&shop, "PATCH", &path, &token, Some(address(" us "))).await;
    assert_eq!(status, 200, "{fixed}");
    assert_eq!(fixed["shipping_address"]["country_code"], "US", "{fixed}");
}

#[tokio::test]
async fn order_fees_refresh_payment_status() {
    let shop = shop("feestatus@example.com", "Fee Status").await;
    let variant = live_variant(&shop, "Fee Tote", 3).await;
    let (order, _) = placed_order(&shop, variant, 1).await;
    let ctx = TenantContext::new(shop.store_id, "test");
    let payment = payment_of(&shop, &order).await;
    shop.ports
        .payment
        .capture(&ctx, &shop.ports, payment, None)
        .await
        .unwrap();
    let path = format!("/orders/{order}");
    assert_eq!(
        as_admin(&shop, "GET", &path, None).await.1["payment_status"],
        "paid"
    );

    let (status, fee) = as_admin(
        &shop,
        "POST",
        &format!("{path}/fees"),
        Some(serde_json::json!({"label": "Rush", "amount": {"amount": "2.00"}})),
    )
    .await;
    assert_eq!(status, 201, "{fee}");
    assert_eq!(
        as_admin(&shop, "GET", &path, None).await.1["payment_status"],
        "partially_paid"
    );
    let one = format!("{path}/fees/{}", fee["id"].as_str().unwrap());
    assert_eq!(as_admin(&shop, "DELETE", &one, None).await.0, 204);
    assert_eq!(
        as_admin(&shop, "GET", &path, None).await.1["payment_status"],
        "paid"
    );
}

#[tokio::test]
async fn free_shipping_carries_to_the_order_fulfillment() {
    let shop = shop("shipfree@example.com", "Ship Free").await;
    tax_rate(&shop, "Sales", "0.1").await;
    promotion(&shop, serde_json::json!({"name": "Ship", "code": "SHIP", "usage_limit": 1, "actions": [{"kind": "free_shipping"}]})).await;
    let variant = live_variant(&shop, "Ship Tote", 5).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;

    // Free delivery leaves the code waiting.
    let (status, cart) = as_store(
        &shop,
        "POST",
        &format!("/carts/{cart_id}/discount_codes"),
        &token,
        Some(serde_json::json!({"code": "ship"})),
    )
    .await;
    assert_eq!(status, 200, "{cart}");
    assert_eq!(cart["discounts"], serde_json::json!([]));

    price_delivery(&shop, "5.00").await;
    let cart = cart_of(&shop, &cart_id, &token).await;
    assert_eq!(cart["delivery_total"], "5.00");
    assert_eq!(cart["discounts"][0]["amount"], "5.00", "{cart}");
    assert_eq!(summed(&cart), "19.80");
    pay(&shop, &cart_id, &token, false).await;
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(summed(&placed["order"]), "19.80");
    assert_eq!(
        count(
            &shop,
            "discounts",
            "order_id IS NOT NULL AND fulfillment_id IS NOT NULL"
        )
        .await,
        1
    );
    assert_eq!(count(&shop, "fulfillments", "order_id IS NOT NULL AND discount_total = -cost AND pre_tax_amount = 0 AND additional_tax_total = 0").await, 1);
    assert_eq!(
        count(&shop, "promotion_redemptions", "status = 'consumed'").await,
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overlapping_recalculations_keep_tax_on_current_inputs() {
    use std::sync::atomic::Ordering;
    let (shop, provider) = fake_shop("overlap@example.com", "Overlap").await;
    let host = ecom_test_support::fixture_plugins(&shop.kernel_db).await;
    ecom_kernel::Kernel::with_ports(shop.kernel_db.clone(), host.clone(), shop.ports.clone());
    let _ = provider.tax.set(host);
    tax_rate(&shop, "Sales", "0.1").await;
    surcharge(&shop, "10.00").await;
    let promo = promotion(&shop, serde_json::json!({"name": "Half", "kind": "automatic", "actions": percent_off("50")})).await;
    let variant = live_variant(&shop, "Overlap Tote", 5).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    let id = Uuid::parse_str(&cart_id).unwrap();
    assert_eq!(count(&shop, "tax_lines", "fee_id IS NOT NULL").await, 1);

    let mut releases = Vec::new();
    for _ in 0..2 {
        let (release, hold) = tokio::sync::oneshot::channel();
        provider.tax_holds.lock().unwrap().push_back(hold);
        releases.push(release);
    }
    update_payments(&shop, "UPDATE carts SET totals_stale = TRUE WHERE store_id = $1::uuid", "UPDATE carts SET totals_stale = 1 WHERE store_id = ?").await;
    let start = || {
        let (db, ports, ctx) = (shop.kernel_db.clone(), shop.ports.clone(), TenantContext::new(shop.store_id, "test"));
        tokio::spawn(async move { ecom_checkout::recalculate_totals(&db, &ports, &ctx, id).await })
    };
    let held = |n: usize| {
        let provider = provider.clone();
        async move {
            while provider.tax_held.load(Ordering::SeqCst) < n {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    };

    let first = start();
    held(1).await;
    let (status, out) = as_admin(&shop, "PATCH", &format!("/promotions/{promo}"), Some(serde_json::json!({"actions": percent_off("10")}))).await;
    assert_eq!(status, 200, "{out}");
    let (_, store) = as_admin(&shop, "GET", "/store", None).await;
    let (status, out) = as_admin(&shop, "PATCH", "/store", Some(serde_json::json!({"lock_version": store["lock_version"], "order_surcharge": null}))).await;
    assert_eq!(status, 200, "{out}");
    let second = start();
    held(2).await;
    // The cart keeps its finished totals while both quotes are out.
    assert_eq!(count(&shop, "fees", "1 = 1").await, 1);
    assert_eq!(count(&shop, "tax_lines", "fee_id IS NOT NULL").await, 1);

    // The first quote was priced on the old discount and the removed fee.
    releases.remove(0).send(()).unwrap();
    first.await.unwrap().unwrap();
    releases.remove(0).send(()).unwrap();
    second.await.unwrap().unwrap();

    let cart = cart_of(&shop, &cart_id, &token).await;
    assert_eq!(cart["totals_stale"], false);
    assert_eq!(cart["discount_total"], "1.80", "{cart}");
    assert_eq!(cart["additional_tax_total"], "1.62", "{cart}");
    assert_eq!(summed(&cart), "17.82");
    assert_eq!(count(&shop, "tax_lines", "fee_id IS NOT NULL").await, 0);
    pay(&shop, &cart_id, &token, false).await;
    let (status, placed) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 200, "{placed}");
    assert_eq!(summed(&placed["order"]), "17.82");
}

mod stripe {
    use super::*;
    use ecom_kernel::ports::dto::ProviderRef;
    use ecom_test_support::stripe_mock::{SECRET_KEY, StripeMock, WEBHOOK_SECRET, signature};
    use serde_json::{Value, json};

    const RETURN: &str = "https://shop.example/us/en/confirm-payment/cart";

    struct Stripe {
        shop: Shop,
        mock: StripeMock,
        method: Uuid,
        endpoint: Uuid,
        server: tokio::task::JoinHandle<()>,
    }

    impl Drop for Stripe {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    async fn stripe_shop(country: &str) -> Stripe {
        let test_db = TestDb::new().await;
        let db = Db::new(test_db.db().clone());
        let keys = AuthKeys::generate().expect("keys");
        let token = issue_setup_token(&db, &keys).await.expect("issue");
        let setup = consume_setup(
            &db,
            &keys,
            SetupInput {
                setup_token: token,
                email: "stripe@example.com".into(),
                password: "correct-horse".into(),
                first_name: "Pay".into(),
                last_name: "Now".into(),
                store_name: "Stripe Shop".into(),
                country_code: country.into(),
            },
        )
        .await
        .expect("setup");
        let mock = StripeMock::start().await;
        let plugins = ecom_test_support::stripe_plugins(&db, &mock).await;
        let files = std::env::temp_dir().join(format!("ecom-complete-{}", setup.store_id));
        let state = AppState::commerce_with_plugins(db.clone(), keys.clone(), files, plugins);
        let ports = state.kernel.ports.clone();
        let shop = Shop {
            _db: test_db,
            kernel_db: db,
            store_id: setup.store_id,
            token: setup.access_token,
            publishable: setup.publishable_key,
            app: build_router(state),
            ports,
            keys,
        };
        let (_, settings) = as_admin(&shop, "GET", "/store", None).await;
        let patch = json!({"storefront_url": "https://shop.example", "lock_version": settings["lock_version"]});
        assert_eq!(as_admin(&shop, "PATCH", "/store", Some(patch)).await.0, 200);

        let method = Uuid::now_v7();
        update_payments(
            &shop,
            &format!("INSERT INTO payment_methods (id, store_id, name, provider, created_at, updated_at) VALUES ('{method}', $1::uuid, 'Card', 'ecom.stripe:checkout', now(), now())"),
            &format!("INSERT INTO payment_methods (id, store_id, name, provider, created_at, updated_at) VALUES (x'{}', ?, 'Card', 'ecom.stripe:checkout', datetime('now'), datetime('now'))", method.simple()),
        )
        .await;
        let provider = ProviderRef { plugin_id: "ecom.stripe".into(), provider: "checkout".into() };
        let secrets = [("secret_key".to_string(), SECRET_KEY.to_string()), ("webhook_secret".to_string(), WEBHOOK_SECRET.to_string())].into();
        let mut tx = begin(&shop).await;
        shop.ports.provider_binding.set_secrets(&mut tx, &provider, &method.to_string(), &secrets).await.unwrap();
        let endpoint = shop.ports.provider_binding.ensure_webhook(&mut tx, &provider, &method.to_string()).await.unwrap();
        tx.commit().await.unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        mock.set_webhook_url(Some(&format!("http://{}/api/v1/webhooks/{endpoint}", listener.local_addr().unwrap())));
        let app = shop.app.clone();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Stripe { shop, mock, method, endpoint, server }
    }

    impl Stripe {
        async fn open(&self, cart: &str, token: &str) -> Value {
            let body = json!({"payment_method_id": self.method, "return_url": RETURN});
            let (status, session) = as_store(&self.shop, "POST", &format!("/carts/{cart}/payment_sessions"), token, Some(body)).await;
            assert_eq!(status, 201, "{session}");
            session
        }

        async fn confirm(&self, cart: &str, token: &str, session: &Value) -> Value {
            let path = format!("/carts/{cart}/payment_sessions/{}/complete", session["id"].as_str().unwrap());
            let (status, done) = as_store(&self.shop, "POST", &path, token, Some(json!({"client_data": {"session": "forged"}}))).await;
            assert_eq!(status, 200, "{done}");
            done
        }

        async fn press(&self, session: &Value, action: &str) -> String {
            let page = session["client_data"]["redirect_url"].as_str().unwrap();
            assert!(page.starts_with(&self.mock.url()));
            self.mock.press(page, action).await
        }

        async fn deliver(&self, header: &str, body: Vec<u8>) -> (u16, Value) {
            let req = axum::http::Request::post(format!("/api/v1/webhooks/{}", self.endpoint))
                .header("stripe-signature", header)
                .body(axum::body::Body::from(body))
                .unwrap();
            let res = self.shop.app.clone().oneshot(req).await.unwrap();
            let status = res.status().as_u16();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
        }
    }

    #[tokio::test]
    async fn stripe_mock_checkout_round_trip() {
        let s = stripe_shop("US").await;
        let variant = live_variant(&s.shop, "Stripe Tote", 5).await;
        let (cart, token) = fill_cart(&s.shop, variant, 1).await;

        let canceled = s.open(&cart, &token).await;
        s.press(&canceled, "cancel").await;
        let path = format!("/carts/{cart}/payment_sessions/{}", canceled["id"].as_str().unwrap());
        assert_eq!(as_store(&s.shop, "GET", &path, &token, None).await.1["status"], "canceled");

        let session = s.open(&cart, &token).await;
        let back = s.press(&session, "pay").await;
        assert_eq!(back, format!("{RETURN}?session={}", session["id"].as_str().unwrap()));
        let done = s.confirm(&cart, &token, &session).await;
        assert_eq!(done["status"], "completed");
        assert_eq!(done["payment"]["status"], "completed");
        let (status, order) = as_store(&s.shop, "POST", &format!("/carts/{cart}/complete"), &token, Some(json!({}))).await;
        assert_eq!(status, 200, "{order}");
        assert_eq!(order["order"]["id"], done["order_id"]);
        let order = done["order_id"].as_str().unwrap();
        assert_eq!(as_admin(&s.shop, "GET", &format!("/orders/{order}"), None).await.1["payment_status"], "paid");

        refund(&s.shop, order, "5", true).await;
        assert_eq!(count(&s.shop, "refunds", "status = 'completed'").await, 1);
        assert_eq!(s.mock.refunds()[0]["amount"], 500);
    }

    #[tokio::test]
    async fn stripe_sessions_charge_the_amount_due_after_stored_value() {
        let s = stripe_shop("US").await;
        let variant = live_variant(&s.shop, "Credit Tote", 5).await;
        let card = stored_value::gift_card(&s.shop, "8").await;
        let (cart, token) = fill_cart(&s.shop, variant, 1).await;
        assert_eq!(stored_value::enter(&s.shop, &cart, &token, &card).await.0, 200);
        let session = s.open(&cart, &token).await;
        assert_eq!(session["amount"], "10.00");
        s.press(&session, "pay").await;
        let done = s.confirm(&cart, &token, &session).await;
        assert_eq!(done["status"], "completed", "{done}");
        let (status, placed) = complete(&s.shop, &cart, &token).await;
        assert_eq!(status, 200, "{placed}");
        assert_eq!((&placed["order"]["gift_card_total"], &placed["order"]["payment_status"]), (&json!("8.00"), &json!("paid")));
    }

    impl Stripe {
        async fn open_as(&self, m: &stored_value::Member, cart: &str, token: &str) -> (u16, Value) {
            let body = json!({"payment_method_id": self.method, "return_url": RETURN});
            m.send(&self.shop, "POST", &format!("/carts/{cart}/payment_sessions"), token, Some(body)).await
        }

        async fn open_guest(&self, cart: &str, token: &str) -> (u16, Value) {
            let body = json!({"payment_method_id": self.method, "return_url": RETURN});
            as_store(&self.shop, "POST", &format!("/carts/{cart}/payment_sessions"), token, Some(body)).await
        }
    }

    #[tokio::test]
    async fn stripe_sessions_need_the_store_credit_owner() {
        let s = stripe_shop("US").await;
        let variant = live_variant(&s.shop, "Owner Tote", 5).await;
        let m = stored_value::member(&s.shop).await;
        m.credit(&s.shop, "17").await;
        let (cart, token) = m.cart(&s.shop, variant).await;
        let before = s.open(&cart, &token).await;
        m.spend(&s.shop, &cart, &token).await;
        let path = format!("/carts/{cart}/payment_sessions/{}", before["id"].as_str().unwrap());
        assert_eq!(as_store(&s.shop, "GET", &path, &token, None).await.1["status"], "canceled");

        let (status, out) = s.open_guest(&cart, &token).await;
        assert_eq!((status, &out["error"]["code"]), (401, &json!("authentication_required")), "{out}");
        assert_eq!(count(&s.shop, "payment_sessions", "status = 'pending'").await, 0);

        // A session the owner did not open cannot spend the credit through the webhook.
        let (status, session) = s.open_as(&m, &cart, &token).await;
        assert_eq!((status, &session["amount"]), (201, &json!("1.00")), "{session}");
        update_payments(
            &s.shop,
            "UPDATE payment_sessions SET stored_value_owner_id = NULL WHERE store_id = $1::uuid",
            "UPDATE payment_sessions SET stored_value_owner_id = NULL WHERE store_id = ?",
        )
        .await;
        s.press(&session, "pay").await;
        assert_eq!(count(&s.shop, "payments", "payment_session_id IS NOT NULL AND unapplied_at IS NOT NULL").await, 1);
        assert_eq!(count(&s.shop, "orders", "id IS NOT NULL").await, 0);
        assert_eq!(stored_value::credits(&s.shop).await[0]["amount_remaining"], "17.00");

        let (status, session) = s.open_as(&m, &cart, &token).await;
        assert_eq!(status, 201, "{session}");
        s.press(&session, "pay").await;
        assert_eq!(count(&s.shop, "orders", "status = 'placed'").await, 1);
        assert_eq!(stored_value::credits(&s.shop).await[0]["amount_remaining"], "0.00");
    }

    #[tokio::test]
    async fn stripe_sessions_return_money_when_store_credit_runs_out() {
        let s = stripe_shop("US").await;
        s.mock.set_webhook_url(None);
        let variant = live_variant(&s.shop, "Short Tote", 5).await;
        let m = stored_value::member(&s.shop).await;
        m.credit(&s.shop, "18").await;
        let (a, ta) = m.cart(&s.shop, variant).await;
        let (b, tb) = m.cart(&s.shop, variant).await;
        assert_eq!(add_item(&s.shop, &b, &tb, variant, 1).await.0, 200);
        m.spend(&s.shop, &a, &ta).await;
        m.spend(&s.shop, &b, &tb).await;
        let (status, session) = s.open_as(&m, &b, &tb).await;
        assert_eq!((status, &session["amount"]), (201, &json!("18.00")), "{session}");
        s.press(&session, "pay").await;
        assert_eq!(s.confirm(&b, &tb, &session).await["status"], "completed");
        let (status, placed) = m.complete(&s.shop, &a, &ta).await;
        assert_eq!(status, 200, "{placed}");

        let (status, out) = m.send(&s.shop, "POST", &format!("/carts/{b}/complete"), &tb, Some(json!({}))).await;
        assert_eq!((status, &out["error"]["code"]), (422, &json!("insufficient_store_credit")), "{out}");
        assert_eq!(count(&s.shop, "payments", "payment_session_id IS NOT NULL AND unapplied_at IS NOT NULL").await, 1);
        jobs_of(&s.shop).run_once().await.unwrap();
        assert_eq!(s.mock.refunds()[0]["amount"], 1800);
        let refitted = cart_of(&s.shop, &b, &tb).await;
        assert_eq!((&refitted["store_credit_total"], &refitted["amount_due"]), (&json!("0.00"), &json!("36.00")));
        let (status, again) = s.open_as(&m, &b, &tb).await;
        assert_eq!((status, &again["amount"]), (201, &json!("36.00")), "{again}");

        // Opening a session reports credit lost since the shopper saw the cart.
        m.credit(&s.shop, "18").await;
        let (c, tc) = m.cart(&s.shop, variant).await;
        m.spend(&s.shop, &b, &tb).await;
        m.spend(&s.shop, &c, &tc).await;
        assert_eq!(m.complete(&s.shop, &c, &tc).await.0, 200);
        let (status, out) = s.open_as(&m, &b, &tb).await;
        assert_eq!((status, &out["error"]["code"]), (422, &json!("insufficient_store_credit")), "{out}");

        // The webhook returns the money of a session whose credit ran out.
        m.credit(&s.shop, "18").await;
        let (d, td) = m.cart(&s.shop, variant).await;
        m.spend(&s.shop, &b, &tb).await;
        m.spend(&s.shop, &d, &td).await;
        let (status, session) = s.open_as(&m, &b, &tb).await;
        assert_eq!(status, 201, "{session}");
        assert_eq!(m.complete(&s.shop, &d, &td).await.0, 200);
        s.press(&session, "pay").await;
        let (header, body) = s.mock.signed(s.mock.events().last().unwrap());
        assert_eq!(s.deliver(&header, body).await.0, 200);
        assert_eq!(count(&s.shop, "payments", "payment_session_id IS NOT NULL AND unapplied_at IS NOT NULL").await, 2);
        assert_eq!(count(&s.shop, "orders", "status = 'draft'").await, 0);
        // The shopper's next attempt still reports the loss.
        let (status, out) = s.open_as(&m, &b, &tb).await;
        assert_eq!((status, &out["error"]["code"]), (422, &json!("insufficient_store_credit")), "{out}");
        let (status, out) = s.open_as(&m, &b, &tb).await;
        assert_eq!((status, &out["amount"]), (201, &json!("36.00")), "{out}");
    }

    #[tokio::test]
    async fn stripe_sessions_confirm_with_the_expected_amount_due() {
        let s = stripe_shop("US").await;
        s.mock.set_webhook_url(None);
        let variant = live_variant(&s.shop, "Expect Tote", 5).await;
        let card = stored_value::gift_card(&s.shop, "8").await;
        let (cart, token) = fill_cart(&s.shop, variant, 1).await;
        assert_eq!(stored_value::enter(&s.shop, &cart, &token, &card).await.0, 200);
        let path = format!("/carts/{cart}/payment_sessions");
        let open = |due: &str| Some(json!({"payment_method_id": s.method, "return_url": RETURN, "expected_amount_due": due}));
        let (status, out) = as_store(&s.shop, "POST", &path, &token, open("18.00")).await;
        assert_eq!((status, &out["error"]["code"]), (409, &json!("cart_changed")), "{out}");
        assert_eq!(count(&s.shop, "payment_sessions", "id IS NOT NULL").await, 0);
        let (status, session) = as_store(&s.shop, "POST", &path, &token, open("10.00")).await;
        assert_eq!(status, 201, "{session}");
        s.press(&session, "pay").await;
        assert_eq!(s.confirm(&cart, &token, &session).await["status"], "completed");
        let body = json!({"expected_total": "18.00", "expected_amount_due": "10.00"});
        let (status, placed) = as_store(&s.shop, "POST", &format!("/carts/{cart}/complete"), &token, Some(body)).await;
        assert_eq!(status, 200, "{placed}");
        assert_eq!(placed["order"]["gift_card_total"], "8.00");
    }

    #[tokio::test]
    async fn stripe_duplicate_webhook_settles_once() {
        let s = stripe_shop("US").await;
        s.mock.set_webhook_url(None);
        let variant = live_variant(&s.shop, "Twice Tote", 5).await;
        let (cart, token) = fill_cart(&s.shop, variant, 1).await;
        let session = s.open(&cart, &token).await;
        s.press(&session, "pay").await;
        let (header, body) = s.mock.signed(&s.mock.events()[0]);
        let (a, b) = tokio::join!(s.deliver(&header, body.clone()), s.deliver(&header, body.clone()));
        assert_eq!((a.0, b.0), (200, 200), "{a:?} {b:?}");
        assert_eq!(s.deliver(&header, body).await.0, 200);
        assert_eq!(count(&s.shop, "plugin_inbound_webhooks", "status = 'processed'").await, 1);
        assert_eq!(count(&s.shop, "payments", "id IS NOT NULL").await, 1);
        assert_eq!(count(&s.shop, "payment_captures", "id IS NOT NULL").await, 1);
        assert_eq!(count(&s.shop, "orders", "status = 'placed'").await, 1);
    }

    #[tokio::test]
    async fn stripe_bad_signature_rejected() {
        let s = stripe_shop("US").await;
        s.mock.set_webhook_url(None);
        let variant = live_variant(&s.shop, "Forged Tote", 5).await;
        let (cart, token) = fill_cart(&s.shop, variant, 1).await;
        let session = s.open(&cart, &token).await;
        s.press(&session, "pay").await;
        let (_, body) = s.mock.signed(&s.mock.events()[0]);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        for header in [signature("whsec_forged", now, &body), signature(WEBHOOK_SECRET, now - 400, &body)] {
            let (status, out) = s.deliver(&header, body.clone()).await;
            assert_eq!(out["error"]["code"], "bad_signature", "{status} {out}");
        }
        assert_eq!(count(&s.shop, "plugin_inbound_webhooks", "id IS NOT NULL").await, 0);
        assert_eq!(count(&s.shop, "payments", "id IS NOT NULL").await, 0);
    }

    #[tokio::test]
    async fn stripe_mismatched_amounts_are_not_applied() {
        let s = stripe_shop("US").await;
        s.mock.set_webhook_url(None);
        let variant = live_variant(&s.shop, "Mismatch Tote", 5).await;
        let (cart, token) = fill_cart(&s.shop, variant, 1).await;
        s.mock.mismatch(100, None);
        let session = s.open(&cart, &token).await;
        s.press(&session, "pay").await;
        assert_eq!(s.confirm(&cart, &token, &session).await["status"], "canceled");
        jobs_of(&s.shop).run_once().await.unwrap();
        assert_eq!(s.mock.refunds()[0]["amount"], 1900);

        s.mock.mismatch(0, Some("eur"));
        let session = s.open(&cart, &token).await;
        s.press(&session, "pay").await;
        assert_eq!(s.confirm(&cart, &token, &session).await["status"], "canceled");
        assert_eq!(count(&s.shop, "payments", "needs_review AND currency = 'EUR'").await, 1);
        assert_eq!(count(&s.shop, "orders", "id IS NOT NULL").await, 0);
    }

    #[tokio::test]
    async fn stripe_delayed_and_authorized_payments() {
        let s = stripe_shop("US").await;
        let variant = live_variant(&s.shop, "Later Tote", 5).await;
        let (cart, token) = fill_cart(&s.shop, variant, 1).await;
        let session = s.open(&cart, &token).await;
        s.press(&session, "pending").await;
        assert_eq!(count(&s.shop, "payment_sessions", "status = 'processing'").await, 1);
        assert_eq!(count(&s.shop, "payments", "id IS NOT NULL").await, 0);

        update_payments(
            &s.shop,
            "UPDATE payment_methods SET capture_method = 'manual' WHERE store_id = $1::uuid",
            "UPDATE payment_methods SET capture_method = 'manual' WHERE store_id = ?",
        )
        .await;
        let (cart, token) = fill_cart(&s.shop, variant, 1).await;
        let session = s.open(&cart, &token).await;
        s.press(&session, "pay").await;
        let done = s.confirm(&cart, &token, &session).await;
        assert_eq!(done["payment"]["status"], "pending");
        let payment = Uuid::parse_str(done["payment"]["id"].as_str().unwrap()).unwrap();
        let ctx = TenantContext::new(s.shop.store_id, "test");
        s.mock.delay(Duration::from_millis(20));
        let captured = s.shop.ports.payment.capture(&ctx, &s.shop.ports, payment, None).await.unwrap();
        assert_eq!(captured.status, "completed");
    }

    #[tokio::test]
    async fn stripe_charges_zero_decimal_currencies() {
        let s = stripe_shop("JP").await;
        let (_, created) = as_admin(&s.shop, "POST", "/products", Some(json!({"name": "Yen Tote", "stock": 3, "price": {"amount": "1500", "currency": "JPY"}}))).await;
        as_admin(&s.shop, "POST", &format!("/products/{}/activate", created["id"].as_str().unwrap()), Some(json!({}))).await;
        let (cart, token) = create_cart(&s.shop).await;
        as_store(&s.shop, "POST", &format!("/carts/{cart}/items"), &token, Some(json!({"variant_id": created["default_variant_id"], "quantity": 1}))).await;
        let method = default_method(&s.shop).await;
        let patch = json!({"email": "buyer@example.com", "delivery_method_id": method,
            "shipping_address": {"first_name": "Ada", "last_name": "Buyer", "address1": "1 Main", "city": "Tokyo", "postal_code": "100-0001", "country_code": "JP"}});
        as_store(&s.shop, "PATCH", &format!("/carts/{cart}"), &token, Some(patch)).await;
        let session = s.open(&cart, &token).await;
        assert_eq!(s.mock.session(session["external_id"].as_str().unwrap()).unwrap()["amount_total"], 1500);
        s.press(&session, "pay").await;
        let done = s.confirm(&cart, &token, &session).await;
        assert_eq!((&done["payment"]["amount"], &done["payment"]["currency"]), (&json!("1500"), &json!("JPY")));
    }

    #[tokio::test]
    async fn stripe_lost_responses_settle_from_webhooks() {
        let s = stripe_shop("US").await;
        let variant = live_variant(&s.shop, "Lost Tote", 5).await;
        let ctx = TenantContext::new(s.shop.store_id, "test");
        let ports = &s.shop.ports;
        let send = |kind: &'static str, object: Value| {
            let (header, body) = s.mock.signed(&s.mock.event(kind, object));
            let s = &s;
            async move { assert_eq!(s.deliver(&header, body).await.0, 200) }
        };

        let (cart, token) = fill_cart(&s.shop, variant, 1).await;
        let session = s.open(&cart, &token).await;
        s.press(&session, "pay").await;
        let done = s.confirm(&cart, &token, &session).await;
        s.mock.lose_next();
        refund(&s.shop, done["order_id"].as_str().unwrap(), "5", true).await;
        assert_eq!(count(&s.shop, "refunds", "status = 'requested' AND outcome_unknown AND provider_reference IS NULL").await, 1);
        send("refund.created", s.mock.refunds()[0].clone()).await;
        assert_eq!(count(&s.shop, "refunds", "status = 'completed' AND NOT outcome_unknown").await, 1);

        update_payments(
            &s.shop,
            "UPDATE payment_methods SET capture_method = 'manual' WHERE store_id = $1::uuid",
            "UPDATE payment_methods SET capture_method = 'manual' WHERE store_id = ?",
        )
        .await;
        for (operation, kind, settled) in [("capture", "payment_intent.succeeded", "completed"), ("void", "payment_intent.canceled", "void")] {
            let (cart, token) = fill_cart(&s.shop, variant, 1).await;
            let session = s.open(&cart, &token).await;
            s.press(&session, "pay").await;
            let done = s.confirm(&cart, &token, &session).await;
            let payment = Uuid::parse_str(done["payment"]["id"].as_str().unwrap()).unwrap();
            s.mock.lose_next();
            let lost = if operation == "capture" {
                ports.payment.capture(&ctx, ports, payment, None).await
            } else {
                ports.payment.void(&ctx, ports, payment).await
            };
            assert_eq!(lost.unwrap_err().code, "provider_outcome_unknown");
            assert_eq!(count(&s.shop, "payment_captures", "status = 'requested' AND provider_reference IS NOT NULL").await, 0);
            let intent = s.mock.session(session["external_id"].as_str().unwrap()).unwrap()["payment_intent"].clone();
            send(kind, s.mock.intent(intent.as_str().unwrap()).unwrap()).await;
            let filter = format!("status = '{settled}' AND NOT outcome_unknown");
            let found = update_payments(
                &s.shop,
                &format!("UPDATE payments SET status = status WHERE store_id = $1::uuid AND id = '{payment}' AND {filter}"),
                &format!("UPDATE payments SET status = status WHERE store_id = ? AND id = x'{}' AND {filter}", payment.simple()),
            )
            .await;
            assert_eq!(found, 1, "{operation}");
        }
    }
}

mod stored_value {
    use super::*;
    use serde_json::{Value, json};

    pub(super) async fn gift_card(shop: &Shop, amount: &str) -> Value {
        let (status, card) = as_admin(shop, "POST", "/gift_cards", Some(json!({"amount": amount}))).await;
        assert_eq!(status, 201, "{card}");
        card
    }

    async fn card_now(shop: &Shop, card: &Value) -> Value {
        as_admin(shop, "GET", &format!("/gift_cards/{}", card["id"].as_str().unwrap()), None).await.1
    }

    pub(super) async fn enter(shop: &Shop, cart: &str, token: &str, card: &Value) -> (u16, Value) {
        as_store(shop, "POST", &format!("/carts/{cart}/discount_codes"), token, Some(json!({"code": card["code"]}))).await
    }

    pub(super) struct Member {
        id: String,
        bearer: String,
    }

    pub(super) async fn member(shop: &Shop) -> Member {
        let bearer = format!("Bearer {}", customer(shop).await);
        let mut headers = store(shop);
        headers.push(("authorization", bearer.clone()));
        let (_, me) = call(shop.app.clone(), "GET", "/api/v1/store/customers/me", &headers, None).await;
        Member { id: me["id"].as_str().unwrap().into(), bearer }
    }

    impl Member {
        pub(super) async fn spend(&self, shop: &Shop, cart: &str, token: &str) -> Value {
            let (status, out) = self.send(shop, "POST", &format!("/carts/{cart}/store_credits"), token, None).await;
            assert_eq!(status, 200, "{out}");
            out
        }

        async fn pay(&self, shop: &Shop, cart: &str, token: &str) -> (u16, Value) {
            self.send(shop, "POST", &format!("/carts/{cart}/payments"), token, Some(json!({}))).await
        }

        pub(super) async fn complete(&self, shop: &Shop, cart: &str, token: &str) -> (u16, Value) {
            self.send(shop, "POST", &format!("/carts/{cart}/complete"), token, Some(json!({"expected_total": "18.00"}))).await
        }

        fn headers(&self, shop: &Shop, token: &str) -> Vec<(&'static str, String)> {
            let mut headers = guest(shop, token);
            headers.push(("authorization", self.bearer.clone()));
            headers
        }

        pub(super) async fn send(&self, shop: &Shop, method: &str, path: &str, token: &str, body: Option<Value>) -> (u16, Value) {
            call(shop.app.clone(), method, &format!("/api/v1/store{path}"), &self.headers(shop, token), body).await
        }

        pub(super) async fn cart(&self, shop: &Shop, variant: Uuid) -> (String, String) {
            let (cart, token) = fill_cart(shop, variant, 1).await;
            let (status, out) = self.send(shop, "POST", &format!("/carts/{cart}/associate"), &token, Some(json!({}))).await;
            assert_eq!(status, 200, "{out}");
            (cart, token)
        }

        pub(super) async fn credit(&self, shop: &Shop, amount: &str) -> Value {
            let (status, out) = as_admin(shop, "POST", &format!("/customers/{}/store_credits", self.id), Some(json!({"amount": amount}))).await;
            assert_eq!(status, 201, "{out}");
            out
        }
    }

    pub(super) async fn credits(shop: &Shop) -> Vec<Value> {
        as_admin(shop, "GET", "/store_credits", None).await.1["data"].as_array().unwrap().clone()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stored_value_apply_once() {
        let shop = shop("once@example.com", "Once Shop").await;
        let variant = live_variant(&shop, "Once Tote", 20).await;
        let card = gift_card(&shop, "10").await;
        let mut carts = Vec::new();
        for _ in 0..4 {
            carts.push(fill_cart(&shop, variant, 1).await);
        }
        let runs: Vec<_> = carts
            .iter()
            .map(|(cart, token)| spawn_store(&shop, "POST", format!("/carts/{cart}/discount_codes"), token, None, Some(json!({"code": card["code"]}))))
            .collect();
        let mut won = Vec::new();
        for (i, run) in runs.into_iter().enumerate() {
            let (status, out) = run.await.unwrap();
            if status == 200 {
                assert_eq!(out["gift_card_total"], "10.00");
                won.push(i);
            } else {
                assert_eq!((status, &out["error"]["code"]), (409, &json!("concurrent_update")), "{out}");
            }
        }
        assert!(!won.is_empty());
        assert_eq!(count(&shop, "gift_card_holds", "status = 'held'").await, 1);
        assert_eq!(count(&shop, "payments", "store_credit_id IS NOT NULL AND status = 'checkout'").await, 1);
        assert_eq!(card_now(&shop, &card).await["amount_remaining"], "0.00");

        // Two carts showing the same store credit spend it once.
        let m = member(&shop).await;
        m.credit(&shop, "18").await;
        let (a, ta) = m.cart(&shop, variant).await;
        let (b, tb) = m.cart(&shop, variant).await;
        for (cart, token) in [(&a, &ta), (&b, &tb)] {
            let (status, out) = m.send(&shop, "POST", &format!("/carts/{cart}/store_credits"), token, None).await;
            assert_eq!(status, 200, "{out}");
            assert_eq!(out["amount_due"], "0.00");
        }
        let spawn = |cart: &str, token: &str| {
            let (app, headers, path) = (shop.app.clone(), m.headers(&shop, token), format!("/api/v1/store/carts/{cart}/complete"));
            tokio::spawn(async move { call(app, "POST", &path, &headers, Some(json!({}))).await })
        };
        let (x, y) = (spawn(&a, &ta), spawn(&b, &tb));
        let (x, y) = (x.await.unwrap(), y.await.unwrap());
        assert_eq!([x.0, y.0].iter().filter(|s| **s == 200).count(), 1, "{x:?} {y:?}");
        let lost = if x.0 == 200 { &y } else { &x };
        assert_eq!((lost.0, &lost.1["error"]["code"]), (422, &json!("insufficient_store_credit")), "{lost:?}");
        assert_eq!(count(&shop, "store_credit_events", "action = 'capture'").await, 1);
        assert_eq!(credits(&shop).await[0]["amount_remaining"], "0.00");
        assert_eq!(count(&shop, "orders", "status = 'draft'").await, 0);
    }

    #[tokio::test]
    async fn stored_value_apply_replay() {
        let shop = shop("replay@example.com", "Replay Shop").await;
        let variant = live_variant(&shop, "Replay Tote", 10).await;
        let card = gift_card(&shop, "30").await;
        let (cart, token) = fill_cart(&shop, variant, 1).await;
        let path = format!("/carts/{cart}/discount_codes");
        let body = Some(json!({"code": card["code"]}));
        let (status, first) = spawn_store(&shop, "POST", path.clone(), &token, Some("gift-1"), body.clone()).await.unwrap();
        assert_eq!(status, 200, "{first}");
        assert_eq!((&first["gift_card_total"], &first["amount_due"]), (&json!("18.00"), &json!("0.00")));
        assert_eq!(first["discount_codes"], json!([{"code": card["code"], "status": "applied", "kind": "gift_card"}]));
        let again = spawn_store(&shop, "POST", path.clone(), &token, Some("gift-1"), body.clone()).await.unwrap();
        assert_eq!(again, (200, first.clone()));
        let (status, third) = enter(&shop, &cart, &token, &card).await;
        assert_eq!(status, 200, "{third}");
        assert_eq!(third["payments"], first["payments"]);
        assert_eq!(card_now(&shop, &card).await["amount_remaining"], "12.00");

        // The hold follows the cart total.
        let (_, grown) = add_item(&shop, &cart, &token, variant, 1).await;
        assert_eq!((&grown["gift_card_total"], &grown["amount_due"]), (&json!("30.00"), &json!("6.00")));
        let line = grown["items"][0]["id"].as_str().unwrap();
        let (_, shrunk) = as_store(&shop, "PATCH", &format!("/carts/{cart}/items/{line}"), &token, Some(json!({"quantity": 1}))).await;
        assert_eq!(shrunk["gift_card_total"], "18.00");
        assert_eq!(card_now(&shop, &card).await["amount_remaining"], "12.00");

        let (_, methods) = as_store(&shop, "GET", &format!("/carts/{cart}/payment_methods"), &token, None).await;
        assert!(methods["data"].as_array().unwrap().iter().all(|m| m["provider"] != "store_credit"));
        let (_, admin_methods) = as_admin(&shop, "GET", "/payment_methods", None).await;
        assert!(admin_methods["data"].as_array().unwrap().iter().all(|m| m["provider"] != "store_credit"));

        let code = card["code"].as_str().unwrap();
        let (status, removed) = as_store(&shop, "DELETE", &format!("{path}/{code}"), &token, None).await;
        assert_eq!(status, 200, "{removed}");
        assert_eq!((&removed["gift_card_total"], &removed["amount_due"]), (&json!("0.00"), &json!("18.00")));
        let freed = card_now(&shop, &card).await;
        assert_eq!((&freed["amount_remaining"], &freed["can_be_deleted"]), (&json!("30.00"), &json!(true)));

        let m = member(&shop).await;
        m.credit(&shop, "5").await;
        m.credit(&shop, "7").await;
        let (mine, mt) = m.cart(&shop, variant).await;
        let credits_path = format!("/carts/{mine}/store_credits");
        assert_eq!(as_store(&shop, "POST", &credits_path, &mt, None).await.0, 401);
        assert_eq!(m.send(&shop, "POST", &format!("/carts/{cart}/store_credits"), &token, None).await.0, 404);
        let mut headers = m.headers(&shop, &mt);
        headers.push(("idempotency-key", "credit-1".into()));
        let uri = format!("/api/v1/store{credits_path}");
        let (status, applied) = call(shop.app.clone(), "POST", &uri, &headers, None).await;
        assert_eq!(status, 200, "{applied}");
        assert_eq!((&applied["store_credit_total"], &applied["amount_due"]), (&json!("12.00"), &json!("6.00")));
        assert_eq!(call(shop.app.clone(), "POST", &uri, &headers, None).await, (200, applied.clone()));
        let (_, twice) = m.send(&shop, "POST", &credits_path, &mt, None).await;
        assert_eq!(twice["payments"], applied["payments"]);
        assert_eq!(applied["payments"].as_array().unwrap().len(), 2);

        let (status, out) = m.send(&shop, "POST", &format!("/carts/{mine}/discount_codes"), &mt, body.clone()).await;
        assert_eq!((status, &out["error"]["code"]), (422, &json!("gift_card_using_store_credit")));
        let (_, off) = m.send(&shop, "DELETE", &credits_path, &mt, None).await;
        assert_eq!(off["store_credit_total"], "0.00");
        assert_eq!(m.send(&shop, "POST", &format!("/carts/{mine}/discount_codes"), &mt, body).await.0, 200);
        let (status, out) = m.send(&shop, "POST", &credits_path, &mt, None).await;
        assert_eq!((status, &out["error"]["code"]), (422, &json!("store_credit_using_gift_card")));
    }

    #[tokio::test]
    async fn totals_include_gift_card_and_store_credit() {
        let shop = shop("totals@example.com", "Totals Shop").await;
        let variant = live_variant(&shop, "Totals Tote", 10).await;
        let card = gift_card(&shop, "8").await;
        let (cart, token) = fill_cart(&shop, variant, 1).await;
        let (_, applied) = enter(&shop, &cart, &token, &card).await;
        assert_eq!((&applied["gift_card_total"], &applied["store_credit_total"], &applied["amount_due"]), (&json!("8.00"), &json!("0.00"), &json!("10.00")));
        let (status, out) = complete(&shop, &cart, &token).await;
        assert_eq!((status, &out["error"]["code"]), (422, &json!("checkout_incomplete")));
        let (status, paid) = as_store(&shop, "POST", &format!("/carts/{cart}/payments"), &token, Some(json!({}))).await;
        assert_eq!((status, &paid["amount"]), (201, &json!("10.00")));
        let (status, placed) = complete(&shop, &cart, &token).await;
        assert_eq!(status, 200, "{placed}");
        let order = &placed["order"];
        assert_eq!((&order["gift_card_total"], &order["store_credit_total"], &order["amount_due"]), (&json!("8.00"), &json!("0.00"), &json!("0.00")));
        let id = order["id"].as_str().unwrap();
        assert_eq!(as_admin(&shop, "GET", &format!("/orders/{id}"), None).await.1["gift_card_total"], "8.00");
        let used = card_now(&shop, &card).await;
        assert_eq!((&used["status"], &used["can_be_deleted"]), (&json!("redeemed"), &json!(false)));
        assert_eq!(used["usage"][0]["order_id"], json!(id));

        refund(&shop, id, "3", true).await;
        let back = card_now(&shop, &card).await;
        assert_eq!((&back["status"], &back["amount_remaining"]), (&json!("partially_redeemed"), &json!("3.00")));

        let m = member(&shop).await;
        m.credit(&shop, "4").await;
        m.credit(&shop, "20").await;
        let (mine, mt) = m.cart(&shop, variant).await;
        let (_, applied) = m.send(&shop, "POST", &format!("/carts/{mine}/store_credits"), &mt, None).await;
        assert_eq!((&applied["store_credit_total"], &applied["amount_due"]), (&json!("18.00"), &json!("0.00")));
        assert_eq!(complete(&shop, &mine, &mt).await.0, 401);
        let (status, placed) = m.send(&shop, "POST", &format!("/carts/{mine}/complete"), &mt, Some(json!({}))).await;
        assert_eq!(status, 200, "{placed}");
        let order = &placed["order"];
        assert_eq!((&order["store_credit_total"], &order["payment_status"]), (&json!("18.00"), &json!("paid")));
        let left: Vec<Value> = credits(&shop).await.iter().map(|c| c["amount_remaining"].clone()).collect();
        assert_eq!(left, [json!("6.00"), json!("0.00")]);
        let spent = credits(&shop).await[1]["id"].as_str().unwrap().to_string();
        let (status, out) = as_admin(&shop, "DELETE", &format!("/customers/{}/store_credits/{spent}", m.id), None).await;
        assert_eq!((status, &out["error"]["code"]), (422, &json!("store_credit_in_use")));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn failed_payment_voids_captured_store_credit() {
        use std::sync::atomic::Ordering;
        let (shop, provider) = fake_shop("void@example.com", "Void Shop").await;
        let variant = live_variant(&shop, "Void Tote", 10).await;
        let m = member(&shop).await;
        m.credit(&shop, "6").await;
        let (cart, token) = m.cart(&shop, variant).await;
        m.send(&shop, "POST", &format!("/carts/{cart}/store_credits"), &token, None).await;
        assert_eq!(m.pay(&shop, &cart, &token).await.0, 201);

        provider.decline.store(true, Ordering::SeqCst);
        provider.blocked.store(true, Ordering::SeqCst);
        let (app, headers, path) = (shop.app.clone(), m.headers(&shop, &token), format!("/api/v1/store/carts/{cart}/complete"));
        let run = tokio::spawn(async move { call(app, "POST", &path, &headers, Some(json!({}))).await });
        eventually(&shop, "payments", "status = 'processing' AND order_id IS NOT NULL", 1).await;
        // Store credit is spent before the provider is asked.
        assert_eq!(count(&shop, "payments", "store_credit_id IS NOT NULL AND status = 'completed'").await, 1);
        assert_eq!(credits(&shop).await[0]["amount_remaining"], "0.00");
        provider.blocked.store(false, Ordering::SeqCst);
        let (status, out) = run.await.unwrap();
        assert_eq!((status, &out["error"]["code"]), (422, &json!("payment_failed")));
        assert_eq!(count(&shop, "payments", "store_credit_id IS NOT NULL AND status = 'void' AND captured_at IS NOT NULL").await, 1);
        assert_eq!(count(&shop, "store_credit_events", "action = 'void'").await, 1);
        let restored = &credits(&shop).await[0];
        assert_eq!((&restored["amount_remaining"], &restored["editable"]), (&json!("6.00"), &json!(true)));
        assert_eq!(cart_of(&shop, &cart, &token).await["store_credit_total"], "6.00");

        provider.decline.store(false, Ordering::SeqCst);
        let (status, placed) = m.send(&shop, "POST", &format!("/carts/{cart}/complete"), &token, Some(json!({}))).await;
        assert_eq!(status, 200, "{placed}");
        assert_eq!(placed["order"]["store_credit_total"], "6.00");
        assert_eq!(credits(&shop).await[0]["amount_remaining"], "0.00");
    }

    #[tokio::test]
    async fn deleted_store_credit_leaves_open_carts() {
        let shop = shop("drop@example.com", "Drop Shop").await;
        let variant = live_variant(&shop, "Drop Tote", 10).await;
        let m = member(&shop).await;
        let credit = m.credit(&shop, "5").await;
        let (cart, token) = m.cart(&shop, variant).await;
        m.send(&shop, "POST", &format!("/carts/{cart}/store_credits"), &token, None).await;
        let path = format!("/customers/{}/store_credits/{}", m.id, credit["id"].as_str().unwrap());
        assert_eq!(as_admin(&shop, "DELETE", &path, None).await.0, 204);
        assert_eq!(cart_of(&shop, &cart, &token).await["store_credit_total"], "0.00");
        let (status, out) = m.pay(&shop, &cart, &token).await;
        assert_eq!((status, &out["error"]["code"]), (422, &json!("insufficient_store_credit")));
        let (status, paid) = m.pay(&shop, &cart, &token).await;
        assert_eq!((status, &paid["amount"]), (201, &json!("18.00")));

        let (status, own) = as_admin(&shop, "POST", "/gift_cards", Some(json!({"amount": "5", "customer_id": m.id}))).await;
        assert_eq!(status, 201, "{own}");
        let (_, out) = enter(&shop, &cart, &token, &own).await;
        assert_eq!(out["error"]["code"], "gift_card_customer_not_logged_in");
        let (guest_cart, gt) = fill_cart(&shop, variant, 1).await;
        let (_, out) = m.send(&shop, "POST", &format!("/carts/{guest_cart}/discount_codes"), &gt, Some(json!({"code": own["code"]}))).await;
        assert_eq!(out["error"]["code"], "gift_card_mismatched_customer");
        let (status, out) = m.send(&shop, "POST", &format!("/carts/{cart}/discount_codes"), &token, Some(json!({"code": own["code"]}))).await;
        assert_eq!(status, 200, "{out}");
        assert_eq!(as_admin(&shop, "DELETE", &format!("/customers/{}", m.id), None).await.0, 204);
        assert_eq!(cart_of(&shop, &cart, &token).await["gift_card_total"], "0.00");
        assert_eq!(card_now(&shop, &own).await["amount_remaining"], "5.00");
    }

    async fn expire(shop: &Shop) {
        update_payments(
            shop,
            "UPDATE gift_cards SET expires_at = now() - interval '1 day' WHERE store_id = $1::uuid",
            "UPDATE gift_cards SET expires_at = '2000-01-01T00:00:00.000Z' WHERE store_id = ?",
        )
        .await;
    }

    fn refused(out: &(u16, Value), status: u16, code: &str) {
        assert_eq!((out.0, &out.1["error"]["code"]), (status, &json!(code)), "{}", out.1);
    }

    #[tokio::test]
    async fn lost_store_credit_is_refused_once() {
        let shop = shop("lost@example.com", "Lost Shop").await;
        let variant = live_variant(&shop, "Lost Tote", 10).await;
        let m = member(&shop).await;
        m.credit(&shop, "17").await;
        let (a, ta) = m.cart(&shop, variant).await;
        let (b, tb) = m.cart(&shop, variant).await;
        for (cart, token) in [(&a, &ta), (&b, &tb)] {
            m.spend(&shop, cart, token).await;
            assert_eq!(m.pay(&shop, cart, token).await.1["amount"], "1.00");
        }
        assert_eq!(m.complete(&shop, &a, &ta).await.0, 200);
        refused(&m.complete(&shop, &b, &tb).await, 422, "insufficient_store_credit");
        assert_eq!(count(&shop, "orders", "id IS NOT NULL").await, 1);
        let refitted = cart_of(&shop, &b, &tb).await;
        assert_eq!((&refitted["store_credit_total"], &refitted["amount_due"]), (&json!("0.00"), &json!("18.00")));
        let (status, placed) = m.complete(&shop, &b, &tb).await;
        assert_eq!(status, 200, "{placed}");
        assert_eq!(placed["order"]["store_credit_total"], "0.00");
        let paid = &placed["order"]["payments"];
        assert_eq!((paid.as_array().unwrap().len(), &paid[0]["amount"]), (1, &json!("18.00")), "{paid}");
    }

    #[tokio::test]
    async fn expired_gift_cards_are_refused() {
        let shop = shop("expired@example.com", "Expired Shop").await;
        let variant = live_variant(&shop, "Expired Tote", 10).await;
        let card = gift_card(&shop, "8").await;
        let (cart, token) = fill_cart(&shop, variant, 1).await;
        assert_eq!(enter(&shop, &cart, &token, &card).await.0, 200);
        pay(&shop, &cart, &token, false).await;
        expire(&shop).await;
        let (other, ot) = fill_cart(&shop, variant, 1).await;
        refused(&enter(&shop, &other, &ot, &card).await, 422, "gift_card_expired");
        assert_eq!(cart_of(&shop, &cart, &token).await["gift_card_total"], "8.00");
        refused(&complete(&shop, &cart, &token).await, 422, "insufficient_store_credit");
        let refitted = cart_of(&shop, &cart, &token).await;
        assert_eq!((&refitted["gift_card_total"], &refitted["amount_due"]), (&json!("0.00"), &json!("18.00")));
        assert_eq!(card_now(&shop, &card).await["amount_remaining"], "8.00");
        let (status, placed) = complete(&shop, &cart, &token).await;
        assert_eq!(status, 200, "{placed}");
    }

    #[tokio::test]
    async fn gift_cards_in_another_currency_are_refused() {
        let shop = shop("currency@example.com", "Currency Shop").await;
        let variant = live_variant(&shop, "Currency Tote", 10).await;
        let card = gift_card(&shop, "8").await;
        update_payments(
            &shop,
            "UPDATE gift_cards SET currency = 'EUR' WHERE store_id = $1::uuid",
            "UPDATE gift_cards SET currency = 'EUR' WHERE store_id = ?",
        )
        .await;
        let (cart, token) = fill_cart(&shop, variant, 1).await;
        refused(&enter(&shop, &cart, &token, &card).await, 422, "gift_card_mismatched_currency");
        assert_eq!(count(&shop, "gift_card_holds", "id IS NOT NULL").await, 0);
    }

    #[tokio::test]
    async fn gift_card_holds_move_between_open_carts() {
        let shop = shop("move@example.com", "Move Shop").await;
        let variant = live_variant(&shop, "Move Tote", 10).await;
        let card = gift_card(&shop, "10").await;
        let (a, ta) = fill_cart(&shop, variant, 1).await;
        let (b, tb) = fill_cart(&shop, variant, 1).await;
        assert_eq!(enter(&shop, &a, &ta, &card).await.0, 200);
        pay(&shop, &a, &ta, false).await;
        let (status, moved) = enter(&shop, &b, &tb, &card).await;
        assert_eq!((status, &moved["gift_card_total"]), (200, &json!("10.00")), "{moved}");
        assert_eq!(cart_of(&shop, &a, &ta).await["gift_card_total"], "0.00");
        refused(&complete(&shop, &a, &ta).await, 422, "insufficient_store_credit");
        // Moving back takes the locks in the same order.
        assert_eq!(enter(&shop, &a, &ta, &card).await.0, 200);
        assert_eq!(count(&shop, "gift_card_holds", "status = 'held'").await, 1);
        assert_eq!(count(&shop, "payments", "store_credit_id IS NOT NULL AND status = 'checkout'").await, 1);

        // A cart that holds money keeps its gift card.
        update_payments(
            &shop,
            "UPDATE payments SET status = 'pending' WHERE store_id = $1::uuid AND store_credit_id IS NULL AND status = 'checkout'",
            "UPDATE payments SET status = 'pending' WHERE store_id = ? AND store_credit_id IS NULL AND status = 'checkout'",
        )
        .await;
        refused(&enter(&shop, &b, &tb, &card).await, 422, "gift_card_held_by_another_order");
        let path = format!("/gift_cards/{}", card["id"].as_str().unwrap());
        refused(&as_admin(&shop, "DELETE", &path, None).await, 422, "gift_card_held_by_another_order");
        refused(&as_admin(&shop, "POST", &format!("{path}/cancel"), None).await, 422, "gift_card_held_by_another_order");
        update_payments(
            &shop,
            "UPDATE payments SET status = 'checkout' WHERE store_id = $1::uuid AND status = 'pending'",
            "UPDATE payments SET status = 'checkout' WHERE store_id = ? AND status = 'pending'",
        )
        .await;

        assert_eq!(card_now(&shop, &card).await["can_be_deleted"], true);
        assert_eq!(as_admin(&shop, "DELETE", &path, None).await.0, 204);
        assert_eq!(count(&shop, "gift_card_holds", "id IS NOT NULL").await, 0);
        assert_eq!(cart_of(&shop, &a, &ta).await["gift_card_total"], "0.00");
        refused(&complete(&shop, &a, &ta).await, 422, "insufficient_store_credit");

        let other = gift_card(&shop, "5").await;
        assert_eq!(enter(&shop, &a, &ta, &other).await.0, 200);
        let (status, canceled) = as_admin(&shop, "POST", &format!("/gift_cards/{}/cancel", other["id"].as_str().unwrap()), None).await;
        assert_eq!((status, &canceled["status"], &canceled["amount_remaining"]), (200, &json!("canceled"), &json!("5.00")), "{canceled}");
        assert_eq!(cart_of(&shop, &a, &ta).await["gift_card_total"], "0.00");
        refused(&complete(&shop, &a, &ta).await, 422, "insufficient_store_credit");
    }

    #[tokio::test]
    async fn expected_amount_due_guards_payments_and_completion() {
        let shop = shop("expect@example.com", "Expect Shop").await;
        let variant = live_variant(&shop, "Expect Tote", 10).await;
        let m = member(&shop).await;
        m.credit(&shop, "17").await;
        let (a, ta) = m.cart(&shop, variant).await;
        let (b, tb) = m.cart(&shop, variant).await;
        m.spend(&shop, &a, &ta).await;
        m.spend(&shop, &b, &tb).await;
        let due = |amount: &str| Some(json!({"expected_amount_due": amount}));
        let payments = format!("/carts/{b}/payments");
        let completion = format!("/carts/{b}/complete");
        refused(&m.send(&shop, "POST", &payments, &tb, due("18.00")).await, 409, "cart_changed");
        assert_eq!(m.send(&shop, "POST", &payments, &tb, Some(json!({"expected_amount_due": 1}))).await.0, 422);
        assert_eq!(m.send(&shop, "POST", &payments, &tb, due("1.00")).await.0, 201);
        assert_eq!(m.pay(&shop, &a, &ta).await.0, 201);
        assert_eq!(m.complete(&shop, &a, &ta).await.0, 200);

        // Another request used up the one-time warning.
        refused(&m.complete(&shop, &b, &tb).await, 422, "insufficient_store_credit");
        refused(&m.send(&shop, "POST", &completion, &tb, due("1.00")).await, 409, "cart_changed");
        refused(&m.send(&shop, "POST", &payments, &tb, due("1.00")).await, 409, "cart_changed");
        assert_eq!(count(&shop, "orders", "id IS NOT NULL").await, 1);
        let (status, placed) = m.send(&shop, "POST", &completion, &tb, due("18.00")).await;
        assert_eq!(status, 200, "{placed}");
    }

    /// Leave a live draft of `cart` whose payments have not started.
    async fn leave_draft(shop: &Shop, m: &Member, cart: &str, token: &str) {
        assert_eq!(m.pay(shop, cart, token).await.0, 201);
        update_payments(
            shop,
            "UPDATE payments SET status = 'processing', operation = 'authorize', operation_id = id, \
             operation_started_at = now(), operation_sent_at = now(), previous_status = status, attempt = attempt + 1 \
             WHERE store_id = $1::uuid AND status = 'checkout' AND store_credit_id IS NULL",
            "UPDATE payments SET status = 'processing', operation = 'authorize', operation_id = id, \
             operation_started_at = datetime('now'), operation_sent_at = datetime('now'), previous_status = status, \
             attempt = attempt + 1 WHERE store_id = ? AND status = 'checkout' AND store_credit_id IS NULL",
        )
        .await;
        let ctx = TenantContext::new(shop.store_id, "test");
        let running = ecom_checkout::complete(
            &shop.kernel_db,
            &shop.ports,
            &ctx,
            Uuid::parse_str(cart).unwrap(),
            Some(token),
            Some(Uuid::parse_str(&m.id).unwrap()),
            None,
        );
        tokio::select! {
            done = running => panic!("complete returned while the claim was in flight: {done:?}"),
            () = await_draft(shop, &[]) => {}
        }
        update_payments(
            shop,
            "UPDATE payments SET status = 'checkout' WHERE store_id = $1::uuid AND status = 'processing'",
            "UPDATE payments SET status = 'checkout' WHERE store_id = ? AND status = 'processing'",
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn only_the_owner_spends_store_credit() {
        let shop = shop("owner@example.com", "Owner Shop").await;
        let variant = live_variant(&shop, "Owner Tote", 10).await;
        let m = member(&shop).await;
        m.credit(&shop, "6").await;
        let (cart, token) = m.cart(&shop, variant).await;
        m.spend(&shop, &cart, &token).await;
        refused(&as_store(&shop, "POST", &format!("/carts/{cart}/payments"), &token, Some(json!({}))).await, 401, "authentication_required");
        assert_eq!(m.pay(&shop, &cart, &token).await.0, 201);
        let ctx = TenantContext::new(shop.store_id, "system:payments");
        let id = Uuid::parse_str(&cart).unwrap();
        let trusted = shop.ports.cart.complete_after_payment(&shop.kernel_db, &shop.ports, &ctx, id).await;
        assert_eq!(trusted.unwrap_err().code, "authentication_required");

        leave_draft(&shop, &m, &cart, &token).await;
        refused(&complete(&shop, &cart, &token).await, 401, "authentication_required");
        let stale = Some(json!({"expected_amount_due": "18.00"}));
        refused(&m.send(&shop, "POST", &format!("/carts/{cart}/complete"), &token, stale).await, 409, "cart_changed");
        assert_eq!(count(&shop, "store_credit_events", "action = 'capture'").await, 0);
        let (status, placed) = m.complete(&shop, &cart, &token).await;
        assert_eq!(status, 200, "{placed}");
        assert_eq!(placed["order"]["store_credit_total"], "6.00");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn abandoned_drafts_return_captured_store_credit() {
        let (shop, provider) = fake_shop("abandoned@example.com", "Abandoned Shop").await;
        let variant = live_variant(&shop, "Abandoned Tote", 10).await;
        let m = member(&shop).await;
        m.credit(&shop, "6").await;
        let (cart, token) = m.cart(&shop, variant).await;
        m.spend(&shop, &cart, &token).await;
        leave_draft(&shop, &m, &cart, &token).await;
        let tx = begin(&shop).await;
        let draft = shop.ports.order.for_cart(&tx, Uuid::parse_str(&cart).unwrap()).await.unwrap().unwrap().order_id;
        tx.commit().await.unwrap();

        // A crash after the credit was captured and before the provider was asked.
        provider.blocked.store(true, std::sync::atomic::Ordering::SeqCst);
        let ctx = TenantContext::new(shop.store_id, "test");
        let running = shop.ports.payment.process(&ctx, draft);
        tokio::select! {
            done = running => panic!("payment returned while blocked: {done:?}"),
            () = eventually(&shop, "payments", "status = 'processing' AND order_id IS NOT NULL", 1) => {}
        }
        provider.blocked.store(false, std::sync::atomic::Ordering::SeqCst);
        update_payments(
            &shop,
            "UPDATE payments SET status = 'checkout' WHERE store_id = $1::uuid AND status = 'processing'",
            "UPDATE payments SET status = 'checkout' WHERE store_id = ? AND status = 'processing'",
        )
        .await;
        assert_eq!(credits(&shop).await[0]["amount_remaining"], "0.00");
        update_payments(
            &shop,
            "UPDATE carts SET completing_at = now() - interval '6 minutes' WHERE store_id = $1::uuid AND completing_at IS NOT NULL",
            "UPDATE carts SET completing_at = datetime('now', '-6 minutes') WHERE store_id = ? AND completing_at IS NOT NULL",
        )
        .await;
        let (status, edited) = add_item(&shop, &cart, &token, variant, 1).await;
        assert_eq!(status, 200, "{edited}");
        assert_eq!(count(&shop, "orders", "status = 'draft'").await, 0);
        assert_eq!(count(&shop, "store_credit_events", "action = 'void'").await, 1);
        assert_eq!(credits(&shop).await[0]["amount_remaining"], "6.00");
        assert_eq!(edited["store_credit_total"], "6.00");
    }
}

#[tokio::test]
async fn server_handlers_deliver_paid_digital_orders() {
    use serde_json::json;
    let shop = shop("digital@example.com", "Digital Shop").await;
    let ctx = TenantContext::new(shop.store_id, "test");
    let staff = |method: &'static str, path: String, body: Option<serde_json::Value>| {
        let shop = &shop;
        async move {
            let (status, out) = as_admin(shop, method, &path, body).await;
            assert!(status < 300, "{method} {path}: {status} {out}");
            out
        }
    };
    let store = staff("GET", "/store".into(), None).await;
    staff("PATCH", "/store".into(), Some(json!({"storefront_url": "https://shop.example", "lock_version": store["lock_version"]}))).await;
    let profiles = staff("GET", "/delivery_profiles".into(), None).await;
    let digital = profiles["data"].as_array().unwrap().iter().find(|p| p["kind"] == "digital").unwrap()["id"].clone();
    let product = staff("POST", "/products".into(), Some(json!({"name": "Guide", "price": {"amount": "12", "currency": "USD"}, "delivery_profile_id": digital}))).await;
    let pid = product["id"].as_str().unwrap();
    let meta = ecom_kernel::ports::dto::FileMeta { filename: "guide.pdf".into(), content_type: "application/pdf".into() };
    let file = shop.ports.file.put_private(&ctx, b"%PDF guide", meta).await.unwrap();
    staff("POST", format!("/products/{pid}/digital_assets"), Some(json!({"file_token": file.id}))).await;
    staff("POST", format!("/products/{pid}/activate"), Some(json!({}))).await;

    let place = || async {
        let (cart_id, token) = create_cart(&shop).await;
        let path = format!("/carts/{cart_id}");
        let item = json!({"variant_id": product["default_variant_id"], "quantity": 1});
        assert_eq!(as_store(&shop, "POST", &format!("{path}/items"), &token, Some(item)).await.0, 200);
        assert_eq!(as_store(&shop, "PATCH", &path, &token, Some(json!({"email": "buyer@example.com"}))).await.0, 200);
        pay(&shop, &cart_id, &token, false).await;
        let (status, done) = complete(&shop, &cart_id, &token).await;
        assert_eq!(status, 200, "{done}");
        done["order"]["id"].as_str().unwrap().to_string()
    };
    let jobs = jobs_of(&shop);
    let delivered = || count(&shop, "fulfillments", "fulfillment_type = 'digital' AND status = 'fulfilled'");
    let mailed = || count(&shop, "email_deliveries", "key = 'order.digital_links'");

    // Paid before its placement is handled.
    let first = place().await;
    shop.ports.payment.capture(&ctx, &shop.ports, payment_of(&shop, &first).await, None).await.unwrap();
    update_payments(
        &shop,
        "DELETE FROM outbox_events WHERE store_id = $1::uuid AND name = 'fulfillment.auto_fulfill'",
        "DELETE FROM outbox_events WHERE store_id = ? AND name = 'fulfillment.auto_fulfill'",
    )
    .await;
    jobs.run_once().await.unwrap();
    assert_eq!((delivered().await, mailed().await), (1, 1));

    // Paid after its placement was handled.
    let second = place().await;
    jobs.run_once().await.unwrap();
    assert_eq!((delivered().await, mailed().await), (1, 1));
    shop.ports.payment.capture(&ctx, &shop.ports, payment_of(&shop, &second).await, None).await.unwrap();
    jobs.run_once().await.unwrap();
    assert_eq!((delivered().await, mailed().await), (2, 2));
    assert_eq!(count(&shop, "digital_links", "id IS NOT NULL").await, 2);
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("ecom-complete-{}", shop.store_id)));
}

async fn shipped_return(shop: &Shop, variant: Uuid) -> (String, String) {
    let (order, _) = placed_order(shop, variant, 1).await;
    let ctx = TenantContext::new(shop.store_id, "test");
    shop.ports.payment.capture(&ctx, &shop.ports, payment_of(shop, &order).await, None).await.unwrap();
    let (status, shipped) = fulfill(shop, &order).await;
    assert_eq!(status, 200, "{shipped}");
    let item = shipped["items"][0]["id"].as_str().unwrap().to_string();
    let (status, created) = as_admin(
        shop,
        "POST",
        &format!("/orders/{order}/returns"),
        Some(serde_json::json!({"items": [{"fulfillment_item_id": item, "quantity": 1}]})),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let rid = created["id"].as_str().unwrap().to_string();
    assert_eq!(as_admin(shop, "POST", &format!("/orders/{order}/returns/{rid}/approve"), Some(serde_json::json!({}))).await.0, 200);
    assert_eq!(as_admin(shop, "POST", &format!("/orders/{order}/returns/{rid}/receive"), Some(serde_json::json!({}))).await.0, 200);
    (order, rid)
}

#[tokio::test]
async fn return_refund_once() {
    let shop = shop("return-refund@example.com", "Return Refund").await;
    let variant = live_variant(&shop, "Return Tote", 6).await;
    let (order, rid) = shipped_return(&shop, variant).await;
    let refunds = |key: &str| {
        let app = shop.app.clone();
        let mut headers = admin(&shop);
        headers.push(("idempotency-key", key.into()));
        let path = format!("/api/v1/admin/orders/{order}/returns/{rid}/refund");
        tokio::spawn(async move { call(app, "POST", &path, &headers, Some(serde_json::json!({}))).await })
    };
    let (a, b) = tokio::join!(refunds("refund-a"), refunds("refund-b"));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert!(a.0 == 200 || b.0 == 200, "{a:?} {b:?}");
    let listed = as_admin(&shop, "GET", &format!("/orders/{order}/refunds"), None).await.1;
    let completed = listed["data"].as_array().unwrap().iter().filter(|r| r["status"] == "completed").count();
    assert_eq!(completed, 1, "{listed}");
}

#[tokio::test]
async fn return_refund_replay() {
    let shop = shop("return-replay@example.com", "Return Replay").await;
    let variant = live_variant(&shop, "Replay Tote", 4).await;
    let (order, rid) = shipped_return(&shop, variant).await;
    let path = format!("/orders/{order}/returns/{rid}/refund");
    let mut headers = admin(&shop);
    headers.push(("idempotency-key", "refund-once".into()));
    let first = call(shop.app.clone(), "POST", &format!("/api/v1/admin{path}"), &headers, Some(serde_json::json!({}))).await;
    assert_eq!(first.0, 200, "{}", first.1);
    let second = call(shop.app.clone(), "POST", &format!("/api/v1/admin{path}"), &headers, Some(serde_json::json!({}))).await;
    assert_eq!(second.0, 200, "{}", second.1);
    let listed = as_admin(&shop, "GET", &format!("/orders/{order}/refunds"), None).await.1;
    assert_eq!(listed["data"].as_array().unwrap().len(), 1, "{listed}");
}

#[tokio::test]
async fn discounted_return_refund_amount() {
    let shop = shop("return-discount@example.com", "Return Discount").await;
    promotion(&shop, serde_json::json!({"name": "Ten", "kind": "automatic", "actions": percent_off("10")})).await;
    let variant = live_variant(&shop, "Discount Tote", 4).await;
    let (order, rid) = shipped_return(&shop, variant).await;
    let (status, refunded) = as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({}))).await;
    assert_eq!(status, 200, "{refunded}");
    assert_eq!(refunded["settlement_amount"], "16.20");
}

#[tokio::test]
async fn customer_return_refunds_to_payment_or_credit() {
    let shop = shop("return-credit@example.com", "Return Credit").await;
    let variant = live_variant(&shop, "Credit Tote", 8).await;
    let member = stored_value::member(&shop).await;
    member.credit(&shop, "18.00").await;
    let (cart, token) = member.cart(&shop, variant).await;
    member.spend(&shop, &cart, &token).await;
    let (status, done) = member
        .send(&shop, "POST", &format!("/carts/{cart}/complete"), &token, Some(serde_json::json!({})))
        .await;
    assert_eq!(status, 200, "{done}");
    let order = done["order"]["id"].as_str().unwrap().to_string();
    assert_eq!(fulfill(&shop, &order).await.0, 200);
    let item = as_admin(&shop, "GET", &format!("/orders/{order}/fulfillments"), None).await.1;
    let item = item["data"].as_array().and_then(|r| r[0]["items"][0]["id"].as_str()).or_else(|| item[0]["items"][0]["id"].as_str()).unwrap().to_string();
    let created = as_admin(&shop, "POST", &format!("/orders/{order}/returns"), Some(serde_json::json!({"items": [{"fulfillment_item_id": item, "quantity": 1}]}))).await;
    assert_eq!(created.0, 201, "{}", created.1);
    let rid = created.1["id"].as_str().unwrap();
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/approve"), Some(serde_json::json!({}))).await;
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/receive"), Some(serde_json::json!({}))).await;
    let (status, refunded) = as_admin(
        &shop,
        "POST",
        &format!("/orders/{order}/returns/{rid}/refund"),
        Some(serde_json::json!({"refund_method": "store_credit"})),
    )
    .await;
    assert_eq!(status, 200, "{refunded}");
    assert_eq!(refunded["refund_method"], "store_credit");
    let credits = stored_value::credits(&shop).await;
    assert!(credits.iter().any(|c| c["amount"] == "18.00" || c["amount_remaining"] == "18.00"), "{credits:?}");
}

#[tokio::test]
async fn jpy_return_refund_keeps_zero_decimals() {
    let shop = shop("return-jpy@example.com", "Return Jpy").await;
    update_payments(
        &shop,
        "UPDATE markets SET currency = 'JPY' WHERE store_id = $1::uuid",
        "UPDATE markets SET currency = 'JPY' WHERE store_id = ?",
    )
    .await;
    let (status, product) = as_admin(
        &shop,
        "POST",
        "/products",
        Some(serde_json::json!({"name": "Yen Return", "price": {"amount": "1500", "currency": "JPY"}, "stock": 4})),
    )
    .await;
    assert_eq!(status, 201, "{product}");
    let pid = product["id"].as_str().unwrap();
    as_admin(&shop, "POST", &format!("/products/{pid}/activate"), Some(serde_json::json!({}))).await;
    let variant = Uuid::parse_str(product["default_variant_id"].as_str().unwrap()).unwrap();
    let (order, rid) = shipped_return(&shop, variant).await;
    let (status, refunded) = as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({}))).await;
    assert_eq!(status, 200, "{refunded}");
    assert_eq!(refunded["settlement_amount"], "1500");
}

#[tokio::test]
async fn gift_card_customer_return_refunds_to_payment_or_credit() {
    let shop = shop("return-gift@example.com", "Return Gift").await;
    let variant = live_variant(&shop, "Gift Tote", 8).await;
    let member = stored_value::member(&shop).await;

    let card = stored_value::gift_card(&shop, "18").await;
    let (cart, token) = member.cart(&shop, variant).await;
    assert_eq!(member.send(&shop, "POST", &format!("/carts/{cart}/discount_codes"), &token, Some(serde_json::json!({"code": card["code"]}))).await.0, 200);
    let (status, done) = member.send(&shop, "POST", &format!("/carts/{cart}/complete"), &token, Some(serde_json::json!({}))).await;
    assert_eq!(status, 200, "{done}");
    let order = done["order"]["id"].as_str().unwrap().to_string();
    assert_eq!(fulfill(&shop, &order).await.0, 200);
    let item = as_admin(&shop, "GET", &format!("/orders/{order}/fulfillments"), None).await.1;
    let item = item["data"].as_array().and_then(|r| r[0]["items"][0]["id"].as_str()).or_else(|| item[0]["items"][0]["id"].as_str()).unwrap().to_string();
    let created = as_admin(&shop, "POST", &format!("/orders/{order}/returns"), Some(serde_json::json!({"items": [{"fulfillment_item_id": item, "quantity": 1}]}))).await;
    assert_eq!(created.0, 201, "{}", created.1);
    let rid = created.1["id"].as_str().unwrap().to_string();
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/approve"), Some(serde_json::json!({}))).await;
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/receive"), Some(serde_json::json!({}))).await;
    let (status, refunded) = as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({}))).await;
    assert_eq!(status, 200, "{refunded}");
    let restored = as_admin(&shop, "GET", &format!("/gift_cards/{}", card["id"].as_str().unwrap()), None).await.1;
    assert_eq!(restored["amount_remaining"], "18.00", "{restored}");

    member.credit(&shop, "18.00").await;
    let (cart, token) = member.cart(&shop, variant).await;
    member.spend(&shop, &cart, &token).await;
    let (status, done) = member.send(&shop, "POST", &format!("/carts/{cart}/complete"), &token, Some(serde_json::json!({}))).await;
    assert_eq!(status, 200, "{done}");
    let order = done["order"]["id"].as_str().unwrap().to_string();
    assert_eq!(fulfill(&shop, &order).await.0, 200);
    let item = as_admin(&shop, "GET", &format!("/orders/{order}/fulfillments"), None).await.1;
    let item = item["data"].as_array().and_then(|r| r[0]["items"][0]["id"].as_str()).or_else(|| item[0]["items"][0]["id"].as_str()).unwrap().to_string();
    let created = as_admin(&shop, "POST", &format!("/orders/{order}/returns"), Some(serde_json::json!({"items": [{"fulfillment_item_id": item, "quantity": 1}]}))).await;
    assert_eq!(created.0, 201, "{}", created.1);
    let rid = created.1["id"].as_str().unwrap().to_string();
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/approve"), Some(serde_json::json!({}))).await;
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/receive"), Some(serde_json::json!({}))).await;
    let (status, refunded) = as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({}))).await;
    assert_eq!(status, 200, "{refunded}");
    let credits = stored_value::credits(&shop).await;
    let remaining: Vec<_> = credits.iter().filter_map(|c| c["amount_remaining"].as_str()).collect();
    assert!(remaining.iter().any(|amount| *amount == "18.00"), "{credits:?}");
}

#[tokio::test]
async fn partial_return_refund_leaves_the_rest_refundable() {
    let shop = shop("return-partial@example.com", "Return Partial").await;
    let variant = live_variant(&shop, "Partial Tote", 4).await;
    let (order, rid) = shipped_return(&shop, variant).await;
    let (status, first) = as_admin(
        &shop,
        "POST",
        &format!("/orders/{order}/returns/{rid}/refund"),
        Some(serde_json::json!({"amount": "5.00"})),
    )
    .await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["status"], "received");
    assert_eq!(first["settlement_amount"], "5.00");
    assert_eq!(first["refundable_total"], "13.00");
    let (status, second) = as_admin(
        &shop,
        "POST",
        &format!("/orders/{order}/returns/{rid}/refund"),
        Some(serde_json::json!({"amount": "13.00"})),
    )
    .await;
    assert_eq!(status, 200, "{second}");
    assert_eq!(second["status"], "refunded");
    assert_eq!(second["settlement_amount"], "18.00");
    assert_eq!(second["refundable_total"], "0.00");
    let listed = as_admin(&shop, "GET", &format!("/orders/{order}/refunds"), None).await.1;
    let paid: Vec<_> = listed["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["status"] == "completed")
        .map(|row| row["amount"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(paid.len(), 2, "{listed}");
}

#[tokio::test]
async fn store_credit_return_refund_respects_payment_refunds() {
    let shop = shop("return-room@example.com", "Return Room").await;
    let variant = live_variant(&shop, "Room Tote", 4).await;
    let member = stored_value::member(&shop).await;
    let (cart, token) = member.cart(&shop, variant).await;
    assert_eq!(
        member
            .send(&shop, "POST", &format!("/carts/{cart}/payments"), &token, Some(serde_json::json!({})))
            .await
            .0,
        201
    );
    let (status, done) = member
        .send(&shop, "POST", &format!("/carts/{cart}/complete"), &token, Some(serde_json::json!({})))
        .await;
    assert_eq!(status, 200, "{done}");
    let order = done["order"]["id"].as_str().unwrap().to_string();
    let ctx = TenantContext::new(shop.store_id, "test");
    shop.ports.payment.capture(&ctx, &shop.ports, payment_of(&shop, &order).await, None).await.unwrap();
    assert_eq!(fulfill(&shop, &order).await.0, 200);
    refund(&shop, &order, "18.00", true).await;
    let item = as_admin(&shop, "GET", &format!("/orders/{order}/fulfillments"), None).await.1;
    let item = item["data"].as_array().and_then(|r| r[0]["items"][0]["id"].as_str()).or_else(|| item[0]["items"][0]["id"].as_str()).unwrap().to_string();
    let created = as_admin(&shop, "POST", &format!("/orders/{order}/returns"), Some(serde_json::json!({"items": [{"fulfillment_item_id": item, "quantity": 1}]}))).await;
    assert_eq!(created.0, 201, "{}", created.1);
    let rid = created.1["id"].as_str().unwrap().to_string();
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/approve"), Some(serde_json::json!({}))).await;
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/receive"), Some(serde_json::json!({}))).await;
    let before = stored_value::credits(&shop).await.len();
    let (status, refused) = as_admin(
        &shop,
        "POST",
        &format!("/orders/{order}/returns/{rid}/refund"),
        Some(serde_json::json!({"refund_method": "store_credit"})),
    )
    .await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["error"]["code"], "refund_amount_exceeds_balance");
    assert_eq!(stored_value::credits(&shop).await.len(), before);
}

#[tokio::test]
async fn return_refund_retry_clears_failed_settlement() {
    let shop = shop("return-retry@example.com", "Return Retry").await;
    let variant = live_variant(&shop, "Retry Tote", 4).await;
    let (order, rid) = shipped_return(&shop, variant).await;
    let (status, first) = as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({}))).await;
    assert_eq!(status, 200, "{first}");
    update_payments(
        &shop,
        "UPDATE refunds SET status = 'failed' WHERE store_id = $1::uuid",
        "UPDATE refunds SET status = 'failed' WHERE store_id = ?",
    )
    .await;
    let refund_id = as_admin(&shop, "GET", &format!("/orders/{order}/refunds"), None).await.1["data"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ctx = TenantContext::new(shop.store_id, "test");
    let mut tx = shop.kernel_db.begin(&ctx).await.unwrap();
    shop.ports
        .fulfillment
        .refund_settled(&mut tx, Uuid::parse_str(&refund_id).unwrap())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let listed = as_admin(&shop, "GET", &format!("/orders/{order}/returns"), None).await;
    assert_eq!(listed.0, 200, "{}", listed.1);
    let reopened = listed.1["data"].as_array().unwrap().iter().find(|row| row["id"] == rid).unwrap();
    assert_eq!(reopened["status"], "received", "{listed:?}");
    let (status, refunded) = as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({}))).await;
    assert_eq!(status, 200, "{refunded}");
    assert_eq!(refunded["status"], "refunded", "{refunded}");
    assert_eq!(refunded["settlement_status"], "completed");
}

#[tokio::test]
async fn partial_receipt_refund_still_allows_later_receive() {
    let shop = shop("return-partial-receive@example.com", "Partial Receive").await;
    let variant = live_variant(&shop, "Partial Receive Tote", 6).await;
    let (order, _) = placed_order(&shop, variant, 2).await;
    let ctx = TenantContext::new(shop.store_id, "test");
    shop.ports.payment.capture(&ctx, &shop.ports, payment_of(&shop, &order).await, None).await.unwrap();
    let (status, shipped) = fulfill(&shop, &order).await;
    assert_eq!(status, 200, "{shipped}");
    let item = shipped["items"][0]["id"].as_str().unwrap().to_string();
    let line = {
        let created = as_admin(&shop, "POST", &format!("/orders/{order}/returns"), Some(serde_json::json!({"items": [{"fulfillment_item_id": item, "quantity": 2}]}))).await;
        assert_eq!(created.0, 201, "{}", created.1);
        created.1["id"].as_str().unwrap().to_string()
    };
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{line}/approve"), Some(serde_json::json!({}))).await;
    let listed = as_admin(&shop, "GET", &format!("/orders/{order}/returns"), None).await.1;
    let return_line = listed["data"][0]["lines"][0]["id"].as_str().unwrap().to_string();
    let received = as_admin(
        &shop,
        "POST",
        &format!("/orders/{order}/returns/{line}/receive"),
        Some(serde_json::json!({"items": [{"line_id": return_line, "quantity": 1}]})),
    )
    .await;
    assert_eq!(received.0, 200, "{}", received.1);
    let refunded = as_admin(&shop, "POST", &format!("/orders/{order}/returns/{line}/refund"), Some(serde_json::json!({}))).await;
    assert_eq!(refunded.0, 200, "{}", refunded.1);
    assert_eq!(refunded.1["status"], "received", "{}", refunded.1);
    let later = as_admin(
        &shop,
        "POST",
        &format!("/orders/{order}/returns/{line}/receive"),
        Some(serde_json::json!({"items": [{"line_id": return_line, "quantity": 1}]})),
    )
    .await;
    assert_eq!(later.0, 200, "{}", later.1);
    assert_eq!(later.1["lines"][0]["received_quantity"], 2);
}

#[tokio::test]
async fn requested_return_shows_full_refund_total() {
    let shop = shop("return-requested@example.com", "Requested Return").await;
    let variant = live_variant(&shop, "Requested Tote", 4).await;
    let (order, _) = placed_order(&shop, variant, 1).await;
    let ctx = TenantContext::new(shop.store_id, "test");
    shop.ports.payment.capture(&ctx, &shop.ports, payment_of(&shop, &order).await, None).await.unwrap();
    let (status, shipped) = fulfill(&shop, &order).await;
    assert_eq!(status, 200, "{shipped}");
    let item = shipped["items"][0]["id"].as_str().unwrap().to_string();
    let created = as_admin(&shop, "POST", &format!("/orders/{order}/returns"), Some(serde_json::json!({"items": [{"fulfillment_item_id": item, "quantity": 1}]}))).await;
    assert_eq!(created.0, 201, "{}", created.1);
    assert_eq!(created.1["status"], "requested");
    assert_eq!(created.1["refund_total"], "18.00", "{}", created.1);
    assert_eq!(created.1["refundable_total"], "18.00", "{}", created.1);
    let rid = created.1["id"].as_str().unwrap();
    let refused = as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({}))).await;
    assert_eq!(refused.0, 422, "{}", refused.1);
    assert_eq!(refused.1["error"]["code"], "not_received");
}

#[tokio::test]
async fn failed_gift_card_refund_can_be_retried() {
    let shop = shop("return-gift-retry@example.com", "Gift Retry").await;
    let variant = live_variant(&shop, "Gift Retry Tote", 4).await;
    let card = stored_value::gift_card(&shop, "8").await;
    let (cart, token) = fill_cart(&shop, variant, 1).await;
    assert_eq!(as_store(&shop, "POST", &format!("/carts/{cart}/discount_codes"), &token, Some(serde_json::json!({"code": card["code"]}))).await.0, 200);
    assert_eq!(as_store(&shop, "POST", &format!("/carts/{cart}/payments"), &token, Some(serde_json::json!({}))).await.0, 201);
    let (status, placed) = complete(&shop, &cart, &token).await;
    assert_eq!(status, 200, "{placed}");
    let order = placed["order"]["id"].as_str().unwrap().to_string();
    let ctx = TenantContext::new(shop.store_id, "test");
    let payments = as_admin(&shop, "GET", &format!("/orders/{order}/payments"), None).await.1;
    for payment in payments["data"].as_array().unwrap() {
        if payment["status"] != "completed" {
            shop.ports.payment.capture(&ctx, &shop.ports, Uuid::parse_str(payment["id"].as_str().unwrap()).unwrap(), None).await.unwrap();
        }
    }
    assert_eq!(fulfill(&shop, &order).await.0, 200);
    let item = as_admin(&shop, "GET", &format!("/orders/{order}/fulfillments"), None).await.1["data"][0]["items"][0]["id"].as_str().unwrap().to_string();
    let created = as_admin(&shop, "POST", &format!("/orders/{order}/returns"), Some(serde_json::json!({"items": [{"fulfillment_item_id": item, "quantity": 1}]}))).await;
    let rid = created.1["id"].as_str().unwrap().to_string();
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/approve"), Some(serde_json::json!({}))).await;
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/receive"), Some(serde_json::json!({}))).await;
    assert_eq!(as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({}))).await.0, 200);
    let refunds = as_admin(&shop, "GET", &format!("/orders/{order}/refunds"), None).await.1;
    let gift = refunds["data"].as_array().unwrap().iter().find(|row| row["amount"] == "8.00").unwrap();
    update_payments(
        &shop,
        &format!("UPDATE refunds SET status = 'failed' WHERE store_id = $1::uuid AND id = '{}'", gift["id"].as_str().unwrap()),
        &format!("UPDATE refunds SET status = 'failed' WHERE store_id = ? AND id = x'{}'", gift["id"].as_str().unwrap().replace('-', "")),
    )
    .await;
    let mut tx = shop.kernel_db.begin(&ctx).await.unwrap();
    shop.ports.fulfillment.refund_settled(&mut tx, Uuid::parse_str(gift["id"].as_str().unwrap()).unwrap()).await.unwrap();
    tx.commit().await.unwrap();
    let retry = as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({"amount": "8.00"}))).await;
    assert_eq!(retry.0, 200, "{}", retry.1);
    let refunds = as_admin(&shop, "GET", &format!("/orders/{order}/refunds"), None).await.1;
    let completed = refunds["data"].as_array().unwrap().iter().filter(|row| row["status"] == "completed" && row["amount"] == "8.00").count();
    assert_eq!(completed, 1, "{refunds}");
    assert_eq!(retry.1["status"], "refunded", "{}", retry.1);
    assert_eq!(retry.1["settlement_amount"], "18.00", "{}", retry.1);
    let restored = as_admin(&shop, "GET", &format!("/gift_cards/{}", card["id"].as_str().unwrap()), None).await.1;
    assert_eq!(restored["amount_remaining"], "8.00", "{restored}");
}

#[tokio::test]
async fn failed_partial_stored_value_refund_can_be_retried() {
    let shop = shop("return-partial-credit@example.com", "Partial Credit").await;
    let variant = live_variant(&shop, "Partial Credit Tote", 4).await;
    let card = stored_value::gift_card(&shop, "20").await;
    let (cart, token) = fill_cart(&shop, variant, 1).await;
    assert_eq!(as_store(&shop, "POST", &format!("/carts/{cart}/discount_codes"), &token, Some(serde_json::json!({"code": card["code"]}))).await.0, 200);
    let paid = as_store(&shop, "POST", &format!("/carts/{cart}/payments"), &token, Some(serde_json::json!({}))).await;
    assert!(paid.0 == 200 || paid.0 == 201, "{}", paid.1);
    let (status, placed) = complete(&shop, &cart, &token).await;
    assert_eq!(status, 200, "{placed}");
    let order = placed["order"]["id"].as_str().unwrap().to_string();
    retry_partial_refund(&shop, &order).await;
    let restored = as_admin(&shop, "GET", &format!("/gift_cards/{}", card["id"].as_str().unwrap()), None).await.1;
    assert_eq!(restored["amount_remaining"], "7.00", "{restored}");
    let returns = as_admin(&shop, "GET", &format!("/orders/{order}/returns"), None).await.1;
    let rid = returns["data"][0]["id"].as_str().unwrap();
    let rest = as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({"amount": "13.00"}))).await;
    assert_eq!(rest.0, 200, "{}", rest.1);
    let restored = as_admin(&shop, "GET", &format!("/gift_cards/{}", card["id"].as_str().unwrap()), None).await.1;
    assert_eq!(restored["amount_remaining"], "20.00", "{restored}");

    let member = stored_value::member(&shop).await;
    member.credit(&shop, "20").await;
    let (mine, mt) = member.cart(&shop, variant).await;
    member.spend(&shop, &mine, &mt).await;
    let paid = member.send(&shop, "POST", &format!("/carts/{mine}/payments"), &mt, Some(serde_json::json!({}))).await;
    assert!(paid.0 == 200 || paid.0 == 201, "{}", paid.1);
    let (status, placed) = member.complete(&shop, &mine, &mt).await;
    assert_eq!(status, 200, "{placed}");
    let credit_order = placed["order"]["id"].as_str().unwrap().to_string();
    retry_partial_refund(&shop, &credit_order).await;
    assert_eq!(stored_value::credits(&shop).await[0]["amount_remaining"], "7.00");
    let returns = as_admin(&shop, "GET", &format!("/orders/{credit_order}/returns"), None).await.1;
    let rid = returns["data"][0]["id"].as_str().unwrap();
    let rest = as_admin(&shop, "POST", &format!("/orders/{credit_order}/returns/{rid}/refund"), Some(serde_json::json!({"amount": "13.00"}))).await;
    assert_eq!(rest.0, 200, "{}", rest.1);
    assert_eq!(stored_value::credits(&shop).await[0]["amount_remaining"], "20.00");
}

async fn retry_partial_refund(shop: &Shop, order: &str) {
    let ctx = TenantContext::new(shop.store_id, "test");
    let payments = as_admin(shop, "GET", &format!("/orders/{order}/payments"), None).await.1;
    for payment in payments["data"].as_array().unwrap() {
        if payment["status"] != "completed" {
            shop.ports.payment.capture(&ctx, &shop.ports, Uuid::parse_str(payment["id"].as_str().unwrap()).unwrap(), None).await.unwrap();
        }
    }
    assert_eq!(fulfill(shop, order).await.0, 200);
    let item = as_admin(shop, "GET", &format!("/orders/{order}/fulfillments"), None).await.1["data"][0]["items"][0]["id"].as_str().unwrap().to_string();
    let created = as_admin(shop, "POST", &format!("/orders/{order}/returns"), Some(serde_json::json!({"items": [{"fulfillment_item_id": item, "quantity": 1}]}))).await;
    assert_eq!(created.0, 201, "{}", created.1);
    let rid = created.1["id"].as_str().unwrap().to_string();
    as_admin(shop, "POST", &format!("/orders/{order}/returns/{rid}/approve"), Some(serde_json::json!({}))).await;
    as_admin(shop, "POST", &format!("/orders/{order}/returns/{rid}/receive"), Some(serde_json::json!({}))).await;
    let first = as_admin(shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({"amount": "5.00"}))).await;
    assert_eq!(first.0, 200, "{}", first.1);
    let refunds = as_admin(shop, "GET", &format!("/orders/{order}/refunds"), None).await.1;
    let partial = refunds["data"].as_array().unwrap().iter().find(|row| row["amount"] == "5.00" && row["status"] == "completed").unwrap();
    update_payments(
        shop,
        &format!("UPDATE refunds SET status = 'failed' WHERE store_id = $1::uuid AND id = '{}'", partial["id"].as_str().unwrap()),
        &format!("UPDATE refunds SET status = 'failed' WHERE store_id = ? AND id = x'{}'", partial["id"].as_str().unwrap().replace('-', "")),
    )
    .await;
    let mut tx = shop.kernel_db.begin(&ctx).await.unwrap();
    shop.ports.fulfillment.refund_settled(&mut tx, Uuid::parse_str(partial["id"].as_str().unwrap()).unwrap()).await.unwrap();
    tx.commit().await.unwrap();
    let retry = as_admin(shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({"amount": "5.00"}))).await;
    assert_eq!(retry.0, 200, "{}", retry.1);
}

#[tokio::test]
async fn two_line_return_refunds_only_received_lines() {
    let shop = shop("return-two-line@example.com", "Two Line Return").await;
    let first = live_variant(&shop, "First Tote", 4).await;
    let second = live_variant(&shop, "Second Tote", 4).await;
    let (cart, token) = fill_cart(&shop, first, 1).await;
    assert_eq!(
        as_store(&shop, "POST", &format!("/carts/{cart}/items"), &token, Some(serde_json::json!({"variant_id": second, "quantity": 1}))).await.0,
        200
    );
    pay(&shop, &cart, &token, false).await;
    let (status, placed) = complete(&shop, &cart, &token).await;
    assert_eq!(status, 200, "{placed}");
    let order = placed["order"]["id"].as_str().unwrap().to_string();
    let ctx = TenantContext::new(shop.store_id, "test");
    shop.ports.payment.capture(&ctx, &shop.ports, payment_of(&shop, &order).await, None).await.unwrap();
    let (status, shipped) = fulfill(&shop, &order).await;
    assert_eq!(status, 200, "{shipped}");
    let items = shipped["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{shipped}");
    let created = as_admin(
        &shop,
        "POST",
        &format!("/orders/{order}/returns"),
        Some(serde_json::json!({"items": [
            {"fulfillment_item_id": items[0]["id"], "quantity": 1},
            {"fulfillment_item_id": items[1]["id"], "quantity": 1}
        ]})),
    )
    .await;
    assert_eq!(created.0, 201, "{}", created.1);
    let rid = created.1["id"].as_str().unwrap().to_string();
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/approve"), Some(serde_json::json!({}))).await;
    let first_line = created.1["lines"][0]["id"].as_str().unwrap().to_string();
    let second_line = created.1["lines"][1]["id"].as_str().unwrap().to_string();
    let received = as_admin(
        &shop,
        "POST",
        &format!("/orders/{order}/returns/{rid}/receive"),
        Some(serde_json::json!({"items": [{"line_id": first_line, "quantity": 1}]})),
    )
    .await;
    assert_eq!(received.0, 200, "{}", received.1);
    assert_eq!(received.1["refund_total"], "18.00", "{}", received.1);
    assert_eq!(received.1["refundable_total"], "18.00", "{}", received.1);
    let refunded = as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({}))).await;
    assert_eq!(refunded.0, 200, "{}", refunded.1);
    assert_eq!(refunded.1["status"], "received", "{}", refunded.1);
    assert_eq!(refunded.1["settlement_amount"], "18.00", "{}", refunded.1);
    let later = as_admin(
        &shop,
        "POST",
        &format!("/orders/{order}/returns/{rid}/receive"),
        Some(serde_json::json!({"items": [{"line_id": second_line, "quantity": 1}]})),
    )
    .await;
    assert_eq!(later.0, 200, "{}", later.1);
    assert_eq!(later.1["refundable_total"], "18.00", "{}", later.1);
    let closed = as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({}))).await;
    assert_eq!(closed.0, 200, "{}", closed.1);
    assert_eq!(closed.1["status"], "refunded", "{}", closed.1);
    assert_eq!(closed.1["settlement_amount"], "36.00", "{}", closed.1);
}
#[tokio::test]
async fn split_refund_keeps_failed_sibling_visible() {
    let shop = shop("return-split@example.com", "Return Split").await;
    let variant = live_variant(&shop, "Split Tote", 4).await;
    let card = stored_value::gift_card(&shop, "8").await;
    let (cart, token) = fill_cart(&shop, variant, 1).await;
    assert_eq!(as_store(&shop, "POST", &format!("/carts/{cart}/discount_codes"), &token, Some(serde_json::json!({"code": card["code"]}))).await.0, 200);
    assert_eq!(as_store(&shop, "POST", &format!("/carts/{cart}/payments"), &token, Some(serde_json::json!({}))).await.0, 201);
    let (status, placed) = complete(&shop, &cart, &token).await;
    assert_eq!(status, 200, "{placed}");
    let order = placed["order"]["id"].as_str().unwrap().to_string();
    let ctx = TenantContext::new(shop.store_id, "test");
    let payments = as_admin(&shop, "GET", &format!("/orders/{order}/payments"), None).await.1;
    for payment in payments["data"].as_array().unwrap() {
        if payment["status"] != "completed" {
            shop.ports
                .payment
                .capture(&ctx, &shop.ports, Uuid::parse_str(payment["id"].as_str().unwrap()).unwrap(), None)
                .await
                .unwrap();
        }
    }
    assert_eq!(fulfill(&shop, &order).await.0, 200);
    let item = as_admin(&shop, "GET", &format!("/orders/{order}/fulfillments"), None).await.1;
    let item = item["data"][0]["items"][0]["id"].as_str().unwrap().to_string();
    let created = as_admin(&shop, "POST", &format!("/orders/{order}/returns"), Some(serde_json::json!({"items": [{"fulfillment_item_id": item, "quantity": 1}]}))).await;
    assert_eq!(created.0, 201, "{}", created.1);
    let rid = created.1["id"].as_str().unwrap().to_string();
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/approve"), Some(serde_json::json!({}))).await;
    as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/receive"), Some(serde_json::json!({}))).await;
    let refunded = as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({}))).await;
    assert_eq!(refunded.0, 200, "{refunded:?} {payments}");
    let listed = as_admin(&shop, "GET", &format!("/orders/{order}/refunds"), None).await.1;
    let rows = listed["data"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{listed}");
    let failed = rows.iter().min_by_key(|row| row["id"].as_str().unwrap()).unwrap();
    let kept = rows.iter().max_by_key(|row| row["id"].as_str().unwrap()).unwrap();
    update_payments(
        &shop,
        &format!("UPDATE refunds SET status = 'failed' WHERE store_id = $1::uuid AND id = '{}'", failed["id"].as_str().unwrap()),
        &format!("UPDATE refunds SET status = 'failed' WHERE store_id = ? AND id = x'{}'", failed["id"].as_str().unwrap().replace('-', "")),
    )
    .await;
    let mut tx = shop.kernel_db.begin(&ctx).await.unwrap();
    shop.ports
        .fulfillment
        .refund_settled(&mut tx, Uuid::parse_str(kept["id"].as_str().unwrap()).unwrap())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let listed = as_admin(&shop, "GET", &format!("/orders/{order}/returns"), None).await.1;
    assert_ne!(listed["data"][0]["settlement_status"], "completed", "{listed}");
}

#[tokio::test]
async fn later_partial_refund_event_uses_this_amount() {
    let shop = shop("return-event@example.com", "Return Event").await;
    let variant = live_variant(&shop, "Event Tote", 4).await;
    let (order, rid) = shipped_return(&shop, variant).await;
    assert_eq!(as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({"amount": "5.00"}))).await.0, 200);
    assert_eq!(as_admin(&shop, "POST", &format!("/orders/{order}/returns/{rid}/refund"), Some(serde_json::json!({"amount": "13.00"}))).await.0, 200);
    let ctx = TenantContext::new(shop.store_id, "test");
    let tx = shop.kernel_db.begin(&ctx).await.unwrap();
    let rows = tx
        .conn()
        .query_all_raw(sql_for(
            &tx,
            "SELECT payload::text AS payload FROM outbox_events WHERE store_id = $1::uuid AND name = 'return.refund_completed' ORDER BY id",
            "SELECT payload FROM outbox_events WHERE store_id = ? AND name = 'return.refund_completed' ORDER BY id",
        ))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let amounts: Vec<String> = rows
        .iter()
        .map(|row| {
            let payload: serde_json::Value = serde_json::from_str(&row.try_get::<String>("", "payload").unwrap()).unwrap();
            payload["amount"].as_str().unwrap().to_string()
        })
        .collect();
    assert_eq!(amounts, ["5.00", "13.00"]);
}

#[tokio::test]
async fn probed_desk_requirement_stays_on_checkout() {
    let mut shop = shop("probe@example.com", "Probe Shop").await;
    let host = ecom_plugin_host::Host::new(shop.kernel_db.pool().clone()).expect("host");
    let manifest = ecom_plugin_host::DESK_MANIFEST;
    host.install_package_approved(ecom_plugin_host::Package {
        manifest: ecom_plugin_host::parse_manifest(manifest).expect("manifest"),
        manifest_toml: manifest.into(),
        component: ecom_plugin_host::DESK_WASM.to_vec(),
        source_kind: "file",
        source_ref: "plugins/acme.desk".into(),
        bundled: false,
        digest: None,
        archive: None,
        publisher_key_id: None,
        migrations: vec![(
            "0001_notes.toml".into(),
            include_str!("../../../plugins/acme.desk/migrations/0001_notes.toml").into(),
        )],
    })
    .await
    .expect("install desk");
    let tenant = TenantContext::new(shop.store_id, "test");
    host.enable_for_store(&tenant, "acme.desk")
        .await
        .expect("enable desk");
    let plugins = ecom_test_support::fixture_plugins(&shop.kernel_db).await;
    let mut ports = ecom_api::commerce_ports(shop.kernel_db.clone(), plugins.clone());
    ports.file = shop.ports.file.clone();
    let kernel = Kernel::with_ports(shop.kernel_db.clone(), plugins, ports.clone());
    shop.ports = ports;
    shop.app = build_router(AppState::new(
        shop.kernel_db.clone(),
        shop.keys.clone(),
        kernel,
    ));
    let variant = live_variant(&shop, "Probe Tote", 2).await;
    let (cart_id, token) = fill_cart(&shop, variant, 1).await;
    pay(&shop, &cart_id, &token, false).await;
    let tx = shop.kernel_db.begin(&tenant).await.expect("suspend");
    let lookup = match shop.kernel_db.pool().dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT sp.id::text AS id FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = $1::uuid AND i.key = 'acme.desk'"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT sp.id AS id FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = ? AND i.key = 'acme.desk'"
        }
    };
    let lookup_values = match shop.kernel_db.pool().dialect() {
        ecom_db::Dialect::Postgres => vec![shop.store_id.to_string().into()],
        ecom_db::Dialect::Sqlite => vec![shop.store_id.as_bytes().to_vec().into()],
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            shop.kernel_db.pool().conn().get_database_backend(),
            lookup,
            lookup_values,
        ))
        .await
        .expect("store plugin")
        .expect("row");
    let store_plugin_id = match shop.kernel_db.pool().dialect() {
        ecom_db::Dialect::Postgres => {
            Uuid::parse_str(&row.try_get::<String>("", "id").expect("id")).expect("uuid")
        }
        ecom_db::Dialect::Sqlite => {
            Uuid::from_slice(&row.try_get::<Vec<u8>>("", "id").expect("id")).expect("uuid")
        }
    };
    let suspend = match shop.kernel_db.pool().dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE store_plugins SET status = 'suspended' WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE store_plugins SET status = 'suspended' WHERE store_id = ? AND id = ?"
        }
    };
    let id_values = match shop.kernel_db.pool().dialect() {
        ecom_db::Dialect::Postgres => vec![
            shop.store_id.to_string().into(),
            store_plugin_id.to_string().into(),
        ],
        ecom_db::Dialect::Sqlite => vec![
            shop.store_id.as_bytes().to_vec().into(),
            store_plugin_id.as_bytes().to_vec().into(),
        ],
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            shop.kernel_db.pool().conn().get_database_backend(),
            suspend,
            id_values,
        ))
        .await
        .expect("suspend");
    let open = match shop.kernel_db.pool().dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE plugin_circuit_breakers SET status = 'open', failure_count = 5, open_count = 1, \
             retry_at = now() - interval '1 second', updated_at = now() \
             WHERE store_id = $1::uuid AND store_plugin_id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE plugin_circuit_breakers SET status = 'open', failure_count = 5, open_count = 1, \
             retry_at = datetime('now', '-1 second'), updated_at = datetime('now') \
             WHERE store_id = ? AND store_plugin_id = ?"
        }
    };
    let open_values = match shop.kernel_db.pool().dialect() {
        ecom_db::Dialect::Postgres => vec![
            shop.store_id.to_string().into(),
            store_plugin_id.to_string().into(),
        ],
        ecom_db::Dialect::Sqlite => vec![
            shop.store_id.as_bytes().to_vec().into(),
            store_plugin_id.as_bytes().to_vec().into(),
        ],
    };
    let updated = tx
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            shop.kernel_db.pool().conn().get_database_backend(),
            open,
            open_values.clone(),
        ))
        .await
        .expect("open breaker");
    if updated.rows_affected() == 0 {
        let insert = match shop.kernel_db.pool().dialect() {
            ecom_db::Dialect::Postgres => {
                "INSERT INTO plugin_circuit_breakers \
                 (id, store_id, store_plugin_id, status, failure_count, open_count, retry_at, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3::uuid, 'open', 5, 1, now() - interval '1 second', now(), now())"
            }
            ecom_db::Dialect::Sqlite => {
                "INSERT INTO plugin_circuit_breakers \
                 (id, store_id, store_plugin_id, status, failure_count, open_count, retry_at, created_at, updated_at) \
                 VALUES (?, ?, ?, 'open', 5, 1, datetime('now', '-1 second'), datetime('now'), datetime('now'))"
            }
        };
        let breaker_id = Uuid::now_v7();
        let insert_values = match shop.kernel_db.pool().dialect() {
            ecom_db::Dialect::Postgres => vec![
                breaker_id.to_string().into(),
                shop.store_id.to_string().into(),
                store_plugin_id.to_string().into(),
            ],
            ecom_db::Dialect::Sqlite => vec![
                breaker_id.as_bytes().to_vec().into(),
                shop.store_id.as_bytes().to_vec().into(),
                store_plugin_id.as_bytes().to_vec().into(),
            ],
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                shop.kernel_db.pool().conn().get_database_backend(),
                insert,
                insert_values,
            ))
            .await
            .expect("breaker");
    }
    tx.commit().await.expect("commit suspend");
    // This cart read is the first checkout after retry_at. Complete later
    // reloads requirements after the probe has already restored enabled, so
    // the first response is the one that must still carry the desk requirement.
    let probed = cart_of(&shop, &cart_id, &token).await;
    let requirements = probed["requirements"].as_array().expect("requirements");
    assert!(
        requirements
            .iter()
            .any(|row| row["code"] == "acme.desk.desk_required"),
        "{probed}"
    );
    let (status, refused) = complete(&shop, &cart_id, &token).await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["error"]["code"], "checkout_incomplete");
    assert_ne!(refused["kind"], "order");
    let details = refused["error"]["details"]["requirements"]
        .as_array()
        .expect("complete requirements");
    assert!(
        details
            .iter()
            .any(|row| row["code"] == "acme.desk.desk_required"),
        "{refused}"
    );
    let cart = cart_of(&shop, &cart_id, &token).await;
    assert!(cart["order_id"].is_null(), "{cart}");
}
