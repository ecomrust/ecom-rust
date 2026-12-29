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
