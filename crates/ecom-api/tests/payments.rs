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
