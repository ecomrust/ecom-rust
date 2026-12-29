use base64::Engine;
use ecom_api::{AppState, build_router};
use ecom_db::Dialect;
use ecom_identity::customer;
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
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
    app: axum::Router,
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

fn uuid(row: &QueryResult, col: &str) -> Uuid {
    row.try_get::<Uuid>("", col)
        .unwrap_or_else(|_| Uuid::from_slice(&row.try_get::<Vec<u8>>("", col).unwrap()).unwrap())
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

fn address() -> Value {
    json!({"first_name": "Ada", "last_name": "Lovelace", "address1": "1 Main", "city": "Austin", "postal_code": "78701", "country_code": "US"})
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
                store_name: "Customers".into(),
                country_code: country.into(),
            },
        )
        .await
        .unwrap();
        let sink = MailSink::new();
        let plugins = ecom_test_support::fixture_plugins_with_mail(&db, sink.path()).await;
        let files = std::env::temp_dir().join(format!("ecom-customers-{}", setup.store_id));
        let state = AppState::commerce_with_plugins(db, keys, files, plugins);
        let shop = Self {
            _db: test,
            sink,
            app: build_router(state.clone()),
            state,
            store_id: setup.store_id,
            staff: setup.access_token,
            publishable: setup.publishable_key,
        };
        let store = shop.admin("GET", "/store", Value::Null).await;
        shop.admin("PATCH", "/store", json!({"storefront_url": "https://shop.example", "lock_version": store["lock_version"]})).await;
        shop
    }

    fn ctx(&self) -> TenantContext {
        TenantContext::new(self.store_id, "test")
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
        let res = self.app.clone().oneshot(req.body(axum::body::Body::from(bytes)).unwrap()).await.unwrap();
        let status = res.status().as_u16();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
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

    async fn store(&self, method: &str, path: &str, extra: &[(&str, &str)], body: Value) -> (u16, Value) {
        let mut headers = vec![("x-ecom-api-key", self.publishable.as_str())];
        headers.extend_from_slice(extra);
        self.raw(method, &format!("/store{path}"), &headers, body).await
    }

    async fn auth(&self, path: &str, body: Value) -> (u16, Value) {
        self.store("POST", &format!("/auth/{path}"), &[], body).await
    }

    async fn me(&self, session: &Value, method: &str, path: &str, body: Value) -> (u16, Value) {
        let bearer = format!("Bearer {}", session["access_token"].as_str().unwrap());
        self.store(method, path, &[("authorization", &bearer)], body).await
    }

    async fn register(&self, email: &str) -> Value {
        let (status, out) = self
            .auth("register", json!({"email": email, "password": "correct-horse", "first_name": " Ada ", "last_name": "Lovelace"}))
            .await;
        assert_eq!(status, 201, "{out}");
        out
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

    async fn outbox(&self, name: &str) -> Vec<(Uuid, Value)> {
        self.rows(&format!("SELECT id, payload::text AS payload FROM outbox_events WHERE store_id = $1 AND name = '{name}' ORDER BY id"))
            .await
            .iter()
            .map(|r| (uuid(r, "id"), serde_json::from_str(&r.try_get::<String>("", "payload").unwrap()).unwrap()))
            .collect()
    }

    async fn run_reset(&self, job: &(Uuid, Value)) {
        customer::send_reset(&self.state.db, &self.state.kernel.ports, &self.ctx(), job.0, job.1["email"].as_str().unwrap())
            .await
            .unwrap();
    }

    async fn reset_token(&self, email: &str) -> String {
        let (status, out) = self.auth("password_resets", json!({"email": email})).await;
        assert_eq!(status, 202, "{out}");
        let job = self.outbox(customer::SEND_PASSWORD_RESET).await.pop().unwrap();
        assert_eq!(job.1, json!({"email": email.trim().to_ascii_lowercase()}));
        self.run_reset(&job).await;
        let mail = decoded(self.sink.messages().last().unwrap());
        let link = mail.split("https://shop.example/account/reset-password?token=").nth(1).expect(&mail);
        link.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect()
    }

    async fn other_store(&self) -> (Uuid, String) {
        let id = Uuid::now_v7();
        let mut tx = self.state.db.begin(&TenantContext::new(id, "system:test")).await.unwrap();
        let new = ecom_stores::NewStore { id, name: "Other".into(), country_code: "US".into(), currency: None, locale: None };
        ecom_stores::create_store(&mut tx, new).await.unwrap();
        tx.commit().await.unwrap();
        let key = ecom_identity::create_publishable_key(&self.state.db, &self.state.keys, id, "b", None, false).await.unwrap();
        (id, key.plaintext_token)
    }

    /// A filled cart and its token.
    async fn cart(&self, currency: &str) -> (String, String) {
        let product = self
            .admin("POST", "/products", json!({"name": "Mug", "price": {"amount": "18", "currency": currency}, "stock": 50}))
            .await;
        self.admin("POST", &format!("/products/{}/activate", product["id"].as_str().unwrap()), json!({})).await;
        let (_, cart) = self.store("POST", "/carts", &[], json!({})).await;
        let path = format!("/carts/{}", cart["id"].as_str().unwrap());
        let token = cart["token"].as_str().unwrap().to_string();
        let (status, out) = self
            .store("POST", &format!("{path}/items"), &[("x-ecom-cart-token", &token)], json!({"variant_id": product["default_variant_id"], "quantity": 1}))
            .await;
        assert!(status < 300, "{out}");
        (path, token)
    }

    async fn place(&self, session: Option<&Value>, currency: &str) -> Value {
        let (path, token) = self.cart(currency).await;
        let bearer = session.map(|s| format!("Bearer {}", s["access_token"].as_str().unwrap()));
        let mut headers = vec![("x-ecom-cart-token", token.as_str())];
        if let Some(bearer) = &bearer {
            headers.push(("authorization", bearer));
            let (status, out) = self.store("POST", &format!("{path}/associate"), &headers, json!({})).await;
            assert_eq!(status, 200, "{out}");
        }
        let (_, methods) = self.store("GET", "/delivery_methods", &[], Value::Null).await;
        let patch = json!({"email": "buyer@example.com", "delivery_method_id": methods["data"][0]["id"], "shipping_address": address()});
        let (status, out) = self.store("PATCH", &path, &headers, patch).await;
        assert_eq!(status, 200, "{out}");
        let (status, out) = self.store("POST", &format!("{path}/payments"), &headers, json!({})).await;
        assert!(status < 300, "{out}");
        let (status, out) = self.store("POST", &format!("{path}/complete"), &headers, json!({})).await;
        assert!(status < 300, "{out}");
        out["order"].clone()
    }
}

#[tokio::test]
async fn refresh_reuse_revokes_family() {
    let shop = Shop::new().await;
    let first = shop.register("Ada@Example.com").await;
    assert_eq!(first["expires_in"], 900);
    assert!(first["customer_id"].is_string() && first["access_token"].is_string());
    let old = first["refresh_token"].as_str().unwrap().to_string();
    let row = shop.rows("SELECT first_name, total_spent_currency FROM customers WHERE store_id = $1").await;
    assert_eq!(row[0].try_get::<String>("", "first_name").unwrap(), "Ada");
    assert_eq!(row[0].try_get::<String>("", "total_spent_currency").unwrap(), "USD");
    let created = shop.outbox("customer.created").await;
    assert_eq!(created[0].1, json!({"customer_id": first["customer_id"]}));

    let (status, dup) = shop.auth("register", json!({"email": "ada@example.com", "password": "correct-horse"})).await;
    assert_eq!(status, 422, "{dup}");
    assert!(dup["error"]["fields"]["email"].is_array(), "{dup}");

    let (_, other) = shop.other_store().await;
    let (status, out) = shop.raw("POST", "/store/auth/refresh", &[("x-ecom-api-key", &other)], json!({"refresh_token": old})).await;
    assert_eq!((status, &out["error"]["code"]), (401, &json!("invalid_refresh_token")));

    // A stale bearer does not stop a refresh.
    let (status, second) = shop
        .store("POST", "/auth/refresh", &[("authorization", "Bearer expired")], json!({"refresh_token": old}))
        .await;
    assert_eq!(status, 200, "{second}");
    assert_ne!(second["refresh_token"], first["refresh_token"]);
    let (path, token) = shop.cart("USD").await;
    let bearer = format!("Bearer {}", second["access_token"].as_str().unwrap());
    let associate = format!("{path}/associate");
    let headers = [("authorization", bearer.as_str()), ("x-ecom-cart-token", token.as_str())];
    assert_eq!(shop.store("POST", &associate, &headers, json!({})).await.0, 200);

    let (status, out) = shop.auth("refresh", json!({"refresh_token": old})).await;
    assert_eq!((status, &out["error"]["code"]), (401, &json!("invalid_refresh_token")));
    assert_eq!(shop.auth("refresh", json!({"refresh_token": second["refresh_token"]})).await.0, 401);
    assert_eq!(shop.store("POST", &associate, &headers, json!({})).await.0, 401);

    // Concurrent refreshes of one token: one wins and the replay ends the family.
    let (status, login) = shop.auth("login", json!({"email": "ada@example.com", "password": "correct-horse"})).await;
    assert_eq!(status, 200, "{login}");
    let body = json!({"refresh_token": login["refresh_token"]});
    let (a, b) = tokio::join!(shop.auth("refresh", body.clone()), shop.auth("refresh", body));
    let mut codes = [a.0, b.0];
    codes.sort();
    assert_eq!(codes, [200, 401]);

    let (_, login) = shop.auth("login", json!({"email": "ada@example.com", "password": "correct-horse"})).await;
    assert_eq!(shop.auth("logout", json!({"refresh_token": login["refresh_token"]})).await.0, 204);
    assert_eq!(shop.auth("logout", json!({"refresh_token": "rt_unknown"})).await.0, 204);
    assert_eq!(shop.auth("refresh", json!({"refresh_token": login["refresh_token"]})).await.0, 401);
    assert_eq!(shop.me(&login, "POST", &associate, json!({})).await.0, 401);
}

#[tokio::test]
async fn password_reset_complete() {
    let shop = Shop::new().await;
    let session = shop.register("ada@example.com").await;
    let store = shop.admin("GET", "/store", Value::Null).await;
    shop.admin("PATCH", "/store", json!({"send_customer_emails": false, "lock_version": store["lock_version"]})).await;

    let (status, unknown) = shop.auth("password_resets", json!({"email": "nobody@example.com"})).await;
    assert_eq!(status, 202);
    let job = shop.outbox(customer::SEND_PASSWORD_RESET).await.pop().unwrap();
    shop.run_reset(&job).await;
    assert!(shop.sink.messages().is_empty());

    let token = shop.reset_token("Ada@example.com").await;
    assert!(token.len() > 20);
    // A replayed job keeps the delivered token.
    let job = shop.outbox(customer::SEND_PASSWORD_RESET).await.pop().unwrap();
    shop.run_reset(&job).await;
    assert_eq!(shop.sink.messages().len(), 1);
    let (_, known) = shop.auth("password_resets", json!({"email": "nobody@example.com"})).await;
    assert_eq!(known, unknown);

    let (status, out) = shop.auth("password_resets/complete", json!({"token": "nope", "password": "new-password-1"})).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("invalid_reset_token")));
    let (status, _) = shop.auth("password_resets/complete", json!({"token": token, "password": "short"})).await;
    assert_eq!(status, 422);

    let body = json!({"token": token, "password": "new-password-1"});
    let (a, b) = tokio::join!(shop.auth("password_resets/complete", body.clone()), shop.auth("password_resets/complete", body.clone()));
    let (won, lost) = if a.0 == 200 { (a, b) } else { (b, a) };
    assert_eq!((won.0, lost.0), (200, 422), "{} {}", won.1, lost.1);
    let done = won.1;
    assert_eq!(done["customer_id"], session["customer_id"]);
    assert!(done["refresh_token"].is_string());
    assert_eq!(shop.auth("password_resets/complete", body).await.0, 422);
    assert_eq!(shop.auth("refresh", json!({"refresh_token": session["refresh_token"]})).await.0, 401);
    assert_eq!(shop.auth("login", json!({"email": "ada@example.com", "password": "correct-horse"})).await.0, 401);
    assert_eq!(shop.auth("login", json!({"email": "ada@example.com", "password": "new-password-1"})).await.0, 200);
    let changed = shop.outbox("customer.password_changed").await;
    assert_eq!(changed[0].1, json!({"customer_id": session["customer_id"]}));
}

#[tokio::test]
async fn reset_retries_mint_a_fresh_token_once_per_request() {
    let shop = Shop::new().await;
    shop.register("ada@example.com").await;
    assert_eq!(shop.auth("password_resets", json!({"email": "ada@example.com"})).await.0, 202);
    let job = shop.outbox(customer::SEND_PASSWORD_RESET).await.pop().unwrap();
    let mut ports = shop.state.kernel.ports.clone();
    let plugins = std::sync::Arc::new(ecom_kernel::Plugins::new(std::sync::Arc::new(ecom_kernel::EmptyPluginHost)));
    ports.email = ecom_api::commerce_ports(shop.state.db.clone(), plugins).email;
    assert!(customer::send_reset(&shop.state.db, &ports, &shop.ctx(), job.0, "ada@example.com").await.is_err());
    let before = uuid(&shop.rows("SELECT id FROM customer_password_reset_tokens WHERE store_id = $1").await[0], "id");
    shop.run_reset(&job).await;
    let after = shop.rows("SELECT id FROM customer_password_reset_tokens WHERE store_id = $1").await;
    assert_eq!(after.len(), 1);
    assert_ne!(uuid(&after[0], "id"), before);
    let mails = shop.rows("SELECT status, attempts FROM email_deliveries WHERE store_id = $1").await;
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].try_get::<String>("", "status").unwrap(), "sent");
    assert_eq!(mails[0].try_get::<i32>("", "attempts").unwrap(), 2);

    shop.exec("UPDATE customer_password_reset_tokens SET expires_at = '2000-01-01 00:00:00' WHERE store_id = $1").await;
    let mail = decoded(&shop.sink.messages()[0]);
    let token: String = mail.split("token=").nth(1).unwrap().chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    assert_eq!(shop.auth("password_resets/complete", json!({"token": token, "password": "new-password-1"})).await.0, 422);

    for _ in 0..2 {
        assert_eq!(shop.auth("password_resets", json!({"email": "ada@example.com"})).await.0, 202);
    }
    assert_eq!(shop.auth("password_resets", json!({"email": "ada@example.com"})).await.0, 429);
}

#[tokio::test]
async fn guest_checkout_still_places() {
    let shop = Shop::new().await;
    let order = shop.place(None, "USD").await;
    assert_eq!(order["status"], "placed");
    assert!(shop.rows("SELECT id FROM customers WHERE store_id = $1").await.is_empty());
}

#[tokio::test]
async fn address_crud_replay() {
    let shop = Shop::new().await;
    let ada = shop.register("ada@example.com").await;
    let bob = shop.register("bob@example.com").await;
    for path in ["/customers/me", "/customers/me/addresses", "/customers/me/orders"] {
        assert_eq!(shop.store("GET", path, &[], Value::Null).await.0, 401, "{path}");
    }
    let (status, me) = shop.me(&ada, "GET", "/customers/me", Value::Null).await;
    assert_eq!(status, 200, "{me}");
    assert_eq!((&me["email"], &me["full_name"]), (&json!("ada@example.com"), &json!("Ada Lovelace")));
    let (status, me) = shop.me(&ada, "PATCH", "/customers/me", json!({"phone": " 555 ", "last_name": null})).await;
    assert_eq!(status, 200, "{me}");
    assert_eq!((&me["phone"], &me["last_name"]), (&json!("555"), &Value::Null));
    assert_eq!(shop.outbox("customer.updated").await.len(), 1);

    let bearer = format!("Bearer {}", ada["access_token"].as_str().unwrap());
    let keyed = [("authorization", bearer.as_str()), ("idempotency-key", "addr-1")];
    let mut home = address();
    home["label"] = json!("Home");
    let first = shop.store("POST", "/customers/me/addresses", &keyed, home.clone()).await;
    assert_eq!(first.0, 201, "{}", first.1);
    assert_eq!(shop.store("POST", "/customers/me/addresses", &keyed, home.clone()).await, first);
    let home_id = first.1["id"].as_str().unwrap().to_string();
    assert_eq!((&first.1["is_default_billing"], &first.1["is_default_shipping"]), (&json!(true), &json!(true)));
    assert_eq!(shop.me(&ada, "POST", "/customers/me/addresses", home.clone()).await.1["id"], json!(home_id));

    let mut work = address();
    work["label"] = json!("home");
    work["address1"] = json!("2 Work");
    let (status, out) = shop.me(&ada, "POST", "/customers/me/addresses", work.clone()).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("label_taken")));
    work["label"] = json!("Work");
    work["is_default_shipping"] = json!(true);
    let (status, saved) = shop.me(&ada, "POST", "/customers/me/addresses", work).await;
    assert_eq!(status, 201, "{saved}");
    assert_eq!((&saved["is_default_billing"], &saved["is_default_shipping"]), (&json!(false), &json!(true)));
    let work_path = format!("/customers/me/addresses/{}", saved["id"].as_str().unwrap());
    let (status, out) = shop.me(&ada, "POST", "/customers/me/addresses", json!({"city": "Austin"})).await;
    assert_eq!(status, 422, "{out}");

    for method in ["GET", "PATCH", "DELETE"] {
        assert_eq!(shop.me(&bob, method, &work_path, json!({})).await.0, 404, "{method}");
    }

    let (cart, token) = shop.cart("USD").await;
    let choice = json!({"shipping_address_id": saved["id"]});
    let headers = [("authorization", bearer.as_str()), ("x-ecom-cart-token", token.as_str())];
    assert_eq!(shop.store("PATCH", &cart, &[("x-ecom-cart-token", &token)], choice.clone()).await.0, 401);
    assert_eq!(shop.store("PATCH", &cart, &headers, choice.clone()).await.0, 404);
    assert_eq!(shop.store("POST", &format!("{cart}/associate"), &headers, json!({})).await.0, 200);
    let (status, out) = shop.me(&ada, "PATCH", &cart, choice.clone()).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["shipping_address"]["address1"], "2 Work");
    assert_ne!(out["shipping_address"]["id"], saved["id"]);
    let both = json!({"shipping_address_id": saved["id"], "shipping_address": address()});
    assert_eq!(shop.me(&ada, "PATCH", &cart, both).await.0, 422);

    let (status, out) = shop.me(&ada, "PATCH", &work_path, json!({"address1": "3 Work"})).await;
    assert_eq!((status, &out["address1"]), (200, &json!("3 Work")));
    let (_, out) = shop.me(&ada, "GET", &cart, Value::Null).await;
    assert_eq!(out["shipping_address"]["address1"], "2 Work");

    assert_eq!(shop.me(&ada, "DELETE", &work_path, Value::Null).await.0, 204);
    assert_eq!(shop.me(&ada, "DELETE", &work_path, Value::Null).await.0, 404);
    assert_eq!(shop.me(&ada, "PATCH", &cart, choice).await.0, 404);
    let (_, list) = shop.me(&ada, "GET", "/customers/me/addresses", Value::Null).await;
    assert_eq!(list["data"].as_array().unwrap().len(), 1);
    assert_eq!(list["data"][0]["is_default_shipping"], true);
    let (_, list) = shop.me(&bob, "GET", "/customers/me/addresses", Value::Null).await;
    assert!(list["data"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn other_customer_order_is_404() {
    let shop = Shop::in_country("JP").await;
    let ada = shop.register("ada@example.com").await;
    let bob = shop.register("bob@example.com").await;
    let one = shop.place(Some(&ada), "JPY").await;
    let two = shop.place(Some(&ada), "JPY").await;
    let theirs = shop.place(Some(&bob), "JPY").await;

    let (status, page) = shop.me(&ada, "GET", "/customers/me/orders?limit=1", Value::Null).await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["data"][0]["id"], two["id"]);
    assert_eq!(page["data"][0]["total"], "18");
    assert_eq!(page["meta"]["has_more"], true);
    let next = page["meta"]["next_cursor"].as_str().unwrap();
    let (_, page) = shop.me(&ada, "GET", &format!("/customers/me/orders?limit=1&cursor={next}"), Value::Null).await;
    assert_eq!(page["data"][0]["id"], one["id"]);
    assert_eq!(page["meta"], json!({"next_cursor": null, "has_more": false}));

    let mine = format!("/customers/me/orders/{}", one["id"].as_str().unwrap());
    let (status, detail) = shop.me(&ada, "GET", &mine, Value::Null).await;
    assert_eq!(status, 200, "{detail}");
    assert!(detail["items"].is_array() && detail["shipping_address"].is_object());
    let other = format!("/customers/me/orders/{}", theirs["id"].as_str().unwrap());
    assert_eq!(shop.me(&ada, "GET", &other, Value::Null).await.0, 404);
    assert_eq!(shop.me(&ada, "GET", &format!("/orders/{}", theirs["id"].as_str().unwrap()), Value::Null).await.0, 404);

    let ports = &shop.state.kernel.ports;
    let order: Uuid = one["id"].as_str().unwrap().parse().unwrap();
    let customer: Uuid = ada["customer_id"].as_str().unwrap().parse().unwrap();
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    ports.customer.refresh_metrics(&mut tx, &*ports.order, order).await.unwrap();
    let c = ecom_customers::show(&tx, customer).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!((c.orders_count, c.total_spent.as_str(), c.currency.as_str()), (2, "36", "JPY"));
    assert!(c.last_order_completed_at.is_some());
}

#[tokio::test]
async fn admin_customer_crud() {
    let shop = Shop::in_country("JP").await;
    let bearer = format!("Bearer {}", shop.staff);
    let store = shop.store_id.to_string();
    let keyed = [("authorization", bearer.as_str()), ("x-ecom-store-id", store.as_str()), ("idempotency-key", "c-1")];
    let input = json!({"email": " Grace@Example.com ", "first_name": "Grace", "last_name": "Hopper", "phone": "123"});
    let first = shop.raw("POST", "/admin/customers", &keyed, input.clone()).await;
    assert_eq!(first.0, 201, "{}", first.1);
    assert_eq!(shop.raw("POST", "/admin/customers", &keyed, input.clone()).await, first);
    let c = first.1;
    assert_eq!((&c["email"], &c["full_name"]), (&json!("grace@example.com"), &json!("Grace Hopper")));
    assert_eq!((&c["orders_count"], &c["total_spent"], &c["currency"]), (&json!(0), &json!("0"), &json!("JPY")));
    assert!(c["created_at"].is_string());
    let (status, out) = shop.staff("POST", "/customers", input).await;
    assert_eq!(status, 422, "{out}");
    assert!(out["error"]["fields"]["email"].is_array());

    let ada = shop.register("ada@example.com").await;
    let page = shop.admin("GET", "/customers?limit=1", Value::Null).await;
    assert_eq!(page["data"][0]["id"], ada["customer_id"]);
    let next = page["meta"]["next_cursor"].as_str().unwrap();
    let page = shop.admin("GET", &format!("/customers?limit=1&cursor={next}"), Value::Null).await;
    assert_eq!(page["data"][0]["id"], c["id"]);
    let found = shop.admin("GET", "/customers?filter[search][contains]=grace%20hop", Value::Null).await;
    assert_eq!(found["data"].as_array().unwrap().len(), 1);

    let path = format!("/customers/{}", c["id"].as_str().unwrap());
    assert_eq!(shop.admin("GET", &path, Value::Null).await["id"], c["id"]);
    let updated = shop.admin("PATCH", &path, json!({"phone": null, "first_name": "G"})).await;
    assert_eq!((&updated["phone"], &updated["first_name"]), (&Value::Null, &json!("G")));
    assert_eq!(shop.staff("PATCH", &path, json!({"email": "ada@example.com"})).await.0, 422);

    let book = format!("{path}/addresses");
    let saved = shop.admin("POST", &book, address()).await;
    let entry = format!("{book}/{}", saved["id"].as_str().unwrap());
    assert_eq!(shop.admin("GET", &entry, Value::Null).await["id"], saved["id"]);
    assert_eq!(shop.admin("PATCH", &entry, json!({"label": "Office"})).await["label"], "Office");
    assert_eq!(shop.admin("GET", &book, Value::Null).await["data"].as_array().unwrap().len(), 1);
    let ada_path = format!("/customers/{}", ada["customer_id"].as_str().unwrap());
    let crossed = format!("{ada_path}/addresses/{}", saved["id"].as_str().unwrap());
    assert_eq!(shop.staff("GET", &crossed, Value::Null).await.0, 404);
    assert_eq!(shop.staff("DELETE", &entry, Value::Null).await.0, 204);

    // A customer staff created claims the account through a reset.
    let token = shop.reset_token("grace@example.com").await;
    let (status, grace) = shop.auth("password_resets/complete", json!({"token": token, "password": "new-password-1"})).await;
    assert_eq!(status, 200, "{grace}");
    shop.admin("PATCH", &path, json!({"email": "hopper@example.com"})).await;
    assert_eq!(shop.me(&grace, "GET", "/customers/me", Value::Null).await.0, 401);
    assert_eq!(shop.outbox("customer.email_changed").await[0].1, json!({"customer_id": c["id"]}));

    let (other, _) = shop.other_store().await;
    let scopes = ["read_customers".to_string(), "write_customers".to_string()];
    let key = ecom_identity::create_secret_key(&shop.state.db, &shop.state.keys, other, "b", &scopes).await.unwrap();
    let foreign = format!("Bearer {}", key.plaintext_token);
    for (method, target) in [("GET", &path), ("PATCH", &path), ("DELETE", &path), ("GET", &book)] {
        let (status, out) = shop.raw(method, &format!("/admin{target}"), &[("authorization", &foreign)], json!({})).await;
        assert_eq!(status, 404, "{method} {target}: {out}");
    }
    let (_, list) = shop.raw("GET", "/admin/customers", &[("authorization", &foreign)], Value::Null).await;
    assert!(list["data"].as_array().unwrap().is_empty());
    let reader = ecom_identity::create_secret_key(&shop.state.db, &shop.state.keys, shop.store_id, "r", &scopes[..1]).await.unwrap();
    let reader = format!("Bearer {}", reader.plaintext_token);
    assert_eq!(shop.raw("DELETE", &format!("/admin{path}"), &[("authorization", &reader)], Value::Null).await.0, 403);

    let (cart, token) = shop.cart("JPY").await;
    let ada_bearer = format!("Bearer {}", ada["access_token"].as_str().unwrap());
    let headers = [("authorization", ada_bearer.as_str()), ("x-ecom-cart-token", token.as_str())];
    assert_eq!(shop.store("POST", &format!("{cart}/associate"), &headers, json!({})).await.0, 200);
    assert_eq!(shop.staff("DELETE", &ada_path, Value::Null).await.0, 204);
    assert_eq!(shop.staff("DELETE", &ada_path, Value::Null).await.0, 404);
    assert_eq!(shop.me(&ada, "GET", "/customers/me", Value::Null).await.0, 401);
    let (_, detached) = shop.store("GET", &cart, &[("x-ecom-cart-token", &token)], Value::Null).await;
    assert_eq!(detached["customer_id"], Value::Null);
    assert_eq!(shop.outbox("customer.deleted").await[0].1, json!({"customer_id": ada["customer_id"]}));
    assert_eq!(shop.rows("SELECT id FROM customer_sessions WHERE store_id = $1").await.len(), 1);
}

#[tokio::test]
async fn customer_has_orders_blocks_delete() {
    let shop = Shop::new().await;
    let ada = shop.register("ada@example.com").await;
    let bob = shop.register("bob@example.com").await;
    let order = shop.place(Some(&ada), "USD").await;
    shop.place(Some(&bob), "USD").await;
    let id = ada["customer_id"].as_str().unwrap();
    let (status, out) = shop.staff("DELETE", &format!("/customers/{id}"), Value::Null).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("customer_has_orders")));
    assert_eq!(shop.me(&ada, "GET", "/customers/me", Value::Null).await.0, 200);

    let orders = shop.admin("GET", &format!("/orders?filter[customer_id][eq]={id}"), Value::Null).await;
    assert_eq!(orders["data"].as_array().unwrap().len(), 1);
    assert_eq!(orders["data"][0]["id"], order["id"]);
    assert_eq!(shop.admin("GET", "/orders", Value::Null).await["data"].as_array().unwrap().len(), 2);
    assert_eq!(shop.staff("GET", "/orders?filter[customer_id][eq]=nope", Value::Null).await.0, 422);
}

fn uid(v: &Value) -> Uuid {
    v.as_str().unwrap().parse().unwrap()
}

impl Shop {
    async fn member_cart(&self, session: &Value) -> Uuid {
        let (path, token) = self.cart("USD").await;
        let bearer = format!("Bearer {}", session["access_token"].as_str().unwrap());
        let headers = [("authorization", bearer.as_str()), ("x-ecom-cart-token", token.as_str())];
        let (status, out) = self.store("POST", &format!("{path}/associate"), &headers, json!({})).await;
        assert_eq!(status, 200, "{out}");
        path.trim_start_matches("/carts/").parse().unwrap()
    }

    async fn deletable(&self, id: Uuid) -> Value {
        self.admin("GET", &format!("/customers/{id}"), Value::Null).await["can_be_deleted"].clone()
    }
}

use ecom_kernel::Ports;
use ecom_kernel::ports::dto::{CustomerInfo, NewCustomer, PurchaseView, Requirement, WorkflowError};
use ecom_kernel::ports::{CartPort, CustomerPort};
use std::sync::Arc;

type Workflow<T> = Result<T, WorkflowError>;

/// Changes the customer's email just before the customer lock is taken.
struct EmailChange {
    inner: Arc<dyn CustomerPort>,
}

#[async_trait::async_trait]
impl CustomerPort for EmailChange {
    async fn customer(&self, tx: &Tx, id: Uuid) -> Workflow<CustomerInfo> {
        self.inner.customer(tx, id).await
    }
    async fn find_by_email(&self, tx: &Tx, email: &str) -> Workflow<Option<CustomerInfo>> {
        self.inner.find_by_email(tx, email).await
    }
    async fn register(&self, tx: &mut Tx, input: NewCustomer) -> Workflow<Uuid> {
        self.inner.register(tx, input).await
    }
    async fn lock(&self, tx: &mut Tx, id: Uuid) -> Workflow<CustomerInfo> {
        let patch = ecom_customers::CustomerPatch { email: Some("moved@example.com".into()), ..Default::default() };
        ecom_customers::update(tx, id, patch).await?;
        self.inner.lock(tx, id).await
    }
}

/// Attaches a cart right after the detach pass, as a concurrent associate would.
struct LateAttach {
    inner: Arc<dyn CartPort>,
}

#[async_trait::async_trait]
impl CartPort for LateAttach {
    async fn cart(&self, tx: &Tx, id: Uuid) -> Workflow<PurchaseView> {
        self.inner.cart(tx, id).await
    }
    async fn lock(&self, tx: &mut Tx, id: Uuid) -> Workflow<PurchaseView> {
        self.inner.lock(tx, id).await
    }
    async fn lock_for_edit(&self, tx: &mut Tx, id: Uuid) -> Workflow<PurchaseView> {
        self.inner.lock_for_edit(tx, id).await
    }
    async fn requirements(&self, tx: &Tx, ports: &Ports, purchase: &PurchaseView, completing: bool) -> Workflow<Vec<Requirement>> {
        self.inner.requirements(tx, ports, purchase, completing).await
    }
    async fn complete_after_payment(&self, db: &Db, ports: &Ports, ctx: &TenantContext, id: Uuid) -> Workflow<()> {
        self.inner.complete_after_payment(db, ports, ctx, id).await
    }
    async fn detach_customer(&self, tx: &mut Tx, customer: Uuid) -> Workflow<()> {
        self.inner.detach_customer(tx, customer).await?;
        tx.conn()
            .execute_raw(stmt(tx, "UPDATE carts SET customer_id = (SELECT id FROM customers WHERE store_id = $1) WHERE store_id = $1"))
            .await
            .unwrap();
        Ok(())
    }
    async fn has_customer_carts(&self, tx: &Tx, customer: Uuid) -> Workflow<bool> {
        self.inner.has_customer_carts(tx, customer).await
    }
}

#[tokio::test]
async fn sign_in_racing_an_email_change_is_refused() {
    let shop = Shop::new().await;
    shop.register("ada@example.com").await;
    let racing = EmailChange { inner: shop.state.kernel.ports.customer.clone() };
    let login = customer::login(&shop.state.db, &shop.state.keys, &racing, shop.store_id, "ada@example.com", "correct-horse").await;
    assert_eq!(login.err().unwrap().code, "invalid_credentials");
    assert_eq!(shop.rows("SELECT id FROM customer_sessions WHERE store_id = $1").await.len(), 1);
    assert_eq!(shop.auth("login", json!({"email": "ada@example.com", "password": "correct-horse"})).await.0, 200);
}

#[tokio::test]
async fn customer_lockout_clears_on_reset() {
    let shop = Shop::new().await;
    shop.register("ada@example.com").await;
    let ports = &shop.state.kernel.ports;
    let login = async |password: &str| {
        customer::login(&shop.state.db, &shop.state.keys, &*ports.customer, shop.store_id, "ada@example.com", password).await
    };
    for _ in 0..4 {
        assert!(login("wrong-password").await.is_err());
    }
    assert!(login("correct-horse").await.is_ok());
    for _ in 0..5 {
        assert!(login("wrong-password").await.is_err());
    }
    assert_eq!(login("correct-horse").await.err().unwrap().code, "invalid_credentials");
    let token = shop.reset_token("ada@example.com").await;
    assert_eq!(shop.auth("password_resets/complete", json!({"token": token, "password": "new-password-1"})).await.0, 200);
    assert!(login("new-password-1").await.is_ok());
}

#[tokio::test]
async fn deleted_customer_cannot_be_attached() {
    let shop = Shop::new().await;
    let ada = shop.register("ada@example.com").await;
    let id = uid(&ada["customer_id"]);
    let ports = &shop.state.kernel.ports;
    let (path, _) = shop.cart("USD").await;
    let cart: Uuid = path.trim_start_matches("/carts/").parse().unwrap();

    // A cart attached after the detach pass stops the delete.
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    let mut racing = ports.clone();
    racing.cart = Arc::new(LateAttach { inner: ports.cart.clone() });
    let err = ecom_customers::delete(&mut tx, &racing, id).await.unwrap_err();
    assert_eq!(err.code, "conflict");
    tx.rollback().await.unwrap();

    assert_eq!(shop.staff("DELETE", &format!("/customers/{id}"), Value::Null).await.0, 204);
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    let err = ecom_checkout::associate(&mut tx, ports, cart, id).await.err().unwrap();
    assert_eq!(err.code, "not_found");
    tx.rollback().await.unwrap();
    assert!(shop.rows("SELECT id FROM carts WHERE store_id = $1 AND customer_id IS NOT NULL").await.is_empty());
}

#[tokio::test]
async fn abandoned_checkout_does_not_block_delete() {
    let shop = Shop::new().await;
    let ada = shop.register("ada@example.com").await;
    let id = uid(&ada["customer_id"]);
    let cart = shop.member_cart(&ada).await;
    let path = format!("/customers/{id}");
    assert_eq!(shop.deletable(id).await, true);

    shop.exec("UPDATE carts SET completing_at = now() WHERE store_id = $1").await;
    assert_eq!(shop.deletable(id).await, false);
    assert_eq!(shop.staff("DELETE", &path, Value::Null).await.0, 422);

    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    ecom_orders::create_from_cart(&mut tx, cart).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(shop.deletable(id).await, false);
    let (status, out) = shop.staff("DELETE", &path, Value::Null).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("customer_has_orders")));

    shop.exec("UPDATE carts SET completing_at = '2000-01-01 00:00:00' WHERE store_id = $1").await;
    assert_eq!(shop.deletable(id).await, true);
    assert_eq!(shop.admin("GET", "/customers", Value::Null).await["data"][0]["can_be_deleted"], true);
    assert_eq!(shop.staff("DELETE", &path, Value::Null).await.0, 204);
    assert!(shop.rows("SELECT id FROM orders WHERE store_id = $1").await.is_empty());
    assert_eq!(shop.rows("SELECT id FROM carts WHERE store_id = $1 AND customer_id IS NULL AND completing_at IS NULL").await.len(), 1);

    let bob = shop.register("bob@example.com").await;
    let bob_id = uid(&bob["customer_id"]);
    shop.member_cart(&bob).await;
    shop.exec("UPDATE carts SET completing_at = '2000-01-01 00:00:00' WHERE store_id = $1 AND customer_id IS NOT NULL").await;
    assert_eq!(shop.staff("DELETE", &format!("/customers/{bob_id}"), Value::Null).await.0, 204);
}

#[tokio::test]
async fn can_be_deleted_follows_canceled_orders() {
    let shop = Shop::new().await;
    let created = shop.admin("POST", "/customers", json!({"email": "new@example.com"})).await;
    assert_eq!(created["can_be_deleted"], true);
    let ada = shop.register("ada@example.com").await;
    let id = uid(&ada["customer_id"]);
    let order = shop.place(Some(&ada), "USD").await;
    assert_eq!(shop.deletable(id).await, false);
    shop.admin("POST", &format!("/orders/{}/cancel", order["id"].as_str().unwrap()), json!({})).await;
    let ports = &shop.state.kernel.ports;
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    ports.customer.refresh_metrics(&mut tx, &*ports.order, uid(&order["id"])).await.unwrap();
    tx.commit().await.unwrap();
    let shown = shop.admin("PATCH", &format!("/customers/{id}"), json!({"phone": "1"})).await;
    assert_eq!((&shown["orders_count"], &shown["can_be_deleted"]), (&json!(0), &json!(false)));
    let list = shop.admin("GET", "/customers", Value::Null).await;
    assert_eq!((&list["data"][0]["can_be_deleted"], &list["data"][1]["can_be_deleted"]), (&json!(false), &json!(true)));
    assert_eq!(shop.staff("DELETE", &format!("/customers/{id}"), Value::Null).await.0, 422);
}
