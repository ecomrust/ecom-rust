use base64::Engine;
use ecom_api::{AppState, build_router};
use ecom_db::Dialect;
use ecom_identity::{AuthKeys, SetupInput, consume_setup, create_secret_key, issue_setup_token};
use ecom_kernel::{Db, TenantContext, Tx};
use ecom_test_support::{MailSink, TestDb};
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, DatabaseBackend, QueryResult, Statement};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    sink: MailSink,
    state: AppState,
    store_id: Uuid,
    staff: String,
    publishable: String,
    files: std::path::PathBuf,
    app: axum::Router,
}

impl Drop for Shop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.files);
    }
}

fn stmt(tx: &Tx, sql: &str) -> Statement {
    let store = tx.store_id();
    match tx.dialect() {
        Dialect::Postgres => Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            sql.replace("$1", "$1::uuid"),
            [sea_orm::Value::from(store.to_string())],
        ),
        Dialect::Sqlite => Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            sql.replace("$1", "?1").replace("now()", "datetime('now')").replace("::text", ""),
            [sea_orm::Value::from(store.as_bytes().to_vec())],
        ),
    }
}

fn decoded(mail: &str) -> String {
    mail.split("Content-Transfer-Encoding: base64\r\n\r\n")
        .skip(1)
        .map(|part| {
            let body: String = part.lines().take_while(|l| !l.starts_with("--")).collect();
            String::from_utf8(base64::engine::general_purpose::STANDARD.decode(body).unwrap()).unwrap()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

impl Shop {
    async fn new() -> Self {
        Self::in_country("US").await
    }

    async fn in_country(country: &str) -> Self {
        let test = TestDb::new().await;
        let db = Db::new(test.db().clone());
        let keys = AuthKeys::generate().unwrap();
        let setup = consume_setup(
            &db,
            &keys,
            SetupInput {
                setup_token: issue_setup_token(&db, &keys).await.unwrap(),
                email: "owner@example.com".into(),
                password: "correct-horse".into(),
                first_name: "Shop".into(),
                last_name: "Owner".into(),
                store_name: "Downloads".into(),
                country_code: country.into(),
            },
        )
        .await
        .unwrap();
        let sink = MailSink::new();
        let plugins = ecom_test_support::fixture_plugins_with_mail(&db, sink.path()).await;
        let files = std::env::temp_dir().join(format!("ecom-digital-{}", setup.store_id));
        let state = AppState::commerce_with_plugins(db, keys, files.clone(), plugins);
        let shop = Self {
            _db: test,
            sink,
            app: build_router(state.clone()),
            state,
            store_id: setup.store_id,
            staff: setup.access_token,
            publishable: setup.publishable_key,
            files,
        };
        let store = shop.admin("GET", "/store", Value::Null).await;
        shop.admin("PATCH", "/store", json!({"storefront_url": "https://shop.example", "lock_version": store["lock_version"]})).await;
        shop
    }

    fn ctx(&self) -> TenantContext {
        TenantContext::new(self.store_id, "test")
    }

    async fn send(&self, req: axum::http::Request<axum::body::Body>) -> (u16, axum::http::HeaderMap, Vec<u8>) {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let (status, headers) = (res.status().as_u16(), res.headers().clone());
        (status, headers, res.into_body().collect().await.unwrap().to_bytes().to_vec())
    }

    async fn raw(&self, method: &str, path: &str, headers: &[(&str, &str)], body: Value) -> (u16, Value) {
        let mut req = axum::http::Request::builder().method(method).uri(format!("/api/v1{path}"));
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let bytes = if body.is_null() { Vec::new() } else { serde_json::to_vec(&body).unwrap() };
        if !bytes.is_empty() {
            req = req.header("content-type", "application/json");
        }
        let (status, _, out) = self.send(req.body(axum::body::Body::from(bytes)).unwrap()).await;
        (status, serde_json::from_slice(&out).unwrap_or(Value::Null))
    }

    async fn staff(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let bearer = format!("Bearer {}", self.staff);
        let store = self.store_id.to_string();
        self.raw(method, &format!("/admin{path}"), &[("authorization", &bearer), ("x-ecom-store-id", &store)], body).await
    }

    async fn admin(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, out) = self.staff(method, path, body).await;
        assert!(status < 300, "{method} {path}: {status} {out}");
        out
    }

    async fn keyed(&self, method: &str, path: &str, key: &str, body: Value) -> (u16, Value) {
        let bearer = format!("Bearer {}", self.staff);
        let store = self.store_id.to_string();
        let headers = [("authorization", bearer.as_str()), ("x-ecom-store-id", store.as_str()), ("idempotency-key", key)];
        self.raw(method, &format!("/admin{path}"), &headers, body).await
    }

    async fn key(&self, store: Uuid, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        let key = create_secret_key(&self.state.db, &self.state.keys, store, "robot", &scopes).await.unwrap();
        format!("Bearer {}", key.plaintext_token)
    }

    async fn store(&self, method: &str, path: &str, extra: &[(&str, &str)], body: Value) -> (u16, Value) {
        let mut headers = vec![("x-ecom-api-key", self.publishable.as_str())];
        headers.extend_from_slice(extra);
        self.raw(method, &format!("/store{path}"), &headers, body).await
    }

    async fn on(&self, token: &str, method: &str, path: &str, body: Value) -> Value {
        let (status, out) = self.store(method, path, &[("x-ecom-cart-token", token)], body).await;
        assert!(status < 300, "{method} {path}: {status} {out}");
        out
    }

    async fn upload(&self, visibility: &str, kind: &str, bytes: &[u8]) -> String {
        let mut body = format!(
            "--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"guide.pdf\"\r\nContent-Type: {kind}\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n--b--\r\n");
        let req = axum::http::Request::post(format!("/api/v1/admin/files?visibility={visibility}"))
            .header("authorization", format!("Bearer {}", self.staff))
            .header("x-ecom-store-id", self.store_id.to_string())
            .header("content-type", "multipart/form-data; boundary=b")
            .body(axum::body::Body::from(body))
            .unwrap();
        let (status, _, out) = self.send(req).await;
        let out: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(status, 201, "{out}");
        id(&out)
    }

    async fn profile(&self, kind: &str) -> String {
        let profiles = self.admin("GET", "/delivery_profiles", Value::Null).await;
        id(profiles["data"].as_array().unwrap().iter().find(|p| p["kind"] == kind).unwrap())
    }

    /// An active digital product with one asset.
    async fn product(&self, currency: &str, limits: Value) -> (Value, Value) {
        let digital = self.profile("digital").await;
        let product = self
            .admin("POST", "/products", json!({"name": format!("Guide {}", Uuid::now_v7()), "price": {"amount": "12", "currency": currency}, "delivery_profile_id": digital}))
            .await;
        assert_eq!(product["delivery_profile_id"], digital.as_str());
        let file = self.upload("private", "application/pdf", b"%PDF guide").await;
        let mut body = json!({"file_token": file, "variant_id": product["default_variant_id"]});
        body.as_object_mut().unwrap().extend(limits.as_object().unwrap().clone());
        let asset = self.admin("POST", &format!("/products/{}/digital_assets", id(&product)), body).await;
        self.admin("POST", &format!("/products/{}/activate", id(&product)), json!({})).await;
        (product, asset)
    }

    async fn cart(&self, product: &Value, quantity: i32) -> (String, String) {
        let (_, cart) = self.store("POST", "/carts", &[], json!({})).await;
        let path = format!("/carts/{}", id(&cart));
        let token = cart["token"].as_str().unwrap().to_string();
        self.on(&token, "POST", &format!("{path}/items"), json!({"variant_id": product["default_variant_id"], "quantity": quantity})).await;
        (path, token)
    }

    /// Buy a digital product without an address and capture its offline payment.
    async fn buy(&self, product: &Value, quantity: i32, session: Option<&str>) -> (Value, String) {
        let (order, token) = self.place(product, quantity, session).await;
        self.capture(&order).await;
        (order, token)
    }

    async fn payment(&self, order: &Value) -> Value {
        self.admin("GET", &format!("/orders/{}/payments", id(order)), Value::Null).await["data"][0].clone()
    }

    async fn capture(&self, order: &Value) {
        let payment = self.payment(order).await;
        self.admin("POST", &format!("/orders/{}/payments/{}/capture", id(order), id(&payment)), Value::Null).await;
    }

    /// Place a digital order paid offline, leaving the payment pending.
    async fn place(&self, product: &Value, quantity: i32, session: Option<&str>) -> (Value, String) {
        let (path, token) = self.cart(product, quantity).await;
        if let Some(bearer) = session {
            let headers = [("x-ecom-cart-token", token.as_str()), ("authorization", bearer)];
            let (status, out) = self.store("POST", &format!("{path}/associate"), &headers, json!({})).await;
            assert_eq!(status, 200, "{out}");
        }
        let cart = self.on(&token, "PATCH", &path, json!({"email": "buyer@example.com"})).await;
        assert_eq!(cart["requirements"], json!([{"code": "payment_required", "step": "payment"}]), "{cart}");
        assert_eq!(cart["fulfillments"][0]["fulfillment_type"], "digital");
        self.on(&token, "POST", &format!("{path}/payments"), json!({})).await;
        let done = self.on(&token, "POST", &format!("{path}/complete"), json!({})).await;
        (done["order"].clone(), token)
    }

    async fn rows(&self, sql: &str) -> Vec<QueryResult> {
        let tx = self.state.db.begin_read(&self.ctx()).await.unwrap();
        let rows = tx.conn().query_all_raw(stmt(&tx, sql)).await.unwrap();
        tx.commit().await.unwrap();
        rows
    }

    async fn exec(&self, sql: &str) {
        let tx = self.state.db.begin(&self.ctx()).await.unwrap();
        tx.conn().execute_raw(stmt(&tx, sql)).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn events(&self, name: &str) -> Vec<Value> {
        self.rows(&format!("SELECT payload::text AS payload FROM outbox_events WHERE store_id = $1 AND name = '{name}' ORDER BY id"))
            .await
            .iter()
            .map(|r| serde_json::from_str(&r.try_get::<String>("", "payload").unwrap()).unwrap())
            .collect()
    }

    async fn auto_fulfill(&self, event: &Value) {
        let ports = &self.state.kernel.ports;
        let order = event["order_id"].as_str().unwrap().parse().unwrap();
        ports.fulfillment.auto_fulfill(&self.ctx(), ports, order).await.unwrap();
    }

    async fn send_links(&self, event: &Value) {
        let ports = &self.state.kernel.ports;
        let fulfillment = event["fulfillment_id"].as_str().unwrap().parse().unwrap();
        ports.fulfillment.send_digital_links(&self.ctx(), ports, fulfillment).await.unwrap();
    }

    async fn link(&self, method: &str, token: &str) -> (u16, Option<String>) {
        let req = axum::http::Request::builder()
            .method(method)
            .uri(format!("/api/v1/store/digital_links/{token}"))
            .header("x-ecom-api-key", &self.publishable)
            .body(axum::body::Body::empty())
            .unwrap();
        let (status, headers, _) = self.send(req).await;
        (status, headers.get("location").map(|v| v.to_str().unwrap().to_string()))
    }

    async fn links(&self, order: &Value) -> Vec<Value> {
        let out = self.admin("GET", &format!("/digital_links?filter[order_id][eq]={}", id(order)), Value::Null).await;
        out["data"].as_array().unwrap().clone()
    }
}

#[tokio::test]
async fn digital_autofulfill_once() {
    let shop = Shop::in_country("JP").await;
    let (product, _) = shop.product("JPY", json!({})).await;
    let (order, token) = shop.buy(&product, 2, None).await;
    assert_eq!(order["total"], "24");
    assert!(order["shipping_address"].is_null());
    assert_eq!(order["fulfillments"][0]["fulfillment_type"], "digital");
    assert_eq!(order["fulfillments"][0]["status"], "unfulfilled");
    assert_eq!(order["digital_links"], json!([]));

    let placed = shop.events("order.placed").await.pop().unwrap();
    assert_eq!(placed["order_id"], order["id"]);
    assert!(placed["payment_status"].is_string());
    assert_eq!(placed["product_ids"], json!([product["id"]]));

    shop.exec("UPDATE payments SET status = 'failed' WHERE store_id = $1").await;
    shop.auto_fulfill(&placed).await;
    assert!(shop.links(&order).await.is_empty());
    shop.exec("UPDATE payments SET status = 'completed' WHERE store_id = $1").await;

    tokio::join!(shop.auto_fulfill(&placed), shop.auto_fulfill(&placed));
    shop.auto_fulfill(&placed).await;
    let fulfilled = shop.events("fulfillment.fulfilled").await;
    assert_eq!(fulfilled.len(), 1);
    let links = shop.links(&order).await;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0]["filename"], "guide.pdf");
    assert_eq!(links[0]["authorizable"], true);

    shop.send_links(&fulfilled[0]).await;
    shop.send_links(&fulfilled[0]).await;
    let mail = shop.sink.messages();
    assert_eq!(mail.len(), 1);
    let download = links[0]["token"].as_str().unwrap();
    assert!(decoded(&mail[0]).contains(&format!("https://shop.example/downloads/{download}")));
    assert!(shop.rows("SELECT id FROM outbox_events WHERE store_id = $1 AND payload::text LIKE '%/downloads/%'").await.is_empty());

    let read = shop.on(&token, "GET", &format!("/orders/{}", id(&order)), Value::Null).await;
    assert_eq!(read["fulfillment_status"], "fulfilled");
    assert_eq!(read["digital_links"][0]["token"], download);
    assert!(read["digital_links"][0]["download_url"].as_str().unwrap().ends_with(&format!("/digital_links/{download}")));

    let (status, location) = shop.link("GET", download).await;
    assert_eq!(status, 302);
    let file = axum::http::Request::get(location.unwrap()).body(axum::body::Body::empty()).unwrap();
    assert_eq!(shop.send(file).await.2, b"%PDF guide");

    // A signed-in customer also finds the links in the account.
    let (status, session) = shop.store("POST", "/auth/register", &[], json!({"email": "ada@example.com", "password": "correct-horse"})).await;
    assert_eq!(status, 201, "{session}");
    let bearer = format!("Bearer {}", session["access_token"].as_str().unwrap());
    let (mine, _) = shop.buy(&product, 1, Some(&bearer)).await;
    shop.auto_fulfill(&shop.events("order.placed").await.pop().unwrap()).await;
    let (status, list) = shop.store("GET", "/customers/me/digital_links", &[("authorization", &bearer)], Value::Null).await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["data"].as_array().unwrap().len(), 1);
    assert_eq!(list["data"][0]["order_id"], mine["id"]);
    let (_, detail) = shop.store("GET", &format!("/customers/me/orders/{}", id(&mine)), &[("authorization", &bearer)], Value::Null).await;
    assert_eq!(detail["digital_links"][0]["order_id"], mine["id"]);
}

#[tokio::test]
async fn download_click_limit() {
    let shop = Shop::new().await;
    let (product, _) = shop.product("USD", json!({"authorized_clicks": 2, "authorized_days": 3})).await;
    let (order, _) = shop.buy(&product, 1, None).await;
    shop.auto_fulfill(&shop.events("order.placed").await.pop().unwrap()).await;
    let link = shop.links(&order).await.remove(0);
    let token = link["token"].as_str().unwrap();
    assert!(link["expires_at"].is_string());

    for _ in 0..3 {
        assert_eq!(shop.link("HEAD", token).await.0, 200);
    }
    assert_eq!(shop.links(&order).await[0]["access_counter"], 0);
    assert_eq!(shop.link("GET", token).await.0, 302);
    let (a, b) = tokio::join!(shop.link("GET", token), shop.link("GET", token));
    let mut both = [a.0, b.0];
    both.sort();
    assert_eq!(both, [302, 403]);
    assert_eq!(shop.link("HEAD", token).await.0, 403);
    assert_eq!(shop.link("GET", token).await.0, 403);
    let used = shop.links(&order).await.remove(0);
    assert_eq!(used["access_counter"], 2);
    assert_eq!(used["access_limit_exceeded"], true);

    let reset = format!("/digital_links/{}/reset", id(&link));
    let reader = shop.key(shop.store_id, &["read_orders"]).await;
    assert_eq!(shop.raw("POST", &format!("/admin{reset}"), &[("authorization", &reader)], Value::Null).await.0, 403);
    let (status, fresh) = shop.keyed("POST", &reset, "reset", Value::Null).await;
    assert_eq!(status, 200, "{fresh}");
    assert_eq!(fresh["access_counter"], 0);
    assert_eq!(shop.keyed("POST", &reset, "reset", Value::Null).await.1, fresh);

    shop.exec("UPDATE digital_links SET issued_at = '2000-01-01 00:00:00' WHERE store_id = $1").await;
    assert_eq!(shop.link("HEAD", token).await.0, 403);
    assert_eq!(shop.link("GET", token).await.0, 403);
    assert_eq!(shop.links(&order).await[0]["expired"], true);
    shop.admin("POST", &reset, Value::Null).await;
    assert_eq!(shop.link("HEAD", token).await.0, 200);

    shop.exec("UPDATE payments SET status = 'failed' WHERE store_id = $1").await;
    assert_eq!(shop.link("GET", token).await.0, 403);
    shop.exec("UPDATE payments SET status = 'completed' WHERE store_id = $1").await;

    let forged = format!("{}{}", &token[..token.len() - 1], if token.ends_with('0') { '1' } else { '0' });
    assert_eq!(shop.link("HEAD", &forged).await.0, 403);
    assert_eq!(shop.link("GET", &forged).await.0, 403);
    assert_eq!(shop.link("GET", "nonsense").await.0, 403);
    assert_eq!(shop.links(&order).await[0]["access_counter"], 0);
}

#[tokio::test]
async fn admin_digital_asset_routes() {
    let shop = Shop::new().await;
    let (product, asset) = shop.product("USD", json!({"authorized_clicks": 5})).await;
    let base = format!("/products/{}/digital_assets", id(&product));
    assert_eq!(asset["filename"], "guide.pdf");
    assert_eq!(asset["authorized_clicks"], 5);
    assert!(asset["authorized_days"].is_null());
    assert_eq!(shop.admin("GET", &base, Value::Null).await["data"][0], asset);

    let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0];
    let public = shop.upload("public", "image/png", &png).await;
    let (status, out) = shop.staff("POST", &base, json!({"file_token": public})).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("attachment_must_be_private")));
    let (status, out) = shop.staff("POST", &base, json!({"file_token": Uuid::now_v7()})).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("upload_not_found")));
    let file = shop.upload("private", "text/plain", b"notes").await;
    assert_eq!(shop.staff("POST", &base, json!({"file_token": file, "authorized_clicks": 0})).await.0, 422);
    assert_eq!(shop.staff("POST", &base, json!({"file_token": file, "variant_id": Uuid::now_v7()})).await.0, 422);

    let reader = shop.key(shop.store_id, &["read_products"]).await;
    let path = format!("/admin{base}");
    assert_eq!(shop.raw("GET", &path, &[("authorization", &reader)], Value::Null).await.0, 200);
    assert_eq!(shop.raw("POST", &path, &[("authorization", &reader)], json!({"file_token": file})).await.0, 403);

    let other = ecom_test_support::seed_two_stores(shop.state.db.pool()).await.unwrap().store_b;
    let stranger = shop.key(other, &["read_products", "write_products", "read_orders", "write_orders"]).await;
    assert_eq!(shop.raw("GET", &path, &[("authorization", &stranger)], Value::Null).await.0, 404);
    assert_eq!(shop.raw("DELETE", &format!("{path}/{}", id(&asset)), &[("authorization", &stranger)], Value::Null).await.0, 404);

    let (status, second) = shop.keyed("POST", &base, "asset", json!({"file_token": file})).await;
    assert_eq!(status, 201, "{second}");
    assert_eq!(second["variant_id"], product["default_variant_id"]);
    assert_eq!(shop.keyed("POST", &base, "asset", json!({"file_token": file})).await.1, second);

    let (order, _) = shop.buy(&product, 1, None).await;
    shop.auto_fulfill(&shop.events("order.placed").await.pop().unwrap()).await;
    let links = shop.links(&order).await;
    assert_eq!(links.len(), 2);
    let (_, theirs) = shop.raw("GET", "/admin/digital_links", &[("authorization", &stranger)], Value::Null).await;
    assert_eq!(theirs["data"], json!([]));
    let reset = format!("/admin/digital_links/{}/reset", id(&links[0]));
    assert_eq!(shop.raw("POST", &reset, &[("authorization", &stranger)], Value::Null).await.0, 404);

    assert_eq!(shop.keyed("DELETE", &format!("{base}/{}", id(&second)), "drop", Value::Null).await.0, 204);
    assert_eq!(shop.links(&order).await.len(), 1);
    assert_eq!(shop.staff("DELETE", &format!("{base}/{}", id(&second)), Value::Null).await.0, 404);
}

#[tokio::test]
async fn store_product_digital_flag() {
    let shop = Shop::new().await;
    let (product, _) = shop.product("USD", json!({})).await;
    let pid = id(&product);
    let (_, shown) = shop.store("GET", &format!("/products/{pid}"), &[], Value::Null).await;
    assert_eq!(shown["digital"], true);
    assert_eq!(shown["in_stock"], true);
    assert_eq!(shown["purchasable"], true);
    assert_eq!(shown["variants"][0]["purchasable"], true);
    let (_, listed) = shop.store("GET", "/products", &[], Value::Null).await;
    assert_eq!(listed["data"][0]["digital"], true);

    let variant = shop.admin("POST", &format!("/products/{pid}/variants"), json!({"sku": "G2", "price": {"amount": "3", "currency": "USD"}})).await;
    assert_eq!(variant["in_stock"], true);

    let shipping = shop.profile("shipping").await;
    let moved = shop.admin("PATCH", &format!("/products/{pid}"), json!({"delivery_profile_id": shipping})).await;
    assert_eq!(moved["delivery_profile_id"], shipping.as_str());
    assert_eq!(moved["purchasable"], false);
    assert_eq!(shop.admin("GET", &format!("/products/{pid}"), Value::Null).await["delivery_profile_id"], shipping.as_str());
    let (_, shown) = shop.store("GET", &format!("/products/{pid}"), &[], Value::Null).await;
    assert_eq!(shown["digital"], false);
    assert_eq!(shop.staff("PATCH", &format!("/products/{pid}"), json!({"delivery_profile_id": Uuid::now_v7()})).await.0, 422);
    let cleared = shop.admin("PATCH", &format!("/products/{pid}"), json!({"delivery_profile_id": null})).await;
    assert!(cleared["delivery_profile_id"].is_null());
}

#[tokio::test]
async fn mixed_carts_ship_physical_items_apart() {
    let shop = Shop::new().await;
    let (guide, _) = shop.product("USD", json!({})).await;
    let mug = shop.admin("POST", "/products", json!({"name": "Mug", "stock": 5, "price": {"amount": "8", "currency": "USD"}})).await;
    shop.admin("POST", &format!("/products/{}/activate", id(&mug)), json!({})).await;
    let (path, token) = shop.cart(&guide, 1).await;
    let cart = shop.on(&token, "POST", &format!("{path}/items"), json!({"variant_id": mug["default_variant_id"], "quantity": 1})).await;
    let codes: Vec<_> = cart["requirements"].as_array().unwrap().iter().map(|r| r["code"].as_str().unwrap()).collect();
    assert!(codes.contains(&"ship_address_required") && codes.contains(&"delivery_method_required"), "{codes:?}");
    assert!(cart["delivery_method_id"].is_null(), "{cart}");

    let cart = shop
        .on(&token, "PATCH", &path, json!({"email": "buyer@example.com", "shipping_address": {"city": "Austin", "country_code": "US"}}))
        .await;
    let ship = &cart["fulfillments"][0];
    assert_eq!(ship["fulfillment_type"], "shipping");
    let cart = shop
        .on(&token, "PATCH", &format!("{path}/fulfillments/{}", id(ship)), json!({"selected_delivery_rate_id": ship["delivery_rates"][0]["id"]}))
        .await;
    assert_eq!(cart["fulfillments"][1]["fulfillment_type"], "digital");
    assert!(cart["fulfillments"][1]["selected_delivery_rate_id"].is_string());
    shop.on(&token, "POST", &format!("{path}/payments"), json!({})).await;
    let order = shop.on(&token, "POST", &format!("{path}/complete"), json!({})).await["order"].clone();
    shop.capture(&order).await;
    shop.auto_fulfill(&shop.events("order.placed").await.pop().unwrap()).await;
    let read = shop.on(&token, "GET", &format!("/orders/{}", id(&order)), Value::Null).await;
    assert_eq!(read["fulfillments"][0]["status"], "unfulfilled");
    assert_eq!(read["fulfillments"][1]["fulfillment_type"], "digital");
    assert_eq!(read["fulfillments"][1]["status"], "fulfilled");
    assert_eq!(read["digital_links"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn offline_orders_wait_for_capture() {
    let shop = Shop::new().await;
    let (product, _) = shop.product("USD", json!({})).await;
    let (order, _) = shop.place(&product, 1, None).await;
    assert_eq!(shop.payment(&order).await["status"], "pending");
    shop.auto_fulfill(&shop.events("order.placed").await.pop().unwrap()).await;
    assert!(shop.links(&order).await.is_empty());
    assert!(shop.events("fulfillment.auto_fulfill").await.is_empty());
    let fulfillment = format!("/orders/{}/fulfillments/{}/fulfill", id(&order), id(&order["fulfillments"][0]));
    let (status, out) = shop.staff("POST", &fulfillment, Value::Null).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("order_not_paid")), "{out}");

    shop.capture(&order).await;
    let queued = shop.events("fulfillment.auto_fulfill").await;
    assert_eq!(queued, vec![json!({"order_id": order["id"]})]);
    shop.auto_fulfill(&queued[0]).await;
    let link = shop.links(&order).await.remove(0);
    let token = link["token"].as_str().unwrap();
    assert_eq!(shop.link("HEAD", token).await.0, 200);

    shop.exec("UPDATE payments SET status = 'pending' WHERE store_id = $1").await;
    assert_eq!(shop.link("GET", token).await.0, 403);
    shop.exec("UPDATE payments SET status = 'completed' WHERE store_id = $1").await;

    let payment = shop.payment(&order).await;
    let refunds = format!("/orders/{}/refunds", id(&order));
    shop.admin("POST", &refunds, json!({"payment_id": payment["id"], "amount": "2.00"})).await;
    assert_eq!(shop.link("HEAD", token).await.0, 200);
    shop.admin("POST", &refunds, json!({"payment_id": payment["id"], "amount": "10.00"})).await;
    assert_eq!(shop.link("GET", token).await.0, 403);
    assert_eq!(shop.links(&order).await[0]["authorizable"], false);

    // An unpaid digital order can still be canceled.
    let (unpaid, _) = shop.place(&product, 1, None).await;
    shop.auto_fulfill(&shop.events("order.placed").await.pop().unwrap()).await;
    shop.admin("POST", &format!("/orders/{}/cancel", id(&unpaid)), json!({})).await;
}

#[tokio::test]
async fn stored_value_pays_for_downloads() {
    let shop = Shop::new().await;
    let (product, _) = shop.product("USD", json!({})).await;
    let (order, _) = shop.place(&product, 1, None).await;
    // Stored value is held on its own provider's method.
    shop.exec("UPDATE payment_methods SET provider = 'store_credit' WHERE store_id = $1").await;
    shop.exec("UPDATE payments SET amount = amount - 1 WHERE store_id = $1").await;
    let placed = shop.events("order.placed").await.pop().unwrap();
    shop.auto_fulfill(&placed).await;
    assert!(shop.links(&order).await.is_empty());

    shop.exec("UPDATE payments SET amount = amount + 1, status = 'completed' WHERE store_id = $1").await;
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    shop.state.kernel.ports.order.refresh_payment_status(&mut tx, id(&order).parse().unwrap()).await.unwrap();
    tx.commit().await.unwrap();
    let queued = shop.events("fulfillment.auto_fulfill").await;
    assert_eq!(queued.len(), 1);
    shop.auto_fulfill(&queued[0]).await;
    assert_eq!(shop.links(&order).await.len(), 1);
}

#[tokio::test]
async fn digital_delivery_ignores_later_physical_stock() {
    let shop = Shop::new().await;
    let (product, _) = shop.product("USD", json!({})).await;
    let (first, _) = shop.place(&product, 1, None).await;
    let (second, _) = shop.place(&product, 1, None).await;
    let shipping = shop.profile("shipping").await;
    let pid = id(&product);
    shop.admin("PATCH", &format!("/products/{pid}"), json!({"delivery_profile_id": shipping})).await;
    let variant = product["default_variant_id"].as_str().unwrap();
    shop.admin("PATCH", &format!("/products/{pid}/variants/{variant}"), json!({"stock": 4})).await;

    shop.capture(&first).await;
    shop.auto_fulfill(&shop.events("fulfillment.auto_fulfill").await.pop().unwrap()).await;
    assert_eq!(shop.links(&first).await.len(), 1);
    let cancel = format!("/orders/{}/fulfillments/{}/cancel", id(&second), id(&second["fulfillments"][0]));
    shop.admin("POST", &cancel, Value::Null).await;
    let read = shop.admin("GET", &format!("/products/{}", id(&product)), Value::Null).await;
    assert_eq!(read["variants"][0]["stock"], 4, "{read}");
    assert_eq!(read["variants"][0]["available_stock"], 4);
}

#[tokio::test]
async fn digital_only_carts_ignore_a_leftover_pickup_location() {
    let shop = Shop::new().await;
    shop.admin("POST", "/tax_rates", json!({"name": "GST", "rate": "0.1", "country_code": "CA"})).await;
    let (guide, _) = shop.product("USD", json!({})).await;
    let mug = shop.admin("POST", "/products", json!({"name": "Mug", "stock": 5, "price": {"amount": "10", "currency": "USD"}})).await;
    shop.admin("POST", &format!("/products/{}/activate", id(&mug)), json!({})).await;
    let spot = shop.admin("POST", "/stock_locations", json!({"name": "North", "kind": "store", "city": "Toronto", "country_code": "CA", "pickup_enabled": true})).await;
    shop.admin("POST", "/stock_levels/bulk_upsert", json!({"stock_levels": [{"variant_id": mug["default_variant_id"], "stock_location_id": spot["id"], "count_on_hand": 5}]})).await;
    let method = shop
        .admin("POST", "/delivery_methods", json!({"name": "Collect", "fulfillment_type": "pickup", "calculator": {"kind": "flat_rate", "amount": "0"}, "stock_location_ids": [spot["id"]]}))
        .await;
    let (path, token) = shop.cart(&guide, 1).await;
    shop.on(&token, "POST", &format!("{path}/items"), json!({"variant_id": mug["default_variant_id"], "quantity": 1})).await;
    let cart = shop
        .on(&token, "PATCH", &path, json!({"email": "buyer@example.com", "delivery_method_id": method["id"], "preferred_stock_location_id": spot["id"]}))
        .await;
    assert_eq!(cart["additional_tax_total"], "2.20", "{cart}");
    let line = cart["items"].as_array().unwrap().iter().find(|i| i["variant_id"] == mug["default_variant_id"]).unwrap();
    let cart = shop.on(&token, "DELETE", &format!("{path}/items/{}", id(line)), Value::Null).await;
    assert_eq!(cart["additional_tax_total"], "0.00", "{cart}");
    assert_eq!(cart["fulfillments"][0]["fulfillment_type"], "digital");
}

#[tokio::test]
async fn locations_saved_with_any_stock_policy_stay_editable() {
    let shop = Shop::new().await;
    let spot = shop.admin("POST", "/stock_locations", json!({"name": "Shop"})).await;
    shop.exec("UPDATE stock_locations SET pickup_stock_policy = 'any' WHERE store_id = $1").await;
    let path = format!("/stock_locations/{}", id(&spot));
    let renamed = shop.admin("PATCH", &path, json!({"name": "Main"})).await;
    assert_eq!(renamed["name"], "Main");
    assert_eq!(renamed["pickup_stock_policy"], "local");
    assert_eq!(shop.staff("PATCH", &path, json!({"pickup_stock_policy": "any"})).await.0, 422);
}
