use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, create_secret_key, issue_setup_token};
use ecom_kernel::Db;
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
            first_name: "In".into(),
            last_name: "Ventory".into(),
            store_name: "Stock Store".into(),
            country_code: "US".into(),
        },
    )
    .await
    .expect("setup");
    let files = std::env::temp_dir().join(format!("ecom-files-{}", setup.store_id));
    let state = AppState::commerce(db, keys, files.clone());
    Shop {
        _db: test_db,
        app: build_router(state.clone()),
        state,
        store_id: setup.store_id,
        token: setup.access_token,
        files,
    }
}

async fn send(
    app: &axum::Router,
    token: &str,
    store: Uuid,
    method: &str,
    path: &str,
    key: Option<&str>,
    body: Value,
) -> (u16, Value) {
    let mut builder = axum::http::Request::builder()
        .method(method)
        .uri(format!("/api/v1/admin{path}"))
        .header("authorization", format!("Bearer {token}"))
        .header("x-ecom-store-id", store.to_string())
        .header("content-type", "application/json");
    if let Some(key) = key {
        builder = builder.header("idempotency-key", key);
    }
    let payload = if body.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(&body).unwrap()
    };
    let response = app
        .clone()
        .oneshot(builder.body(axum::body::Body::from(payload)).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn id(value: &Value) -> String {
    value["id"].as_str().expect("id").to_string()
}

fn rows(value: &Value) -> &Vec<Value> {
    value["data"].as_array().expect("data")
}

impl Shop {
    async fn call(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        send(
            &self.app,
            &self.token,
            self.store_id,
            method,
            path,
            None,
            body,
        )
        .await
    }

    async fn ok(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, json) = self.call(method, path, body).await;
        assert!(
            (200..300).contains(&status),
            "{method} {path}: {status} {json}"
        );
        json
    }

    async fn get(&self, path: &str) -> Value {
        self.ok("GET", path, Value::Null).await
    }

    async fn product(&self, name: &str) -> Value {
        self.ok(
            "POST",
            "/products",
            json!({"name": name, "price": {"amount": "10.00"}}),
        )
        .await
    }

    async fn key(&self, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        create_secret_key(
            &self.state.db,
            &self.state.keys,
            self.store_id,
            "test",
            &scopes,
        )
        .await
        .expect("secret key")
        .plaintext_token
    }
}

fn variant(product: &Value) -> String {
    product["default_variant_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn huge_price_is_invalid_price() {
    let shop = shop().await;
    let product = shop.product("Tee").await;
    let huge = "100000000000000000000";
    for (field, row) in [
        (
            "price",
            json!({"variant_id": variant(&product), "price": {"amount": huge}}),
        ),
        (
            "compare_at_amount",
            json!({"variant_id": variant(&product), "price": {"amount": "5"}, "compare_at_amount": {"amount": huge}}),
        ),
    ] {
        let (status, body) = shop
            .call("POST", "/prices/bulk_upsert", json!({"prices": [row]}))
            .await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["error"]["code"], "invalid_price");
        assert!(body["error"]["fields"][field].is_array(), "{body}");
    }
    let (status, body) = shop
        .call(
            "POST",
            "/products",
            json!({"name": "Huge", "price": {"amount": huge}}),
        )
        .await;
    assert_eq!(status, 422, "{body}");
    assert!(body["error"]["fields"]["price"].is_array(), "{body}");
}

#[tokio::test]
async fn prices_bulk_upsert() {
    let shop = shop().await;
    let product = shop.product("Tee").await;
    let other = shop.product("Hat").await;
    let v = variant(&product);
    let out = shop
        .ok(
            "POST",
            "/prices/bulk_upsert",
            json!({"prices": [
                {"variant_id": v, "price": {"amount": "12.5", "currency": "USD"}, "compare_at_amount": {"amount": "20"}},
                {"variant_id": variant(&other), "price": {"amount": "8"}},
            ]}),
        )
        .await;
    assert_eq!(out["price_count"], 2);
    let filter = format!("/prices?filter[variant_id][eq]={v}");
    let listed = shop.get(&filter).await;
    let price = &rows(&listed)[0];
    assert_eq!(
        price["price"],
        json!({"amount": "12.50", "currency": "USD"})
    );
    assert_eq!(
        price["compare_at_amount"],
        json!({"amount": "20.00", "currency": "USD"})
    );

    let page = shop.get("/prices?limit=1").await;
    assert_eq!(page["meta"]["has_more"], true);
    let cursor = page["meta"]["next_cursor"].as_str().unwrap();
    let rest = shop.get(&format!("/prices?limit=1&cursor={cursor}")).await;
    assert_eq!(rows(&rest).len(), 1);
    assert_ne!(id(&rows(&rest)[0]), id(&rows(&page)[0]));

    // The product editor still writes prices and keeps the compare-at amount.
    let edited = shop
        .ok(
            "PATCH",
            &format!("/products/{}/variants/{v}", id(&product)),
            json!({"price": {"amount": "15.00"}}),
        )
        .await;
    assert_eq!(edited["price"]["amount"], "15.00");
    let listed = shop.get(&filter).await;
    assert_eq!(rows(&listed)[0]["price"]["amount"], "15.00");
    assert_eq!(rows(&listed)[0]["compare_at_amount"]["amount"], "20.00");

    for bad in [
        json!({"prices": [{"variant_id": Uuid::now_v7(), "price": {"amount": "1"}}]}),
        json!({"prices": [{"variant_id": v, "price": {"amount": "1", "currency": "EUR"}}]}),
        json!({"prices": [{"variant_id": v, "price": {"amount": "1"}}, {"variant_id": v, "price": {"amount": "2"}}]}),
    ] {
        let (status, body) = shop.call("POST", "/prices/bulk_upsert", bad).await;
        assert_eq!(status, 422, "{body}");
    }

    let reader = shop.key(&["read_products"]).await;
    let (status, _) = send(
        &shop.app,
        &reader,
        shop.store_id,
        "POST",
        "/prices/bulk_upsert",
        None,
        json!({"prices": []}),
    )
    .await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn concurrent_price_upserts_keep_one_row() {
    let shop = shop().await;
    let product = shop.ok("POST", "/products", json!({"name": "Bare"})).await;
    let body = json!({"prices": [{"variant_id": variant(&product), "price": {"amount": "3"}}]});
    let (a, b) = tokio::join!(
        shop.call("POST", "/prices/bulk_upsert", body.clone()),
        shop.call("POST", "/prices/bulk_upsert", body.clone()),
    );
    assert_eq!((a.0, b.0), (200, 200), "{} {}", a.1, b.1);
    assert_eq!(rows(&shop.get("/prices").await).len(), 1);
}
