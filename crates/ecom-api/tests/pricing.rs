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
    publishable: String,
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
        publishable: setup.publishable_key,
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

fn coupon(code: &str) -> Value {
    json!({
        "name": "Summer  sale",
        "description": "Ten percent",
        "kind": "coupon_code",
        "code": code,
        "starts_at": "2020-01-01T00:00:00Z",
        "expires_at": "2999-01-01T00:00:00Z",
        "usage_limit": 5,
        "rules": [{"kind": "item_total", "config": {"amount_min": "20", "operator_min": "gte"}}],
        "actions": [{"kind": "order_discount", "calculator": {"kind": "flat_percent_item_total", "config": {"percent": "10"}}}],
    })
}

#[tokio::test]
async fn promotion_crud() {
    let shop = shop().await;
    let (status, created) = shop.call("POST", "/promotions", coupon("SUMMER")).await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["name"], "Summer sale");
    assert_eq!(created["code"], "summer");
    assert_eq!(created["state"], "active");
    assert_eq!(created["usage_count"], 0);
    assert_eq!(created["usage_limit"], 5);
    assert_eq!(created["starts_at"], "2020-01-01T00:00:00.000Z");
    assert_eq!(created["can_be_deleted"], true);
    assert_eq!(
        created["rules"][0]["config"],
        json!({"amount_min": "20.00", "operator_min": "gte"})
    );
    assert_eq!(
        created["actions"][0]["calculator"]["config"]["percent"],
        "10"
    );

    let (status, body) = shop.call("POST", "/promotions", coupon("summer")).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (422, Some("code_taken"))
    );

    let path = format!("/promotions/{}", id(&created));
    assert_eq!(shop.get(&path).await, created);

    let product = shop.product("Tee").await;
    let updated = shop
        .ok(
            "PATCH",
            &path,
            json!({
                "name": "Autumn",
                "kind": "automatic",
                "description": null,
                "expires_at": null,
                "usage_limit": null,
                "rules": [{"kind": "product", "config": {"match_policy": "any"}, "product_ids": [id(&product)]}],
                "actions": [{"kind": "order_discount", "calculator": {"kind": "flat_rate", "config": {"amount": {"amount": "5"}}}}],
            }),
        )
        .await;
    assert_eq!(updated["name"], "Autumn");
    assert!(updated["code"].is_null() && updated["description"].is_null());
    assert!(updated["expires_at"].is_null() && updated["usage_limit"].is_null());
    assert_eq!(updated["rules"][0]["product_ids"], json!([id(&product)]));
    assert_eq!(
        updated["actions"][0]["calculator"]["config"]["amount"],
        json!({"amount": "5.00", "currency": "USD"})
    );

    let other = shop.ok("POST", "/promotions", coupon("WINTER")).await;
    let other_path = format!("/promotions/{}", id(&other));
    shop.ok(
        "PATCH",
        &path,
        json!({"kind": "coupon_code", "code": "FALL"}),
    )
    .await;
    let (status, body) = shop
        .call("PATCH", &other_path, json!({"code": "fall"}))
        .await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (422, Some("code_taken"))
    );

    let found = shop.get("/promotions?filter[search][contains]=wint").await;
    assert_eq!(rows(&found).len(), 1);
    let page = shop.get("/promotions?limit=1").await;
    assert_eq!(id(&rows(&page)[0]), id(&other));
    assert_eq!(page["meta"]["has_more"], true);
    let cursor = page["meta"]["next_cursor"].as_str().unwrap();
    let rest = shop
        .get(&format!("/promotions?limit=1&cursor={cursor}"))
        .await;
    assert_eq!(id(&rows(&rest)[0]), id(&created));
    assert_eq!(rest["meta"]["has_more"], false);

    let reader = shop.key(&["read_promotions"]).await;
    let (status, _) = send(
        &shop.app,
        &reader,
        shop.store_id,
        "GET",
        "/promotions",
        None,
        Value::Null,
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = send(
        &shop.app,
        &reader,
        shop.store_id,
        "DELETE",
        &path,
        None,
        Value::Null,
    )
    .await;
    assert_eq!(status, 403);

    let (status, _) = shop.call("DELETE", &path, Value::Null).await;
    assert_eq!(status, 204);
    let (status, _) = shop.call("GET", &path, Value::Null).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn used_promotion_cannot_delete() {
    let shop = shop().await;
    let created = shop.ok("POST", "/promotions", coupon("USED")).await;
    let promotion: Uuid = id(&created).parse().unwrap();
    let ctx = TenantContext::new(shop.store_id, "test");
    let mut tx = shop.state.db.begin(&ctx).await.unwrap();
    shop.state
        .kernel
        .ports
        .pricing
        .consume(&mut tx, Uuid::now_v7(), &[promotion])
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let path = format!("/promotions/{promotion}");
    let shown = shop.get(&path).await;
    assert_eq!(shown["usage_count"], 1);
    assert_eq!(shown["can_be_deleted"], false);
    let (status, body) = shop.call("DELETE", &path, Value::Null).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (422, Some("promotion_already_used"))
    );
}

#[tokio::test]
async fn concurrent_promotion_writes() {
    let shop = shop().await;
    let (a, b) = tokio::join!(
        shop.call("POST", "/promotions", coupon("RACE")),
        shop.call("POST", "/promotions", coupon("race")),
    );
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(statuses, [201, 422], "{} {}", a.1, b.1);

    let first = send(
        &shop.app,
        &shop.token,
        shop.store_id,
        "POST",
        "/promotions",
        Some("promo-1"),
        coupon("ONCE"),
    )
    .await;
    let again = send(
        &shop.app,
        &shop.token,
        shop.store_id,
        "POST",
        "/promotions",
        Some("promo-1"),
        coupon("ONCE"),
    )
    .await;
    assert_eq!(first.0, 201, "{}", first.1);
    assert_eq!(first, again);

    let path = format!("/promotions/{}", id(&first.1));
    let (a, b) = tokio::join!(
        shop.call("DELETE", &path, Value::Null),
        shop.call("DELETE", &path, Value::Null)
    );
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(statuses, [204, 404]);
}

#[tokio::test]
async fn deleting_a_variant_removes_its_price() {
    let shop = shop().await;
    let product = shop.product("Tee").await;
    let variants = format!("/products/{}/variants", id(&product));
    let extra = shop
        .ok(
            "POST",
            &variants,
            json!({"sku": "EXTRA", "price": {"amount": "4"}}),
        )
        .await;
    assert_eq!(rows(&shop.get("/prices").await).len(), 2);
    shop.ok("DELETE", &format!("{variants}/{}", id(&extra)), Value::Null)
        .await;
    let ctx = TenantContext::new(shop.store_id, "test");
    let tx = shop.state.db.begin_read(&ctx).await.unwrap();
    let v: Uuid = id(&extra).parse().unwrap();
    let left = shop
        .state
        .kernel
        .ports
        .pricing
        .base_prices(&tx, &[v])
        .await
        .unwrap();
    assert!(left[&v].is_empty());
    tx.commit().await.unwrap();
    assert_eq!(rows(&shop.get("/prices").await).len(), 1);
}

impl Shop {
    async fn store(&self, method: &str, path: &str, token: &str, key: Option<&str>, body: Value) -> (u16, Value) {
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(format!("/api/v1/store{path}"))
            .header("x-ecom-api-key", &self.publishable)
            .header("content-type", "application/json");
        if !token.is_empty() {
            builder = builder.header("x-ecom-cart-token", token);
        }
        if let Some(key) = key {
            builder = builder.header("idempotency-key", key);
        }
        let payload = if body.is_null() { Vec::new() } else { serde_json::to_vec(&body).unwrap() };
        let response = self.app.clone().oneshot(builder.body(axum::body::Body::from(payload)).unwrap()).await.unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn cart(&self) -> (String, String) {
        let product = self.ok("POST", "/products", json!({"name": "Tote", "price": {"amount": "20.00"}, "stock": 5})).await;
        self.ok("POST", &format!("/products/{}/activate", id(&product)), json!({})).await;
        let (_, cart) = self.store("POST", "/carts", "", None, json!({})).await;
        let path = format!("/carts/{}", id(&cart));
        let token = cart["token"].as_str().unwrap().to_string();
        let (status, out) = self
            .store("POST", &format!("{path}/items"), &token, None, json!({"variant_id": variant(&product), "quantity": 1}))
            .await;
        assert_eq!(status, 200, "{out}");
        (path, token)
    }
}

fn off(percent: &str) -> Value {
    json!([{"kind": "order_discount", "calculator": {"kind": "flat_percent_item_total", "config": {"percent": percent}}}])
}

#[tokio::test]
async fn apply_coupon_replay() {
    let shop = shop().await;
    shop.ok("POST", "/promotions", json!({"name": "Save", "code": "SAVE10", "actions": off("10")})).await;
    shop.ok("POST", "/promotions", json!({"name": "Small", "code": "SMALL", "actions": off("5")})).await;
    shop.ok(
        "POST",
        "/promotions",
        json!({"name": "Big", "code": "BIG", "rules": [{"kind": "item_total", "config": {"amount_min": "100"}}], "actions": off("50")}),
    )
    .await;
    let (cart, token) = shop.cart().await;
    let codes = format!("{cart}/discount_codes");
    let body = json!({"code": " save10 "});

    let (status, _) = shop.store("POST", &codes, "", None, body.clone()).await;
    assert!(status == 401 || status == 404, "{status}");
    let (status, out) = shop.store("POST", &codes, &token, None, json!({"code": "nope"})).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("coupon_code_not_found")));

    let (status, applied) = shop.store("POST", &codes, &token, Some("apply-1"), body.clone()).await;
    assert_eq!(status, 200, "{applied}");
    assert_eq!(applied["total"], "18.00");
    assert_eq!(applied["discount_codes"], json!([{"code": "save10", "status": "applied"}]));
    let (status, replay) = shop.store("POST", &codes, &token, Some("apply-1"), body.clone()).await;
    assert_eq!((status, &replay), (200, &applied));

    let (status, out) = shop.store("POST", &codes, &token, None, body.clone()).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("coupon_code_already_applied")));
    let (status, out) = shop.store("POST", &codes, &token, None, json!({"code": "small"})).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("coupon_code_better_exists")));
    let (status, out) = shop.store("POST", &codes, &token, None, json!({"code": "big"})).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["discount_codes"][1], json!({"code": "big", "status": "pending"}));

    let (status, out) = shop.store("DELETE", &format!("{codes}/SAVE10"), &token, Some("remove-1"), Value::Null).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["total"], "20.00");
    assert_eq!(out["discount_codes"], json!([{"code": "big", "status": "pending"}]));

    let mut limited = false;
    for _ in 0..25 {
        let (status, _) = shop.store("POST", &codes, &token, None, json!({"code": "guess"})).await;
        if status == 429 {
            limited = true;
            break;
        }
    }
    assert!(limited);
}

#[tokio::test]
async fn tax_rate_crud() {
    let shop = shop().await;
    let listed = shop.get("/tax_categories").await;
    assert_eq!(rows(&listed).len(), 1);
    let default = id(&rows(&listed)[0]);
    assert_eq!(rows(&listed)[0]["is_default"], true);
    let (status, out) = shop.call("DELETE", &format!("/tax_categories/{default}"), Value::Null).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("cannot_delete_default_tax_category")));

    let (status, reduced) = shop.call("POST", "/tax_categories", json!({"name": "Reduced", "is_default": false})).await;
    assert_eq!(status, 201, "{reduced}");
    let category = format!("/tax_categories/{}", id(&reduced));
    assert_eq!(shop.get(&category).await["name"], "Reduced");
    assert_eq!(shop.ok("PATCH", &category, json!({"name": "Low"})).await["name"], "Low");

    let input = json!({"name": "State", "rate": "0.0825", "tax_category_id": id(&reduced), "country_code": "US", "state_code": "ca"});
    let (status, rate) = send(&shop.app, &shop.token, shop.store_id, "POST", "/tax_rates", Some("rate-1"), input.clone()).await;
    assert_eq!(status, 201, "{rate}");
    let (_, again) = send(&shop.app, &shop.token, shop.store_id, "POST", "/tax_rates", Some("rate-1"), input).await;
    assert_eq!(again, rate);
    assert_eq!((&rate["rate"], &rate["state_code"]), (&json!("0.0825"), &json!("CA")));
    let path = format!("/tax_rates/{}", id(&rate));
    assert_eq!(shop.get(&path).await, rate);
    assert_eq!(rows(&shop.get(&format!("/tax_rates?filter[tax_category_id][eq]={}", id(&reduced))).await).len(), 1);
    let patched = shop.ok("PATCH", &path, json!({"rate": "0.05", "state_code": null})).await;
    assert_eq!((&patched["rate"], &patched["state_code"]), (&json!("0.05"), &Value::Null));
    for bad in [json!({"name": "X", "rate": "-0.1"}), json!({"name": "X", "rate": "0.123456"}), json!({"name": "X", "rate": "0.1", "state_code": "CA"})] {
        assert_eq!(shop.call("POST", "/tax_rates", bad).await.0, 422);
    }
    assert_eq!(shop.call("POST", "/tax_rates", json!({"name": "state", "rate": "0.1"})).await.1["error"]["code"], "name_taken");

    let product = shop.ok("POST", "/products", json!({"name": "Tea", "price": {"amount": "5"}, "tax_category_id": id(&reduced)})).await;
    assert_eq!(product["tax_category_id"], id(&reduced));
    let product_path = format!("/products/{}", id(&product));
    let variant_path = format!("{product_path}/variants/{}", variant(&product));
    assert_eq!(shop.ok("PATCH", &variant_path, json!({"tax_category_id": default})).await["tax_category_id"], default);
    assert_eq!(shop.ok("PATCH", &variant_path, json!({"tax_category_id": null})).await["tax_category_id"], Value::Null);
    assert_eq!(shop.call("PATCH", &product_path, json!({"tax_category_id": Uuid::now_v7()})).await.0, 422);

    let reader = shop.key(&["read_settings"]).await;
    assert_eq!(send(&shop.app, &reader, shop.store_id, "POST", "/tax_rates", None, json!({"name": "Y", "rate": "0.1"})).await.0, 403);

    assert_eq!(shop.call("DELETE", &path, Value::Null).await.0, 204);
    assert_eq!(shop.call("GET", &path, Value::Null).await.0, 404);
    assert_eq!(shop.call("DELETE", &category, Value::Null).await.0, 204);
    assert_eq!(shop.get(&product_path).await["tax_category_id"], Value::Null);
}
