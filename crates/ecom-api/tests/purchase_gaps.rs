use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::{Db, TenantContext};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, Statement};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    db: Db,
    store_id: Uuid,
    staff: String,
    publishable: String,
    app: axum::Router,
}

struct Cart {
    id: String,
    token: String,
}

impl Shop {
    async fn new() -> Self {
        let test_db = TestDb::new().await;
        let db = Db::new(test_db.db().clone());
        let keys = AuthKeys::generate().expect("keys");
        let setup = consume_setup(
            &db,
            &keys,
            SetupInput {
                setup_token: issue_setup_token(&db, &keys).await.expect("issue"),
                email: "owner@example.com".into(),
                password: "correct-horse".into(),
                first_name: "Cart".into(),
                last_name: "Shop".into(),
                store_name: "Purchase".into(),
                country_code: "US".into(),
            },
        )
        .await
        .expect("setup");
        let files = std::env::temp_dir().join(format!("ecom-purchase-{}", setup.store_id));
        let app = build_router(AppState::commerce(db.clone(), keys, files));
        Self {
            _db: test_db,
            db,
            store_id: setup.store_id,
            staff: setup.access_token,
            publishable: setup.publishable_key,
            app,
        }
    }

    async fn call(&self, method: &str, uri: &str, headers: &[(&str, &str)], body: Option<Value>) -> (u16, Value) {
        let mut builder = axum::http::Request::builder().method(method).uri(format!("/api/v1{uri}"));
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let bytes = body.map(|value| serde_json::to_vec(&value).unwrap()).unwrap_or_default();
        if !bytes.is_empty() {
            builder = builder.header("content-type", "application/json");
        }
        let response = self
            .app
            .clone()
            .oneshot(builder.body(axum::body::Body::from(bytes)).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn admin(&self, method: &str, path: &str, body: Value) -> Value {
        let bearer = format!("Bearer {}", self.staff);
        let store = self.store_id.to_string();
        let (status, out) = self
            .call(method, &format!("/admin{path}"), &[("authorization", &bearer), ("x-ecom-store-id", &store)], Some(body))
            .await;
        assert!(status < 300, "{method} {path}: {status} {out}");
        out
    }

    async fn store(&self, method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> (u16, Value) {
        let mut headers = vec![("x-ecom-api-key", self.publishable.as_str())];
        if let Some(token) = token {
            headers.push(("x-ecom-cart-token", token));
        }
        self.call(method, &format!("/store{path}"), &headers, body).await
    }

    async fn on(&self, cart: &Cart, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        self.store(method, &format!("/carts/{}{path}", cart.id), Some(&cart.token), body).await
    }

    /// Returns (product, variant).
    async fn product(&self, name: &str, stock: i32) -> (String, String) {
        let created = self
            .admin("POST", "/products", json!({"name": name, "stock": stock, "price": {"amount": "10.00", "currency": "USD"}}))
            .await;
        let id = created["id"].as_str().unwrap().to_string();
        self.admin("POST", &format!("/products/{id}/activate"), json!({})).await;
        (id, created["default_variant_id"].as_str().unwrap().to_string())
    }

    async fn cart(&self) -> Cart {
        let (status, created) = self.store("POST", "/carts", None, Some(json!({}))).await;
        assert_eq!(status, 201, "{created}");
        Cart {
            id: created["id"].as_str().unwrap().into(),
            token: created["token"].as_str().unwrap().into(),
        }
    }

    /// Adds `quantity` and returns the new line's id.
    async fn add(&self, cart: &Cart, variant: &str, quantity: i32) -> String {
        let (status, out) = self.on(cart, "POST", "/items", Some(json!({"variant_id": variant, "quantity": quantity}))).await;
        assert_eq!(status, 200, "{out}");
        out["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|line| line["variant_id"] == variant)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .into()
    }

    /// Runs SQL whose only bind, written `?1`, is the store id.
    async fn exec(&self, sql: &str) -> u64 {
        let tx = self.db.begin(&TenantContext::new(self.store_id, "test")).await.unwrap();
        let stmt = match tx.dialect() {
            ecom_db::Dialect::Postgres => Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Postgres,
                sql.replace("?1", "$1::uuid").replace("NOW", "now()"),
                [self.store_id.to_string().into()],
            ),
            ecom_db::Dialect::Sqlite => Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Sqlite,
                sql.replace("NOW", "datetime('now')"),
                [self.store_id.as_bytes().to_vec().into()],
            ),
        };
        let done = tx.conn().execute_raw(stmt).await.unwrap().rows_affected();
        tx.commit().await.unwrap();
        done
    }

    async fn count(&self, table: &str, filter: &str) -> u64 {
        self.exec(&format!("UPDATE {table} SET updated_at = updated_at WHERE store_id = ?1 AND {filter}")).await
    }
}

#[tokio::test]
async fn line_quantity_changes_and_removal_update_totals_and_holds() {
    let shop = Shop::new().await;
    let (product, variant) = shop.product("Tote", 5).await;
    let cart = shop.cart().await;
    let line = shop.add(&cart, &variant, 1).await;
    let path = format!("/items/{line}");
    let (status, _) = shop.on(&cart, "PATCH", "", Some(json!({"email": "buyer@example.com"}))).await;
    assert_eq!(status, 200);

    let (status, out) = shop.on(&cart, "PATCH", &path, Some(json!({"quantity": 3}))).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["items"][0]["quantity"], 3);
    assert_eq!(out["item_total"], "30.00");
    assert_eq!(out["total"], "30.00");
    assert_eq!(shop.count("stock_reservations", "quantity = 3").await, 1);
    assert_eq!(shop.count("stock_levels", "reserved_count = 3").await, 1);

    for bad in [json!(-1), json!(1.5), json!("2"), json!(null), json!(1_000_001), json!(4_294_967_297i64)] {
        let (status, out) = shop.on(&cart, "PATCH", &path, Some(json!({"quantity": bad}))).await;
        assert_eq!(status, 422, "{bad}: {out}");
        assert_eq!(out["error"]["code"], "validation_error");
    }

    let (status, out) = shop.on(&cart, "PATCH", &path, Some(json!({"quantity": 6}))).await;
    assert_eq!(status, 422, "{out}");
    assert_eq!(out["error"]["code"], "out_of_stock");
    let (_, out) = shop.on(&cart, "GET", "", None).await;
    assert_eq!(out["items"][0]["quantity"], 3);

    // Lowering still works when the line is over the stock left.
    shop.admin("PATCH", &format!("/products/{product}/variants/{variant}"), json!({"stock": 1})).await;
    let (status, out) = shop.on(&cart, "PATCH", &path, Some(json!({"quantity": 2}))).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["items"][0]["quantity"], 2);
    assert_eq!(shop.count("stock_levels", "reserved_count = 1").await, 1);

    let (status, out) = shop.on(&cart, "PATCH", &path, Some(json!({"quantity": 0}))).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["items"], json!([]));
    assert_eq!(out["total"], "0.00");
    assert_eq!(shop.count("stock_reservations", "1 = 1").await, 0);
    assert_eq!(shop.count("stock_levels", "reserved_count = 0").await, 1);
}

#[tokio::test]
async fn removing_lines_is_scoped_and_releases_the_last_hold() {
    let shop = Shop::new().await;
    let (product, first) = shop.product("First", 4).await;
    let (_, second) = shop.product("Second", 4).await;
    let cart = shop.cart().await;
    let one = shop.add(&cart, &first, 2).await;
    let two = shop.add(&cart, &second, 1).await;
    shop.on(&cart, "PATCH", "", Some(json!({"email": "buyer@example.com"}))).await;

    let other = shop.cart().await;
    let foreign = shop.add(&other, &first, 1).await;
    for method in ["PATCH", "DELETE"] {
        let body = (method == "PATCH").then(|| json!({"quantity": 1}));
        let (status, _) = shop.on(&cart, method, &format!("/items/{foreign}"), body.clone()).await;
        assert_eq!(status, 404);
        let (status, _) = shop
            .store(method, &format!("/carts/{}/items/{one}", cart.id), Some(&other.token), body)
            .await;
        assert_eq!(status, 404);
    }

    shop.admin("POST", &format!("/products/{product}/archive"), json!({})).await;
    let (status, out) = shop.on(&cart, "PATCH", &format!("/items/{one}"), Some(json!({"quantity": 3}))).await;
    assert_eq!(status, 422, "{out}");
    assert_eq!(out["error"]["code"], "not_orderable");
    let (status, out) = shop.on(&cart, "PATCH", &format!("/items/{one}"), Some(json!({"quantity": 1}))).await;
    assert_eq!(status, 200, "{out}");

    let (status, out) = shop.on(&cart, "DELETE", &format!("/items/{one}"), None).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["items"].as_array().unwrap().len(), 1);
    assert_eq!(out["items"][0]["id"], two.as_str());
    assert_eq!(shop.count("stock_reservations", "1 = 1").await, 1);

    let (status, out) = shop.on(&cart, "DELETE", &format!("/items/{two}"), None).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["id"], cart.id.as_str());
    assert_eq!(shop.count("stock_reservations", "1 = 1").await, 0);
    assert_eq!(shop.count("stock_levels", "reserved_count <> 0").await, 0);
}

#[tokio::test]
async fn line_edits_replay_and_refuse_completed_carts() {
    let shop = Shop::new().await;
    let (_, variant) = shop.product("Keyed", 4).await;
    let cart = shop.cart().await;
    let line = shop.add(&cart, &variant, 1).await;
    let uri = format!("/store/carts/{}/items/{line}", cart.id);
    let headers = [("x-ecom-api-key", shop.publishable.as_str()), ("x-ecom-cart-token", cart.token.as_str()), ("idempotency-key", "edit")];
    let first = shop.call("PATCH", &uri, &headers, Some(json!({"quantity": 2}))).await;
    assert_eq!(first.0, 200, "{}", first.1);
    shop.add(&cart, &variant, 1).await;
    assert_eq!(shop.call("PATCH", &uri, &headers, Some(json!({"quantity": 2}))).await, first);
    let headers = [("x-ecom-api-key", shop.publishable.as_str()), ("x-ecom-cart-token", cart.token.as_str()), ("idempotency-key", "remove")];
    let removed = shop.call("DELETE", &uri, &headers, None).await;
    assert_eq!(removed.0, 200, "{}", removed.1);
    assert_eq!(shop.call("DELETE", &uri, &headers, None).await, removed);

    let line = shop.add(&cart, &variant, 1).await;
    shop.exec("UPDATE carts SET completed_at = NOW WHERE store_id = ?1").await;
    let path = format!("/items/{line}");
    for (method, body) in [("PATCH", Some(json!({"quantity": 2}))), ("DELETE", None)] {
        let (status, out) = shop.on(&cart, method, &path, body).await;
        assert_eq!(status, 409, "{out}");
        assert_eq!(out["error"]["code"], "cart_completed");
    }
}
