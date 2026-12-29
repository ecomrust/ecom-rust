use ecom_api::{AppState, build_router};
use ecom_identity::{AuthKeys, SetupInput, consume_setup, create_secret_key, issue_setup_token};
use ecom_kernel::Db;
use ecom_test_support::{TestDb};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    db: Db,
    keys: AuthKeys,
    store_id: Uuid,
    staff: String,
    publishable: String,
    app: axum::Router,
}

impl Shop {
    async fn new() -> Self {
        Self::in_country("US").await
    }

    async fn in_country(country: &str) -> Self {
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
                first_name: "Delivery".into(),
                last_name: "Shop".into(),
                store_name: "Delivery".into(),
                country_code: country.into(),
            },
        )
        .await
        .expect("setup");
        let files = std::env::temp_dir().join(format!("ecom-fulfillments-{}", setup.store_id));
        let plugins = ecom_test_support::fixture_plugins(&db).await;
        let app = build_router(AppState::commerce_with_plugins(
            db.clone(),
            keys.clone(),
            files,
            plugins,
        ));
        Self {
            _db: test_db,
            db,
            keys,
            store_id: setup.store_id,
            staff: setup.access_token,
            publishable: setup.publishable_key,
            app,
        }
    }

    async fn call(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(format!("/api/v1{uri}"));
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let bytes = body
            .map(|value| serde_json::to_vec(&value).unwrap())
            .unwrap_or_default();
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
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn admin(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let bearer = format!("Bearer {}", self.staff);
        let store = self.store_id.to_string();
        self.call(
            method,
            &format!("/admin{path}"),
            &[("authorization", &bearer), ("x-ecom-store-id", &store)],
            body,
        )
        .await
    }

    async fn ok(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (status, out) = self.admin(method, path, body).await;
        assert!(status < 300, "{method} {path}: {status} {out}");
        out
    }

    async fn key(&self, store: Uuid, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        let key = create_secret_key(&self.db, &self.keys, store, "robot", &scopes)
            .await
            .unwrap();
        format!("Bearer {}", key.plaintext_token)
    }

    async fn as_key(
        &self,
        key: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        self.call(
            method,
            &format!("/admin{path}"),
            &[("authorization", key)],
            body,
        )
        .await
    }

    async fn store(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut headers = vec![("x-ecom-api-key", self.publishable.as_str())];
        if !token.is_empty() {
            headers.push(("x-ecom-cart-token", token));
        }
        self.call(method, &format!("/store{path}"), &headers, body)
            .await
    }

    /// A placed order of two units, and the shopper's token.
    async fn order(&self) -> (String, String, Value) {
        let product = self
            .ok("POST", "/products", Some(json!({"name": format!("Tote {}", Uuid::now_v7()), "stock": 20, "price": {"amount": "10", "currency": "USD"}})))
            .await;
        let id = product["id"].as_str().unwrap();
        self.ok("POST", &format!("/products/{id}/activate"), Some(json!({}))).await;
        let (_, created) = self.store("POST", "/carts", "", Some(json!({}))).await;
        let path = format!("/carts/{}", created["id"].as_str().unwrap());
        let token = created["token"].as_str().unwrap().to_string();
        let (_, methods) = self.store("GET", "/delivery_methods", "", None).await;
        for (method, suffix, body) in [
            ("POST", "/items", json!({"variant_id": product["default_variant_id"], "quantity": 2})),
            ("PATCH", "", json!({
                "email": "buyer@example.com",
                "shipping_address": {"city": "Austin", "country_code": "US"},
                "delivery_method_id": methods["data"][0]["id"],
            })),
            ("POST", "/payments", json!({})),
        ] {
            let (status, out) = self.store(method, &format!("{path}{suffix}"), &token, Some(body)).await;
            assert!(status < 300, "{suffix}: {status} {out}");
        }
        let (status, out) = self.store("POST", &format!("{path}/complete"), &token, Some(json!({}))).await;
        assert_eq!(status, 200, "{out}");
        let order = out["order"].clone();
        (order["id"].as_str().unwrap().into(), token, order)
    }

    async fn keyed(&self, method: &str, path: &str, key: &str, body: Option<Value>) -> Value {
        let bearer = format!("Bearer {}", self.staff);
        let store = self.store_id.to_string();
        let (status, out) = self
            .call(
                method,
                &format!("/admin{path}"),
                &[("authorization", &bearer), ("x-ecom-store-id", &store), ("idempotency-key", key)],
                body,
            )
            .await;
        assert_eq!(status, 200, "{out}");
        out
    }

    async fn exec(&self, sql: &str) {
        use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
        let tx = self.db.begin(&ecom_kernel::TenantContext::new(self.store_id, "test")).await.unwrap();
        let stmt = match tx.dialect() {
            ecom_db::Dialect::Postgres => Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                sql.replace("?1", "$1::uuid"),
                [self.store_id.to_string().into()],
            ),
            ecom_db::Dialect::Sqlite => Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                sql,
                [self.store_id.as_bytes().to_vec().into()],
            ),
        };
        tx.conn().execute_raw(stmt).await.unwrap();
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn fulfill_route_replay() {
    let shop = Shop::new().await;
    let (order, _, placed) = shop.order().await;
    let base = format!("/orders/{order}/fulfillments");
    let listed = shop.ok("GET", &base, None).await;
    assert_eq!(listed["data"].as_array().unwrap().len(), 1);
    let first = &listed["data"][0];
    assert_eq!(first["order_id"], order.as_str());
    assert_eq!(first["status"], "unfulfilled");
    let locations = shop.ok("GET", "/stock_locations", None).await;
    let location = &locations["data"][0];
    assert_eq!(first["stock_location_id"], location["id"]);
    assert!(location["name"].is_string());
    assert_eq!(first["stock_location_name"], location["name"]);
    assert_eq!(first["number"], format!("{}-F1", placed["number"].as_str().unwrap()));
    let one = format!("{base}/{}", first["id"].as_str().unwrap());

    let reader = shop.key(shop.store_id, &["read_fulfillments"]).await;
    let other = shop.key(shop.store_id, &["read_orders", "write_orders"]).await;
    assert_eq!(shop.as_key(&reader, "GET", &base, None).await.0, 200);
    assert_eq!(shop.as_key(&other, "GET", &base, None).await.0, 403);
    for (method, suffix) in [("POST", "/fulfill"), ("PATCH", ""), ("POST", "/mark_delivered"), ("POST", "/cancel")] {
        let (status, out) = shop.as_key(&reader, method, &format!("{one}{suffix}"), Some(json!({}))).await;
        assert_eq!(status, 403, "{suffix}: {out}");
    }

    shop.exec("UPDATE payments SET status = 'failed' WHERE store_id = ?1").await;
    let (status, out) = shop.admin("POST", &format!("{one}/fulfill"), None).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("order_not_paid")));
    shop.exec("UPDATE payments SET status = 'pending' WHERE store_id = ?1").await;
    shop.exec("UPDATE stock_levels SET count_on_hand = 0 WHERE store_id = ?1").await;
    let (status, out) = shop.admin("POST", &format!("{one}/fulfill"), None).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("insufficient_stock")));
    shop.exec("UPDATE stock_levels SET count_on_hand = 20 WHERE store_id = ?1").await;

    // Every keyed write must mark its claim committed inside its own transaction.
    {
        use sea_orm::ConnectionTrait;
        let owner = sea_orm::Database::connect(shop._db.owner_url()).await.unwrap();
        let trigger = match ecom_test_support::test_dialect() {
            ecom_db::Dialect::Postgres => "CREATE FUNCTION keep_committed() RETURNS trigger AS $$ BEGIN \
                RAISE EXCEPTION 'claim was not committed'; END $$ LANGUAGE plpgsql; \
                CREATE TRIGGER keep_committed BEFORE UPDATE ON idempotency_keys FOR EACH ROW \
                WHEN (NEW.status = 'completed' AND OLD.status = 'in_progress') \
                EXECUTE FUNCTION keep_committed();",
            ecom_db::Dialect::Sqlite => "CREATE TRIGGER keep_committed BEFORE UPDATE ON idempotency_keys \
                WHEN NEW.status = 'completed' AND OLD.status = 'in_progress' \
                BEGIN SELECT RAISE(ABORT, 'claim was not committed'); END;",
        };
        owner.execute_unprepared(trigger).await.unwrap();
        owner.close().await.unwrap();
    }
    let body = json!({
        "items": [{"line_item_id": first["items"][0]["line_item_id"], "quantity": 1}],
        "tracking_number": "abc123",
        "carrier": "UPS",
        "notify_customer": true,
    });
    let shipped = shop.keyed("POST", &format!("{one}/fulfill"), "ship", Some(body.clone())).await;
    assert_eq!(shipped["status"], "fulfilled");
    assert_eq!(shipped["stock_location_name"], location["name"]);
    assert_eq!(shipped["tracking_number"], "ABC123");
    assert_eq!(shop.keyed("POST", &format!("{one}/fulfill"), "ship", Some(body)).await, shipped);
    assert_eq!(shop.ok("GET", &format!("/orders/{order}"), None).await["fulfillment_status"], "partial");

    let patch = json!({"tracking_number": "xyz", "carrier": null});
    let edited = shop.keyed("PATCH", &one, "track", Some(patch.clone())).await;
    assert_eq!(edited["deliveries"][0]["tracking_number"], "XYZ");
    assert!(edited["carrier"].is_null());
    assert_eq!(shop.keyed("PATCH", &one, "track", Some(patch)).await, edited);

    let delivered = shop.keyed("POST", &format!("{one}/mark_delivered"), "deliver", None).await;
    assert_eq!(delivered["status"], "delivered");
    assert_eq!(shop.keyed("POST", &format!("{one}/mark_delivered"), "deliver", None).await, delivered);
    let (status, out) = shop.admin("POST", &format!("{one}/cancel"), None).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("not_cancellable")));

    let listed = shop.ok("GET", &base, None).await;
    let rest = format!("{base}/{}/cancel", listed["data"][1]["id"].as_str().unwrap());
    let canceled = shop.keyed("POST", &rest, "cancel", None).await;
    assert_eq!(canceled["status"], "canceled");
    assert_eq!(shop.keyed("POST", &rest, "cancel", None).await, canceled);
    assert_eq!(shop.ok("GET", &format!("/orders/{order}"), None).await["fulfillment_status"], "delivered");

    let (second, _, _) = shop.order().await;
    let crossed = format!("/orders/{second}/fulfillments/{}/fulfill", first["id"].as_str().unwrap());
    assert_eq!(shop.admin("POST", &crossed, None).await.0, 404);
    let out = shop.ok("POST", &format!("/orders/{second}/cancel"), None).await;
    assert_eq!(out["fulfillment_status"], "canceled");
    let listed = shop.ok("GET", &format!("/orders/{second}/fulfillments"), None).await;
    assert_eq!(listed["data"][0]["status"], "canceled");
}

#[tokio::test]
async fn store_order_includes_shipping_address() {
    let shop = Shop::new().await;
    let (order, token, placed) = shop.order().await;
    assert_eq!(placed["shipping_address"]["city"], "Austin");
    assert_eq!(placed["fulfillments"][0]["status"], "unfulfilled");
    let id = placed["fulfillments"][0]["id"].as_str().unwrap();
    shop.ok(
        "POST",
        &format!("/orders/{order}/fulfillments/{id}/fulfill"),
        Some(json!({"tracking_number": "track-1", "carrier": "DHL"})),
    )
    .await;
    let (status, read) = shop.store("GET", &format!("/orders/{order}"), &token, None).await;
    assert_eq!(status, 200, "{read}");
    assert_eq!(read["shipping_address"]["country_code"], "US");
    assert_eq!(read["fulfillment_status"], "fulfilled");
    let f = &read["fulfillments"][0];
    assert_eq!(f["status"], "fulfilled");
    assert_eq!(f["tracking_number"], "TRACK-1");
    assert_eq!(f["deliveries"][0]["carrier"], "DHL");
    assert_eq!(f["items"][0]["status"], "shipped");
    assert_eq!(shop.store("GET", &format!("/orders/{order}"), "wrong", None).await.0, 404);

    let admin = shop.ok("GET", &format!("/orders/{order}"), None).await;
    assert!(admin.get("fulfillments").is_none());
}

#[tokio::test]
async fn deleted_locations_keep_their_name_on_fulfillments() {
    let shop = Shop::new().await;
    let (order, _, _) = shop.order().await;
    let base = format!("/orders/{order}/fulfillments");
    let before = shop.ok("GET", &base, None).await["data"][0]["stock_location_name"].clone();
    assert!(before.is_string());
    shop.exec("UPDATE stock_locations SET deleted_at = created_at WHERE store_id = ?1").await;
    let after = shop.ok("GET", &base, None).await;
    assert_eq!(after["data"][0]["stock_location_name"], before);
}
