use ecom_api::{AppState, build_router};
use ecom_db::Dialect;
use ecom_identity::{AuthKeys, SetupInput, consume_setup, create_secret_key, issue_setup_token};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    state: AppState,
    store_id: Uuid,
    token: String,
    app: axum::Router,
    files: std::path::PathBuf,
}

impl Drop for Shop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.files);
    }
}

async fn shop() -> Shop {
    let test_db = TestDb::new().await;
    let db = Db::new(test_db.db().clone());
    let keys = AuthKeys::generate().expect("keys");
    let token = issue_setup_token(&db, &keys).await.expect("issue");
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "owner@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Pay".into(),
            last_name: "Ments".into(),
            store_name: "Payment Store".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-files-{}", setup.store_id));
    let plugins = ecom_test_support::fixture_plugins(&db).await;
    let state = AppState::commerce_with_plugins(db, keys, files.clone(), plugins);
    Shop {
        _db: test_db,
        app: build_router(state.clone()),
        state,
        store_id: setup.store_id,
        token: setup.access_token,
        files,
    }
}

impl Shop {
    async fn send(&self, token: &str, method: &str, path: &str, key: Option<&str>, body: Value) -> (u16, Value) {
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(format!("/api/v1/admin{path}"))
            .header("authorization", format!("Bearer {token}"))
            .header("x-ecom-store-id", self.store_id.to_string())
            .header("content-type", "application/json");
        if let Some(key) = key {
            builder = builder.header("idempotency-key", key);
        }
        let payload = if body.is_null() { Vec::new() } else { serde_json::to_vec(&body).unwrap() };
        let response = self.app.clone().oneshot(builder.body(axum::body::Body::from(payload)).unwrap()).await.unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        self.send(&self.token, method, path, None, body).await
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.call("GET", path, Value::Null).await;
        assert_eq!(status, 200, "{body}");
        body
    }

    /// Runs SQL where `$1` is the store and `$2..` are `ids`. `MONEY` is 20 and `BYTES` a blob.
    async fn exec(&self, sql: &str, ids: &[Uuid]) -> u64 {
        let tx = self.state.db.begin(&TenantContext::new(self.store_id, "test")).await.unwrap();
        let ids: Vec<Uuid> = std::iter::once(self.store_id).chain(ids.iter().copied()).collect();
        let statement = match tx.dialect() {
            Dialect::Postgres => {
                let mut text = sql.replace("MONEY", "20").replace("BYTES", "decode('aa', 'hex')");
                for n in (1..=ids.len()).rev() {
                    text = text.replace(&format!("${n}"), &format!("${n}::uuid"));
                }
                let values: Vec<sea_orm::Value> = ids.iter().map(|id| id.to_string().into()).collect();
                Statement::from_sql_and_values(DatabaseBackend::Postgres, text, values)
            }
            Dialect::Sqlite => {
                let text = sql
                    .replace('$', "?")
                    .replace("now()", "datetime('now')")
                    .replace("MONEY", "200000")
                    .replace("BYTES", "X'aa'");
                let values: Vec<sea_orm::Value> = ids.iter().map(|id| id.as_bytes().to_vec().into()).collect();
                Statement::from_sql_and_values(DatabaseBackend::Sqlite, text, values)
            }
        };
        let done = tx.conn().execute_raw(statement).await.expect(sql).rows_affected();
        tx.commit().await.unwrap();
        done
    }

    async fn order(&self, status: &str, currency: &str) -> (Uuid, Uuid) {
        let (order, payment) = (Uuid::now_v7(), Uuid::now_v7());
        self.exec(
            &format!(
                "INSERT INTO orders (id, store_id, channel_id, market_id, token_hash, currency, number, status, total, created_at, updated_at) \
                 VALUES ($2, $1, $2, $2, BYTES, '{currency}', '{order}', 'placed', MONEY, now(), now())"
            ),
            &[order],
        )
        .await;
        self.exec(
            &format!(
                "INSERT INTO payments (id, store_id, order_id, payment_method_id, amount, currency, status, created_at, updated_at) \
                 SELECT $3, store_id, $2, id, MONEY, '{currency}', '{status}', now(), now() FROM payment_methods WHERE store_id = $1"
            ),
            &[order, payment],
        )
        .await;
        (order, payment)
    }

    async fn key(&self, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        create_secret_key(&self.state.db, &self.state.keys, self.store_id, "test", &scopes)
            .await
            .expect("secret key")
            .plaintext_token
    }
}

#[tokio::test]
async fn capture_route_replay() {
    let shop = shop().await;
    let (order, payment) = shop.order("pending", "USD").await;
    let listed = shop.get(&format!("/orders/{order}/payments")).await;
    let row = &listed["data"][0];
    assert_eq!((&row["can_capture"], &row["can_void"]), (&json!(true), &json!(true)));
    assert_eq!(row["refundable_amount"], "0.00");

    let path = format!("/orders/{order}/payments/{payment}/capture");
    let body = json!({"amount": "20.00"});
    let first = shop.send(&shop.token, "POST", &path, Some("capture-1"), body.clone()).await;
    assert_eq!(first.0, 200, "{}", first.1);
    assert_eq!(first.1["status"], "completed");
    assert_eq!(first.1["can_capture"], false);
    assert_eq!(first.1["refundable_amount"], "20.00");
    assert!(first.1.get("provider_data").is_none());
    assert_eq!(shop.send(&shop.token, "POST", &path, Some("capture-1"), body).await, first);
    assert_eq!(shop.exec("UPDATE payment_captures SET status = status WHERE store_id = $1", &[]).await, 1);
    assert_eq!(shop.get(&format!("/orders/{order}")).await["payment_status"], "paid");

    let (other, _) = shop.order("pending", "USD").await;
    let (status, _) = shop.call("POST", &format!("/orders/{other}/payments/{payment}/void"), Value::Null).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn void_route_releases_a_pending_payment() {
    let shop = shop().await;
    let (order, payment) = shop.order("pending", "USD").await;
    let path = format!("/orders/{order}/payments/{payment}/void");
    let first = shop.send(&shop.token, "POST", &path, Some("void-1"), Value::Null).await;
    assert_eq!(first.0, 200, "{}", first.1);
    assert_eq!(first.1["status"], "void");
    assert_eq!(first.1["can_void"], false);
    assert_eq!(shop.send(&shop.token, "POST", &path, Some("void-1"), Value::Null).await, first);
    let (status, refused) = shop.call("POST", &format!("/orders/{order}/payments/{payment}/capture"), Value::Null).await;
    assert_eq!((status, &refused["error"]["code"]), (422, &json!("payment_not_capturable")));
}

#[tokio::test]
async fn refund_route_flags() {
    let shop = shop().await;
    let (order, payment) = shop.order("completed", "JPY").await;
    let path = format!("/orders/{order}/refunds");
    assert_eq!(shop.get(&path).await["data"], json!([]));

    let body = json!({"payment_id": payment, "amount": "8"});
    let first = shop.send(&shop.token, "POST", &path, Some("refund-1"), body.clone()).await;
    assert_eq!(first.0, 201, "{}", first.1);
    assert_eq!((&first.1["amount"], &first.1["status"]), (&json!("8"), &json!("completed")));
    assert!(first.1["created_at"].as_str().unwrap().ends_with('Z'));
    assert_eq!(shop.send(&shop.token, "POST", &path, Some("refund-1"), body).await, first);
    let listed = shop.get(&path).await;
    assert_eq!(listed["data"], json!([first.1]));

    let payments = shop.get(&format!("/orders/{order}/payments")).await;
    let row = &payments["data"][0];
    assert_eq!((&row["amount"], &row["refundable_amount"]), (&json!("20"), &json!("12")));
    assert_eq!(row["can_void"], false);

    let (status, over) = shop.call("POST", &path, json!({"payment_id": payment, "amount": "13"})).await;
    assert_eq!((status, &over["error"]["code"]), (422, &json!("refund_amount_exceeds_balance")));
    let (status, fraction) = shop.call("POST", &path, json!({"payment_id": payment, "amount": "1.5"})).await;
    assert_eq!(status, 422, "{fraction}");
    assert!(fraction["error"]["fields"]["amount"].is_array(), "{fraction}");

    let (busy, busy_payment) = shop.order("processing", "USD").await;
    let payments = shop.get(&format!("/orders/{busy}/payments")).await;
    assert_eq!(payments["data"][0]["can_capture"], false);
    assert_eq!(payments["data"][0]["can_void"], false);
    let (status, refused) = shop.call("POST", &format!("/orders/{busy}/payments/{busy_payment}/capture"), Value::Null).await;
    assert_eq!((status, &refused["error"]["code"]), (409, &json!("payment_in_progress")));
}

#[tokio::test]
async fn payment_routes_require_their_permissions() {
    let shop = shop().await;
    let (order, payment) = shop.order("completed", "USD").await;
    let reader = shop.key(&["read_payments", "read_orders"]).await;
    let refund = json!({"payment_id": payment, "amount": "1"});
    for (method, path, body) in [
        ("POST", format!("/orders/{order}/payments/{payment}/capture"), Value::Null),
        ("POST", format!("/orders/{order}/payments/{payment}/void"), Value::Null),
        ("GET", format!("/orders/{order}/refunds"), Value::Null),
        ("POST", format!("/orders/{order}/refunds"), refund.clone()),
    ] {
        assert_eq!(shop.send(&reader, method, &path, None, body).await.0, 403, "{path}");
    }
    let refunder = shop.key(&["read_refunds", "write_refunds"]).await;
    let path = format!("/orders/{order}/refunds");
    assert_eq!(shop.send(&refunder, "POST", &path, None, refund).await.0, 201);
    assert_eq!(shop.send(&refunder, "GET", &path, None, Value::Null).await.0, 200);
}

#[tokio::test]
async fn abandoned_claim_reads_as_restored() {
    let shop = shop().await;
    let (order, payment) = shop.order("pending", "USD").await;
    let mut tx = shop.state.db.begin(&TenantContext::new(shop.store_id, "test")).await.unwrap();
    ecom_payments::lifecycle::claim_capture(&mut tx, payment, None).await.unwrap();
    let old = match tx.dialect() {
        Dialect::Postgres => "now() - interval '5 minutes'",
        Dialect::Sqlite => "datetime('now', '-5 minutes')",
    };
    tx.commit().await.unwrap();
    shop.exec(&format!("UPDATE payments SET operation_started_at = {old} WHERE store_id = $1"), &[]).await;
    let listed = shop.get(&format!("/orders/{order}/payments")).await;
    assert_eq!((&listed["data"][0]["status"], &listed["data"][0]["can_capture"]), (&json!("pending"), &json!(true)));
}

#[tokio::test]
async fn admin_payments_show_needs_review() {
    let shop = shop().await;
    let (order, payment) = shop.order("processing", "USD").await;
    let path = format!("/orders/{order}/payments");
    assert_eq!(shop.get(&path).await["data"][0]["needs_review"], false);
    shop.exec("UPDATE payments SET needs_review = TRUE WHERE store_id = $1 AND id = $2", &[payment]).await;
    assert_eq!(shop.get(&path).await["data"][0]["needs_review"], true);
}

mod hosted;

fn stripe_input() -> Value {
    use ecom_test_support::stripe_mock::{SECRET_KEY, WEBHOOK_SECRET};
    json!({"provider": "ecom.stripe:checkout", "name": " Card ", "description": "Pay by card", "active": true,
           "secrets": {"secret_key": SECRET_KEY, "webhook_secret": WEBHOOK_SECRET}})
}

#[tokio::test]
async fn payment_method_secrets_masked() {
    use ecom_test_support::stripe_mock::{SECRET_KEY, StripeMock, WEBHOOK_SECRET};
    let mock = StripeMock::start().await;
    let shop = hosted::Shop::with_stripe(&mock).await;
    let (status, created) = shop.staff_call("POST", "/payment_methods", stripe_input()).await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["name"], "Card");
    assert_eq!(created["provider"], "ecom.stripe:checkout");
    assert!(created["webhook_url"].as_str().unwrap().contains("/api/v1/webhooks/"));
    let id = created["id"].as_str().unwrap().to_string();
    let path = format!("/payment_methods/{id}");
    let shown = shop.admin("GET", &path, Value::Null).await;
    let listed = shop.admin("GET", "/payment_methods", Value::Null).await;
    for body in [&created, &shown, &listed] {
        let text = body.to_string();
        assert!(!text.contains(SECRET_KEY) && !text.contains(WEBHOOK_SECRET), "{text}");
    }
    assert_eq!(shown["secrets"]["secret_key"], "••••mock");
    assert_eq!(shown["webhook_url"], created["webhook_url"]);

    let provider = ecom_kernel::ports::dto::ProviderRef { plugin_id: "ecom.stripe".into(), provider: "checkout".into() };
    let bindings = &shop.state.kernel.ports.provider_binding;
    let stored = |key: &'static str| {
        let (provider, id, ctx) = (provider.clone(), id.clone(), shop.ctx());
        async move { bindings.binding_secret(&ctx, &provider, Some(&id), key).await.unwrap().unwrap() }
    };
    assert_eq!(stored("secret_key").await, SECRET_KEY);

    let edited = shop.admin("PATCH", &path, json!({"name": "Cards", "description": null, "secrets": {"secret_key": "  ", "webhook_secret": shown["secrets"]["webhook_secret"]}})).await;
    assert_eq!((&edited["name"], &edited["description"]), (&json!("Cards"), &Value::Null));
    assert_eq!(stored("secret_key").await, SECRET_KEY);
    assert_eq!(stored("webhook_secret").await, WEBHOOK_SECRET);
    shop.admin("PATCH", &path, json!({"secrets": {"webhook_secret": " whsec_rotated_value "}})).await;
    assert_eq!(stored("webhook_secret").await, "whsec_rotated_value");

    for bad in [json!({"provider": "ecom.payments:offline"}), json!({"secrets": {"other": "x"}}), json!({"name": " "})] {
        assert_eq!(shop.staff_call("PATCH", &path, bad.clone()).await.0, 422, "{bad}");
    }
    let mut missing = stripe_input();
    missing["secrets"] = json!({"webhook_secret": WEBHOOK_SECRET});
    assert_eq!(shop.staff_call("POST", "/payment_methods", missing).await.0, 422);
    let (status, out) = shop.staff_call("POST", "/payment_methods", json!({"provider": "nope:none", "name": "X"})).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("unknown_provider")));

    let offline = shop.admin("POST", "/payment_methods", json!({"provider": "ecom.payments:offline", "name": "Cash", "active": false})).await;
    assert_eq!((&offline["active"], &offline["webhook_url"]), (&json!(false), &Value::Null));
    let offline_path = format!("/payment_methods/{}", offline["id"].as_str().unwrap());
    assert_eq!(shop.staff_call("DELETE", &offline_path, Value::Null).await.0, 204);
    assert_eq!(shop.staff_call("GET", &offline_path, Value::Null).await.0, 404);
}

#[tokio::test]
async fn hosted_method_listed() {
    let mock = ecom_test_support::stripe_mock::StripeMock::start().await;
    let shop = hosted::Shop::with_stripe(&mock).await;
    let created = shop.admin("POST", "/payment_methods", stripe_input()).await;
    let cart = shop.cart().await;
    let methods = shop.ok(&cart, "GET", &format!("{}/payment_methods", cart.path()), Value::Null).await;
    let found = methods["data"].as_array().unwrap().iter().find(|m| m["id"] == created["id"]).expect("hosted method");
    assert_eq!((&found["session_required"], &found["storefront_adapter"]), (&json!(true), &json!("redirect")));
    assert!(found.get("secrets").is_none());

    let input = json!({"payment_method_id": created["id"], "return_url": hosted::RETURN_URL});
    let session = shop.ok(&cart, "POST", &cart.sessions(), input).await;
    let path = format!("/payment_methods/{}", created["id"].as_str().unwrap());
    let (status, out) = shop.staff_call("DELETE", &path, Value::Null).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("payment_method_in_use")));

    mock.press(session["client_data"]["redirect_url"].as_str().unwrap(), "pay").await;
    assert_eq!(shop.complete(&cart, &session).await["status"], "completed");
    assert_eq!(shop.staff_call("DELETE", &path, Value::Null).await.0, 204);
    // Secrets stay for later refunds.
    assert_eq!(shop.count("store_plugin_secrets", "id IS NOT NULL").await, 2);
    let methods = shop.ok(&cart, "GET", &format!("{}/payment_methods", cart.path()), Value::Null).await;
    assert!(methods["data"].as_array().unwrap().iter().all(|m| m["id"] != created["id"]));
}

#[tokio::test]
async fn payment_methods_need_settings_access_and_refuse_open_payments() {
    let shop = shop().await;
    let (order, _) = shop.order("pending", "USD").await;
    let listed = shop.get("/payment_methods").await;
    let path = format!("/payment_methods/{}", listed["data"][0]["id"].as_str().unwrap());
    let (status, out) = shop.call("DELETE", &path, Value::Null).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("payment_method_in_use")));

    let reader = shop.key(&["read_settings"]).await;
    assert_eq!(shop.send(&reader, "GET", "/payment_methods", None, Value::Null).await.0, 200);
    assert_eq!(shop.send(&reader, "PATCH", &path, None, json!({"active": false})).await.0, 403);
    let other = shop.key(&["read_payments"]).await;
    assert_eq!(shop.send(&other, "GET", "/payment_methods", None, Value::Null).await.0, 403);

    let body = json!({"provider": "offline", "name": "Wire"});
    let first = shop.send(&shop.token, "POST", "/payment_methods", Some("wire"), body.clone()).await;
    let again = shop.send(&shop.token, "POST", "/payment_methods", Some("wire"), body).await;
    assert_eq!((first.0, &first.1["provider"]), (201, &json!("ecom.payments:offline")));
    assert_eq!(first, again);

    shop.exec("UPDATE payments SET status = 'completed' WHERE store_id = $1 AND order_id = $2", &[order]).await;
    let (a, b) = tokio::join!(shop.call("DELETE", &path, Value::Null), shop.call("DELETE", &path, Value::Null));
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(statuses, [204, 404]);
}

#[tokio::test]
async fn stripe_webhooks_wait_for_their_secret() {
    use ecom_test_support::stripe_mock::{SECRET_KEY, StripeMock, WEBHOOK_SECRET};
    let mock = StripeMock::start().await;
    let shop = hosted::Shop::with_stripe(&mock).await;
    let created = shop.admin("POST", "/payment_methods", json!({"provider": "ecom.stripe:checkout", "name": "Card", "secrets": {"secret_key": SECRET_KEY}})).await;
    assert!(created["secrets"].get("webhook_secret").is_none());
    let url = created["webhook_url"].as_str().unwrap();
    let hook = url[url.find("/webhooks/").unwrap()..].to_string();
    let (signature, body) = mock.signed(&mock.event("customer.created", json!({"id": "cus_1"})));
    let (status, out) = shop.raw("POST", &hook, &[("stripe-signature", &signature)], body.clone()).await;
    assert_eq!((status, &out["error"]["code"]), (401, &json!("bad_signature")));

    let path = format!("/payment_methods/{}", created["id"].as_str().unwrap());
    shop.admin("PATCH", &path, json!({"secrets": {"webhook_secret": WEBHOOK_SECRET}})).await;
    assert_eq!(shop.raw("POST", &hook, &[("stripe-signature", &signature)], body).await.0, 200);
}

#[tokio::test]
async fn installed_payment_providers_are_listed() {
    let plain = shop().await;
    let listed = plain.get("/payment_providers").await;
    assert_eq!(listed["data"], json!([{"provider": "ecom.payments:offline", "label": "Offline", "secrets": []}]));
    assert_eq!(plain.get("/payment_methods").await["data"][0]["provider"], "ecom.payments:offline");
    let other = plain.key(&["read_payments"]).await;
    assert_eq!(plain.send(&other, "GET", "/payment_providers", None, Value::Null).await.0, 403);

    let mock = ecom_test_support::stripe_mock::StripeMock::start().await;
    let stripe = hosted::Shop::with_stripe(&mock).await;
    let listed = stripe.admin("GET", "/payment_providers", Value::Null).await;
    assert_eq!(listed["data"][1], json!({"provider": "ecom.stripe:checkout", "label": "Stripe", "secrets": ["secret_key", "webhook_secret"]}));
}

#[tokio::test]
async fn a_reviewed_unapplied_payment_does_not_block_deletion() {
    let shop = hosted::Shop::new().await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let mut settlement = shop.gateway.pay(&session);
    settlement["amount"]["currency"] = json!("EUR");
    shop.gateway.paid.lock().unwrap().insert(session["external_id"].as_str().unwrap().into(), settlement);
    assert_eq!(shop.complete(&cart, &session).await["status"], "canceled");
    assert_eq!(shop.count("payments", "needs_review AND unapplied_at IS NOT NULL").await, 1);
    let path = format!("/payment_methods/{}", shop.method);
    assert_eq!(shop.staff_call("DELETE", &path, Value::Null).await.0, 204);
}

#[tokio::test]
async fn a_return_under_way_blocks_deletion() {
    let shop = hosted::Shop::new().await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let mut settlement = shop.gateway.pay(&session);
    settlement["amount"]["amount"] = json!("20.00");
    shop.gateway.paid.lock().unwrap().insert(session["external_id"].as_str().unwrap().into(), settlement);
    assert_eq!(shop.complete(&cart, &session).await["status"], "canceled");
    let (status, out) = shop.staff_call("DELETE", &format!("/payment_methods/{}", shop.method), Value::Null).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("payment_method_in_use")));
}
