use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, create_secret_key, issue_setup_token};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    state: AppState,
    store_id: Uuid,
    token: String,
    app: axum::Router,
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
            first_name: "Web".into(),
            last_name: "Hooks".into(),
            store_name: "Hook Store".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-files-{}", setup.store_id));
    let state = AppState::commerce(db, keys, files);
    Shop { _db: test_db, app: build_router(state.clone()), state, store_id: setup.store_id, token: setup.access_token }
}

impl Shop {
    async fn send(&self, token: &str, method: &str, path: &str, key: Option<&str>, body: Value) -> (u16, Value) {
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(format!("/api/v1/admin/webhook_endpoints{path}"))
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

    async fn ok(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, out) = self.call(method, path, body).await;
        assert!(status < 300, "{method} {path}: {status} {out}");
        out
    }

    async fn fails(&self, method: &str, path: &str, body: Value, status: u16, code: &str) {
        let (got, out) = self.call(method, path, body).await;
        assert_eq!((got, out["error"]["code"].as_str()), (status, Some(code)), "{method} {path}: {out}");
    }

    async fn create(&self, url: &str) -> (String, String) {
        let (status, out) = self.call("POST", "", json!({"name": "ERP", "url": url, "subscriptions": ["order.*"]})).await;
        assert_eq!(status, 201, "{out}");
        (out["id"].as_str().unwrap().into(), out["secret"].as_str().unwrap().into())
    }

    async fn key(&self, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        create_secret_key(&self.state.db, &self.state.keys, self.store_id, "test", &scopes).await.unwrap().plaintext_token
    }
}

#[tokio::test]
async fn create_returns_secret_once() {
    let s = shop().await;
    let (id, secret) = s.create("https://1.1.1.1/hook").await;
    assert!(secret.starts_with("whsec_"));
    let shown = s.ok("GET", &format!("/{id}"), Value::Null).await;
    assert!(shown.get("secret").is_none());
    assert_eq!(shown["status"], "active");
    assert_eq!(shown["subscriptions"], json!(["order.*"]));
    let listed = s.ok("GET", "", Value::Null).await;
    assert_eq!(listed["data"][0]["id"], id.as_str());
    assert!(listed["data"][0].get("secret").is_none());
    assert_eq!(listed["meta"]["has_more"], false);

    s.fails("POST", "", json!({"url": "https://1.1.1.1/hook"}), 409, "url_taken").await;
    s.fails("POST", "", json!({"url": "http://1.1.1.1/hook"}), 422, "invalid_webhook_url").await;
    s.fails("POST", "", json!({"url": "https://10.0.0.1/hook"}), 422, "blocked_address").await;
    s.fails("POST", "", json!({"url": "https://1.0.0.1", "subscriptions": ["nope"]}), 422, "invalid_subscription").await;
    s.fails("PATCH", &format!("/{id}"), json!({"url": "https://127.0.0.1"}), 422, "blocked_address").await;

    s.create("https://1.0.0.1/hook").await;
    let page = s.ok("GET", "?limit=1", Value::Null).await;
    let cursor = page["meta"]["next_cursor"].as_str().unwrap();
    let next = s.ok("GET", &format!("?limit=1&cursor={cursor}"), Value::Null).await;
    assert_eq!(next["data"][0]["id"], id.as_str());
}

#[tokio::test]
async fn rotate_replay_shows_secret_once() {
    let s = shop().await;
    let (id, first) = s.create("https://1.1.1.1/hook").await;
    let path = format!("/{id}/rotate_secret");
    let (status, rotated) = s.send(&s.token, "POST", &path, Some("rotate-1"), Value::Null).await;
    assert_eq!(status, 200, "{rotated}");
    let second = rotated["secret"].as_str().unwrap();
    assert_ne!(second, first);
    // A replay returns the secret already issued and does not rotate again.
    let (status, replay) = s.send(&s.token, "POST", &path, Some("rotate-1"), Value::Null).await;
    assert_eq!((status, &replay["secret"]), (200, &rotated["secret"]));
    assert!(s.ok("GET", &format!("/{id}"), Value::Null).await.get("secret").is_none());

    let ctx = TenantContext::new(s.store_id, "test");
    let tx = s.state.db.begin_read(&ctx).await.unwrap();
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => "SELECT secret FROM webhook_endpoints WHERE store_id = $1::uuid",
        ecom_db::Dialect::Sqlite => "SELECT secret FROM webhook_endpoints WHERE store_id = ?",
    };
    use sea_orm::ConnectionTrait;
    let statement = match tx.dialect() {
        ecom_db::Dialect::Postgres => sea_orm::Statement::from_sql_and_values(sea_orm::DatabaseBackend::Postgres, sql, [s.store_id.to_string().into()]),
        ecom_db::Dialect::Sqlite => sea_orm::Statement::from_sql_and_values(sea_orm::DatabaseBackend::Sqlite, sql, [s.store_id.as_bytes().to_vec().into()]),
    };
    let sealed: Vec<u8> = tx.conn().query_one_raw(statement).await.unwrap().unwrap().try_get("", "secret").unwrap();
    let opened = s.state.settings.secrets.open(s.store_id, "webhook_endpoints", "secret", id.parse().unwrap(), &sealed).unwrap();
    assert_eq!(opened, second.as_bytes());
}

#[tokio::test]
async fn webhook_routes_manage_endpoints_and_deliveries() {
    let s = shop().await;
    let (id, _) = s.create("https://1.1.1.1/hook").await;
    let at = |rest: &str| format!("/{id}{rest}");
    let patched = s.ok("PATCH", &at(""), json!({"name": null, "url": "https://1.0.0.1/x", "subscriptions": []})).await;
    assert_eq!((patched["name"].clone(), patched["url"].as_str()), (Value::Null, Some("https://1.0.0.1/x")));

    let test = s.ok("POST", &at("/send_test"), Value::Null).await;
    assert_eq!((test["event_name"].as_str(), test["status"].as_str()), (Some("webhook.test"), Some("pending")));
    let did = test["id"].as_str().unwrap();
    let listed = s.ok("GET", &at("/deliveries"), Value::Null).await;
    assert_eq!(listed["data"][0]["id"], did);
    assert!(listed["data"][0]["created_at"].is_string());
    assert_eq!(s.ok("GET", &at(&format!("/deliveries/{did}")), Value::Null).await["payload"]["name"], "webhook.test");
    let again = s.ok("POST", &at(&format!("/deliveries/{did}/redeliver")), Value::Null).await;
    assert_eq!(again["redelivery_of_id"], did);

    let off = s.ok("POST", &at("/disable"), json!({"reason": "maintenance"})).await;
    assert_eq!((off["status"].as_str(), off["disabled_reason"].as_str()), (Some("disabled"), Some("maintenance")));
    s.fails("POST", &at("/send_test"), Value::Null, 409, "endpoint_disabled").await;
    s.fails("POST", &at(&format!("/deliveries/{did}/redeliver")), Value::Null, 409, "endpoint_disabled").await;
    assert_eq!(s.ok("GET", "?filter[status][eq]=disabled", Value::Null).await["data"].as_array().unwrap().len(), 1);
    let on = s.ok("POST", &at("/enable"), Value::Null).await;
    assert_eq!((on["status"].as_str(), on["disabled_at"].clone()), (Some("active"), Value::Null));

    assert_eq!(s.call("DELETE", &at(""), Value::Null).await.0, 204);
    assert_eq!(s.call("GET", &at(""), Value::Null).await.0, 404);
    assert_eq!(s.call("GET", &at(&format!("/deliveries/{did}")), Value::Null).await.0, 404);
    s.create("https://1.0.0.1/x").await;
}

#[tokio::test]
async fn webhook_routes_check_event_permissions() {
    let s = shop().await;
    let (id, _) = s.create("https://1.1.1.1/hook").await;
    let ctx = TenantContext::new(s.store_id, "test");
    ecom_platform::webhooks::fan_out(&s.state.db, &s.state.kernel.ports.webhooks, &ctx, Uuid::now_v7(), "order.placed", &json!({"total": "1.00"}))
        .await
        .unwrap();
    let path = format!("/{id}/deliveries");
    assert_eq!(s.ok("GET", &path, Value::Null).await["data"][0]["payload"]["data"]["total"], "1.00");

    let reader = s.key(&["read_webhooks"]).await;
    let (status, seen) = s.send(&reader, "GET", &path, None, Value::Null).await;
    assert_eq!(status, 200);
    assert!(seen["data"][0].get("payload").is_none());
    assert_eq!(s.send(&reader, "POST", &format!("/{id}/send_test"), None, Value::Null).await.0, 403);

    let writer = s.key(&["write_webhooks"]).await;
    let body = json!({"url": "https://1.0.0.1/hook", "subscriptions": ["order.*"]});
    assert_eq!(s.send(&writer, "POST", "", None, body).await.0, 403);
    let moved = json!({"url": "https://1.0.0.1/elsewhere"});
    assert_eq!(s.send(&writer, "PATCH", &format!("/{id}"), None, moved).await.0, 403);
}

#[tokio::test]
async fn rotating_a_secret_needs_event_permissions() {
    let s = shop().await;
    let (id, _) = s.create("https://1.1.1.1/hook").await;
    let writer = s.key(&["write_webhooks"]).await;
    let path = format!("/{id}/rotate_secret");
    assert_eq!(s.send(&writer, "POST", &path, None, Value::Null).await.0, 403);
    let reader = s.key(&["write_webhooks", "read_orders"]).await;
    assert_eq!(s.send(&reader, "POST", &path, None, Value::Null).await.0, 200);
}

#[tokio::test]
async fn unchanged_urls_skip_the_dns_check() {
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
    let s = shop().await;
    let (id, _) = s.create("https://1.1.1.1/hook").await;
    let stored = "https://receiver.invalid/hook";
    let tx = s.state.db.begin(&TenantContext::new(s.store_id, "test")).await.unwrap();
    let statement = match tx.dialect() {
        ecom_db::Dialect::Postgres => Statement::from_sql_and_values(DatabaseBackend::Postgres, "UPDATE webhook_endpoints SET url = $2 WHERE store_id = $1::uuid", [s.store_id.to_string().into(), stored.into()]),
        ecom_db::Dialect::Sqlite => Statement::from_sql_and_values(DatabaseBackend::Sqlite, "UPDATE webhook_endpoints SET url = ?2 WHERE store_id = ?1", [s.store_id.as_bytes().to_vec().into(), stored.into()]),
    };
    tx.conn().execute_raw(statement).await.unwrap();
    tx.commit().await.unwrap();
    let saved = s.ok("PATCH", &format!("/{id}"), json!({"name": "Renamed", "url": "https://Receiver.invalid/hook"})).await;
    assert_eq!((saved["name"].as_str(), saved["url"].as_str()), (Some("Renamed"), Some(stored)));
    // A changed URL is still resolved; resolvers differ in how they answer unknown hosts.
    let (status, out) = s.call("PATCH", &format!("/{id}"), json!({"url": "https://other.invalid/hook"})).await;
    assert_eq!(status, 422, "{out}");
    assert!(matches!(out["error"]["code"].as_str(), Some("invalid_webhook_url" | "blocked_address")), "{out}");
}
