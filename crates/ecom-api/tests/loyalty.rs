use ecom_api::{AppState, build_router};
use ecom_db::Dialect;
use ecom_identity::{AuthKeys, SetupInput, consume_setup, create_secret_key, issue_setup_token};
use ecom_kernel::{Db, TenantContext, Tx};
use ecom_test_support::TestDb;
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, DatabaseBackend, QueryResult, Statement};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    state: AppState,
    store_id: Uuid,
    staff: String,
    publishable: String,
    app: axum::Router,
    files: std::path::PathBuf,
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

fn id(v: &Value) -> String {
    v["id"].as_str().expect("id").to_string()
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or_default()
}

fn rows(v: &Value) -> &Vec<Value> {
    v["data"].as_array().expect("data")
}

impl Shop {
    async fn new(country: &str) -> Self {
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
                store_name: "Loyalty".into(),
                country_code: country.into(),
            },
        )
        .await
        .unwrap();
        let plugins = ecom_test_support::fixture_plugins(&db).await;
        let files = std::env::temp_dir().join(format!("ecom-loyalty-{}", setup.store_id));
        let state = AppState::commerce_with_plugins(db, keys, files.clone(), plugins);
        Self {
            _db: test,
            app: build_router(state.clone()),
            state,
            store_id: setup.store_id,
            staff: setup.access_token,
            publishable: setup.publishable_key,
            files,
        }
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

    async fn key(&self, store: Uuid, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        let key = create_secret_key(&self.state.db, &self.state.keys, store, "test", &scopes).await.unwrap();
        format!("Bearer {}", key.plaintext_token)
    }

    async fn keyed(&self, bearer: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
        self.raw(method, &format!("/admin{path}"), &[("authorization", bearer)], body).await
    }

    async fn store(&self, method: &str, path: &str, extra: &[(&str, &str)], body: Value) -> (u16, Value) {
        let mut headers = vec![("x-ecom-api-key", self.publishable.as_str())];
        headers.extend_from_slice(extra);
        self.raw(method, &format!("/store{path}"), &headers, body).await
    }

    async fn register(&self, email: &str) -> (String, String) {
        let (status, out) = self.store("POST", "/auth/register", &[], json!({"email": email, "password": "correct-horse"})).await;
        assert_eq!(status, 201, "{out}");
        (out["customer_id"].as_str().unwrap().into(), format!("Bearer {}", out["access_token"].as_str().unwrap()))
    }

    async fn query(&self, sql: &str) -> Vec<QueryResult> {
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
}

#[tokio::test]
async fn issue_gift_card() {
    let shop = Shop::new("US").await;
    let (customer, _) = shop.register("ada@example.com").await;
    let (status, card) = shop.staff("POST", "/gift_cards", json!({"amount": "25", "code": "  ", "expires_at": "2099-01-31", "customer_id": customer})).await;
    assert_eq!(status, 201, "{card}");
    let generated = card["code"].as_str().unwrap();
    assert_eq!(generated.len(), 16);
    assert!(generated.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!((&card["amount"], &card["amount_remaining"], &card["display_status"]), (&json!("25.00"), &json!("25.00"), &json!("active")));
    assert_eq!(card["customer"]["email"], "ada@example.com");
    assert_eq!(card["expires_at"], "2099-01-31T00:00:00.000Z");
    assert_eq!(card["can_be_deleted"], true);

    let events = shop.query("SELECT payload::text AS payload FROM outbox_events WHERE store_id = $1 AND name = 'gift_card.created'").await;
    let payload: Value = serde_json::from_str(&events[0].try_get::<String>("", "payload").unwrap()).unwrap();
    assert_eq!(payload, json!({"gift_card_id": card["id"]}));

    let named = shop.admin("POST", "/gift_cards", json!({"amount": {"amount": "10.50"}, "code": " Holiday-1 "})).await;
    assert_eq!(named["code"], "holiday-1");
    let (status, out) = shop.staff("POST", "/gift_cards", json!({"amount": "5", "code": "HOLIDAY-1"})).await;
    assert_eq!((status, code(&out)), (422, "code_taken"));
    for bad in [json!({"amount": "0"}), json!({"amount": "1.001"}), json!({"amount": "5", "expires_at": "soon"}), json!({"amount": "5", "customer_id": Uuid::now_v7()})] {
        assert_eq!(shop.staff("POST", "/gift_cards", bad.clone()).await.0, 422, "{bad}");
    }
    let (status, out) = shop.staff("POST", "/promotions", json!({"name": "Clash", "code": "holiday-1"})).await;
    assert_eq!((status, code(&out)), (422, "code_taken"));

    let found = shop.admin("GET", "/gift_cards?filter[search][contains]=HOLI", Value::Null).await;
    assert_eq!(rows(&found).len(), 1);
    let page = shop.admin("GET", "/gift_cards?limit=1", Value::Null).await;
    assert_eq!(page["meta"]["has_more"], true);

    let path = format!("/gift_cards/{}", id(&named));
    let updated = shop.admin("PATCH", &path, json!({"amount": "12", "expires_at": null})).await;
    assert_eq!(updated["amount_remaining"], "12.00");
    let canceled = shop.admin("POST", &format!("{path}/cancel"), Value::Null).await;
    assert_eq!(canceled["display_status"], "canceled");
    assert_eq!(shop.admin("POST", &format!("{path}/cancel"), Value::Null).await["status"], "canceled");
    assert_eq!(shop.staff("DELETE", &path, Value::Null).await.0, 204);
    assert_eq!(shop.staff("GET", &path, Value::Null).await.0, 404);

    let used = format!("/gift_cards/{}", id(&card));
    shop.exec("UPDATE gift_cards SET amount_used = amount WHERE store_id = $1").await;
    assert_eq!(shop.admin("GET", &used, Value::Null).await["can_be_deleted"], false);
    assert_eq!(code(&shop.staff("PATCH", &used, json!({"amount": "30"})).await.1), "cannot_change_once_used");
    assert_eq!(code(&shop.staff("POST", &format!("{used}/cancel"), Value::Null).await.1), "cannot_change_once_used");
    assert_eq!(code(&shop.staff("DELETE", &used, Value::Null).await.1), "cannot_destroy_used_gift_card");

    let reader = shop.key(shop.store_id, &["read_gift_cards"]).await;
    assert_eq!(shop.keyed(&reader, "GET", "/gift_cards", Value::Null).await.0, 200);
    assert_eq!(shop.keyed(&reader, "POST", "/gift_cards", json!({"amount": "5"})).await.0, 403);
}

#[tokio::test]
async fn issue_store_credit() {
    let shop = Shop::new("JP").await;
    let (customer, _) = shop.register("ada@example.com").await;
    let path = format!("/customers/{customer}/store_credits");
    let bearer = format!("Bearer {}", shop.staff);
    let store = shop.store_id.to_string();
    let headers = [("authorization", bearer.as_str()), ("x-ecom-store-id", store.as_str()), ("idempotency-key", "credit-1")];
    let body = json!({"amount": "1500", "memo": " Sorry "});
    let (status, credit) = shop.raw("POST", &format!("/admin{path}"), &headers, body.clone()).await;
    assert_eq!(status, 201, "{credit}");
    assert_eq!((&credit["amount"], &credit["amount_remaining"], &credit["currency"]), (&json!("1500"), &json!("1500"), &json!("JPY")));
    assert_eq!((&credit["memo"], &credit["editable"]), (&json!("Sorry"), &json!(true)));
    assert_eq!(credit["customer"]["id"], json!(customer));
    assert_eq!(shop.raw("POST", &format!("/admin{path}"), &headers, body).await.1, credit);
    assert_eq!(rows(&shop.admin("GET", "/store_credits", Value::Null).await).len(), 1);
    assert_eq!(shop.query("SELECT id FROM store_credit_events WHERE store_id = $1 AND action = 'allocation'").await.len(), 1);

    assert_eq!(shop.staff("POST", &path, json!({"amount": "10.5"})).await.0, 422);
    assert_eq!(shop.staff("POST", &format!("/customers/{}/store_credits", Uuid::now_v7()), json!({"amount": "10"})).await.0, 404);

    let one = format!("{path}/{}", id(&credit));
    assert_eq!(shop.staff("DELETE", &format!("/customers/{}/store_credits/{}", Uuid::now_v7(), id(&credit)), Value::Null).await.0, 404);
    assert_eq!(shop.staff("DELETE", &one, Value::Null).await.0, 204);
    assert_eq!(shop.staff("DELETE", &one, Value::Null).await.0, 404);

    let spent = shop.admin("POST", &path, json!({"amount": "800"})).await;
    shop.exec("UPDATE store_credits SET amount_used = amount WHERE store_id = $1").await;
    let (status, out) = shop.staff("DELETE", &format!("{path}/{}", id(&spent)), Value::Null).await;
    assert_eq!((status, code(&out)), (422, "store_credit_in_use"));

    let card = shop.admin("POST", "/gift_cards", json!({"amount": "300", "customer_id": customer})).await;
    assert_eq!(card["amount"], "300");
    assert_eq!(shop.staff("DELETE", &format!("/customers/{customer}"), Value::Null).await.0, 204);
    assert!(shop.query("SELECT id FROM store_credits WHERE store_id = $1").await.is_empty());
    assert!(shop.query("SELECT id FROM store_credit_events WHERE store_id = $1").await.is_empty());
    let detached = shop.admin("GET", &format!("/gift_cards/{}", id(&card)), Value::Null).await;
    assert_eq!((&detached["customer_id"], &detached["status"]), (&Value::Null, &json!("canceled")));
}

#[tokio::test]
async fn other_store_cannot_read_gift_cards() {
    let shop = Shop::new("US").await;
    let card = shop.admin("POST", "/gift_cards", json!({"amount": "20"})).await;
    let (customer, _) = shop.register("ada@example.com").await;
    let credit = shop.admin("POST", &format!("/customers/{customer}/store_credits"), json!({"amount": "5"})).await;
    let other = Uuid::now_v7();
    let mut tx = shop.state.db.begin(&TenantContext::new(other, "system:test")).await.unwrap();
    let new = ecom_stores::NewStore { id: other, name: "Other".into(), country_code: "US".into(), currency: None, locale: None };
    ecom_stores::create_store(&mut tx, new).await.unwrap();
    tx.commit().await.unwrap();
    let foreign = shop.key(other, &["read_gift_cards", "write_gift_cards", "read_store_credits", "write_store_credits"]).await;
    let path = format!("/gift_cards/{}", id(&card));
    for (method, target) in [
        ("GET", path.clone()),
        ("PATCH", path.clone()),
        ("POST", format!("{path}/cancel")),
        ("DELETE", path.clone()),
        ("POST", format!("/customers/{customer}/store_credits")),
        ("DELETE", format!("/customers/{customer}/store_credits/{}", id(&credit))),
    ] {
        let (status, out) = shop.keyed(&foreign, method, &target, json!({"amount": "1"})).await;
        assert_eq!(status, 404, "{method} {target}: {out}");
    }
    for list in ["/gift_cards", "/store_credits"] {
        assert!(rows(&shop.keyed(&foreign, "GET", list, Value::Null).await.1).is_empty());
    }
    assert_eq!(shop.admin("GET", &path, Value::Null).await["amount"], "20.00");
}

#[tokio::test]
async fn customer_balance_reads() {
    let shop = Shop::new("JP").await;
    let (ada, ada_auth) = shop.register("ada@example.com").await;
    let (bob, bob_auth) = shop.register("bob@example.com").await;
    let card = shop.admin("POST", "/gift_cards", json!({"amount": "2000", "customer_id": ada, "expires_at": "2099-12-31"})).await;
    shop.admin("POST", "/gift_cards", json!({"amount": "500"})).await;
    shop.admin("POST", "/gift_cards", json!({"amount": "700", "customer_id": bob})).await;
    let credit = shop.admin("POST", &format!("/customers/{ada}/store_credits"), json!({"amount": "900", "memo": "internal"})).await;
    shop.admin("POST", &format!("/customers/{bob}/store_credits"), json!({"amount": "100"})).await;

    let me = [("authorization", ada_auth.as_str())];
    let (status, cards) = shop.store("GET", "/customers/me/gift_cards", &me, Value::Null).await;
    assert_eq!(status, 200, "{cards}");
    assert_eq!(rows(&cards).len(), 1);
    assert_eq!((&rows(&cards)[0]["code"], &rows(&cards)[0]["amount_remaining"]), (&card["code"], &json!("2000")));
    assert_eq!(rows(&cards)[0]["expires_at"], "2099-12-31T00:00:00.000Z");
    let (status, mine) = shop.store("GET", "/customers/me/store_credits", &me, Value::Null).await;
    assert_eq!(status, 200, "{mine}");
    assert_eq!(rows(&mine).len(), 1);
    assert_eq!((&rows(&mine)[0]["id"], &rows(&mine)[0]["amount_remaining"]), (&credit["id"], &json!("900")));
    assert!(rows(&mine)[0].get("memo").is_none());
    let (_, theirs) = shop.store("GET", "/customers/me/store_credits", &[("authorization", &bob_auth)], Value::Null).await;
    assert_eq!(rows(&theirs)[0]["amount"], "100");
    for path in ["/customers/me/gift_cards", "/customers/me/store_credits"] {
        assert_eq!(shop.store("GET", path, &[], Value::Null).await.0, 401);
    }

    let path = format!("/customers/{ada}/store_credits");
    let reader = shop.key(shop.store_id, &["read_store_credits"]).await;
    let (status, listed) = shop.keyed(&reader, "GET", &path, Value::Null).await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(rows(&listed).len(), 1);
    assert_eq!(rows(&listed)[0]["memo"], "internal");
    let other = shop.key(shop.store_id, &["read_customers"]).await;
    assert_eq!(shop.keyed(&other, "GET", &path, Value::Null).await.0, 403);
    assert_eq!(shop.staff("GET", &format!("/customers/{}/store_credits", Uuid::now_v7()), Value::Null).await.0, 404);

    // Spending a gift card in a zero-decimal currency keeps whole amounts.
    let product = shop.admin("POST", "/products", json!({"name": "Mug", "price": {"amount": "3000", "currency": "JPY"}, "stock": 5})).await;
    shop.admin("POST", &format!("/products/{}/activate", id(&product)), json!({})).await;
    let (_, cart) = shop.store("POST", "/carts", &[], json!({})).await;
    let token = cart["token"].as_str().unwrap();
    let headers = [("x-ecom-cart-token", token), ("authorization", ada_auth.as_str())];
    let at = format!("/carts/{}", id(&cart));
    shop.store("POST", &format!("{at}/items"), &headers, json!({"variant_id": product["default_variant_id"], "quantity": 1})).await;
    assert_eq!(shop.store("POST", &format!("{at}/associate"), &headers, json!({})).await.0, 200);
    let (status, applied) = shop.store("POST", &format!("{at}/discount_codes"), &headers, json!({"code": card["code"]})).await;
    assert_eq!(status, 200, "{applied}");
    assert_eq!((&applied["gift_card_total"], &applied["store_credit_total"], &applied["amount_due"]), (&json!("2000"), &json!("0"), &json!("1000")));
    let (_, cards) = shop.store("GET", "/customers/me/gift_cards", &me, Value::Null).await;
    assert_eq!(rows(&cards)[0]["amount_remaining"], "0");
    let (_, mine) = shop.store("GET", "/customers/me/store_credits", &me, Value::Null).await;
    assert_eq!(rows(&mine).len(), 1);
}
