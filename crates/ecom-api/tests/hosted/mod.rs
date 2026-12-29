//! A shop whose payment method is a scripted hosted gateway.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ecom_api::{AppState, build_router};
use ecom_db::Dialect;
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::ports::dto::ProviderRef;
use ecom_kernel::{CoreServices, Db, PluginHost, PluginInvokeError, PluginSnapshot, Plugins, ProviderCall, ProviderInfo, TenantContext};
use ecom_test_support::TestDb;
use hmac::{Hmac, Mac};
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

pub const GATEWAY: &str = "ecom.payments:hosted";
pub const RETURN_URL: &str = "https://shop.example/us/en/confirm-payment/cart";

/// Answers hosted gateway calls and forwards everything else to the bundled plugins.
pub struct Gateway {
    inner: Arc<Plugins>,
    db: Db,
    services: Mutex<Option<Arc<dyn CoreServices>>>,
    pub calls: Mutex<Vec<ProviderCall>>,
    /// Settlement status by external id; unpaid sessions stay pending.
    pub paid: Mutex<HashMap<String, Value>>,
    pub fail: Mutex<Option<&'static str>>,
    pub delay: Mutex<u64>,
    pub expires_at: Mutex<Option<i64>>,
    /// Answer for capture, void, and refund.
    pub modify: Mutex<Option<Value>>,
    /// SQL run on the store while a completion is in flight.
    pub during: Mutex<Option<String>>,
    pub tax_down: std::sync::atomic::AtomicBool,
    /// SQL run on the store while a refund is in flight.
    pub during_refund: Mutex<Option<String>>,
    /// SQL run on the store while delivery is quoted.
    pub during_quote: Mutex<Option<String>>,
}

pub fn sign(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

#[async_trait::async_trait]
impl PluginHost for Gateway {
    fn snapshot(&self) -> PluginSnapshot {
        self.inner.snapshot()
    }

    fn attach_core_services(&self, services: Arc<dyn CoreServices>) {
        self.inner.attach_core_services(services.clone());
        *self.services.lock().unwrap() = Some(services);
    }

    async fn provider_info(&self, contract: &str, provider: &str) -> Option<ProviderInfo> {
        if provider != GATEWAY {
            return self.inner.provider_info(contract, provider).await;
        }
        Some(ProviderInfo {
            plugin_id: "ecom.payments".into(),
            key: "hosted".into(),
            label: None,
            features: vec!["sessions".into(), "webhooks".into()],
            storefront_adapter: Some("redirect".into()),
            secrets: vec!["webhook_secret".into()],
        })
    }

    async fn providers(&self, contract: &str) -> Vec<ProviderInfo> {
        self.inner.providers(contract).await
    }

    async fn invoke_payment_provider(&self, provider: &str, operation: &str, input: &str) -> Result<String, PluginInvokeError> {
        assert_ne!(provider, GATEWAY, "hosted payments are not authorized directly");
        self.inner.invoke_payment_provider(provider, operation, input).await
    }

    async fn invoke_provider(&self, tenant: &TenantContext, call: ProviderCall) -> Result<Value, PluginInvokeError> {
        if call.contract == "tax" && self.tax_down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(PluginInvokeError::unavailable());
        }
        if call.operation == "estimates" {
            let during = self.during_quote.lock().unwrap().take();
            if let Some(sql) = during {
                let tx = self.db.begin(tenant).await.unwrap();
                tx.conn().execute_raw(statement(&tx, &sql, &[tenant.store_id()])).await.expect(&sql);
                tx.commit().await.unwrap();
            }
        }
        if call.provider != GATEWAY {
            return self.inner.invoke_provider(tenant, call).await;
        }
        self.calls.lock().unwrap().push(call.clone());
        // Opening a write transaction proves the caller holds none.
        let tx = tokio::time::timeout(std::time::Duration::from_secs(5), self.db.begin(tenant))
            .await
            .expect("no transaction is held during the provider call")
            .unwrap();
        let during = match call.operation.as_str() {
            "complete-session" => self.during.lock().unwrap().take(),
            "refund" => self.during_refund.lock().unwrap().take(),
            _ => None,
        };
        if let Some(sql) = during {
            tx.conn().execute_raw(statement(&tx, &sql, &[tenant.store_id()])).await.expect(&sql);
        }
        tx.commit().await.unwrap();
        let delay = *self.delay.lock().unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        if let Some(code) = *self.fail.lock().unwrap() {
            return Err(PluginInvokeError { code, message: "gateway failed".into() });
        }
        let p = &call.payload;
        Ok(match call.operation.as_str() {
            "create-session" => {
                let id = p["session_id"].as_str().unwrap();
                assert_eq!(call.idempotency_key, format!("ecom-{id}-create-session"));
                json!({
                    "external_id": format!("cs_{id}"),
                    "status": "pending",
                    "client_data": json!({"redirect_url": format!("https://pay.example/cs_{id}")}).to_string(),
                    "provider_data": "{\"private\":true}",
                    "expires_at": *self.expires_at.lock().unwrap(),
                })
            }
            "complete-session" => {
                let external = p["session"]["external_id"].as_str().unwrap();
                assert!(p["client_data"].is_string());
                self.paid.lock().unwrap().get(external).cloned().unwrap_or(json!({"status": "pending"}))
            }
            "cancel-session" => json!(true),
            "refund" | "void" | "capture" => self.modify.lock().unwrap().clone().unwrap_or(json!({"outcome": "succeeded", "reference": "re_1", "provider_data": "{}"})),
            "parse-webhook" => {
                let body: Vec<u8> = serde_json::from_value(p["body"].clone()).unwrap();
                let services = self.services.lock().unwrap().clone().unwrap();
                let provider = ProviderRef { plugin_id: "ecom.payments".into(), provider: "hosted".into() };
                let secret = services
                    .binding_secret(tenant, &provider, call.owner_id.as_deref(), "webhook_secret")
                    .await
                    .unwrap()
                    .expect("webhook secret");
                let signature = p["headers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|h| h[0] == "x-signature")
                    .and_then(|h| h[1].as_str());
                if signature != Some(sign(&secret, &body).as_str()) {
                    return Ok(json!("bad-signature"));
                }
                serde_json::from_slice(&body).unwrap()
            }
            other => panic!("unexpected gateway call {other}"),
        })
    }
}

impl Gateway {
    pub fn count(&self, operation: &str) -> usize {
        self.calls.lock().unwrap().iter().filter(|c| c.operation == operation).count()
    }

    pub fn last(&self, operation: &str) -> ProviderCall {
        self.calls.lock().unwrap().iter().rev().find(|c| c.operation == operation).cloned().unwrap()
    }

    pub fn pay(&self, session: &Value) -> Value {
        let external = session["external_id"].as_str().unwrap();
        let settlement = json!({
            "status": "completed",
            "reference": format!("pi_{external}"),
            "captured": true,
            "amount": {"amount": session["amount"], "currency": session["currency"]},
            "capture_reference": format!("ch_{external}"),
            "provider_data": "{}",
        });
        self.paid.lock().unwrap().insert(external.into(), settlement.clone());
        settlement
    }
}

fn statement(tx: &ecom_kernel::Tx, sql: &str, ids: &[Uuid]) -> Statement {
    match tx.dialect() {
        Dialect::Postgres => {
            let mut text = sql.to_string();
            for n in (1..=ids.len()).rev() {
                text = text.replace(&format!("${n}"), &format!("${n}::uuid"));
            }
            let values: Vec<sea_orm::Value> = ids.iter().map(|id| id.to_string().into()).collect();
            Statement::from_sql_and_values(DatabaseBackend::Postgres, text, values)
        }
        Dialect::Sqlite => {
            let text = sql.replace('$', "?").replace("now()", "datetime('now')");
            let values: Vec<sea_orm::Value> = ids.iter().map(|id| id.as_bytes().to_vec().into()).collect();
            Statement::from_sql_and_values(DatabaseBackend::Sqlite, text, values)
        }
    }
}

pub struct Shop {
    pub _db: TestDb,
    pub state: AppState,
    pub store_id: Uuid,
    pub staff: String,
    pub publishable: String,
    pub app: axum::Router,
    pub gateway: Arc<Gateway>,
    pub method: Uuid,
    pub currency: &'static str,
    files: std::path::PathBuf,
}

impl Drop for Shop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.files);
    }
}

pub struct Cart {
    pub id: String,
    pub token: String,
}

impl Cart {
    pub fn path(&self) -> String {
        format!("/carts/{}", self.id)
    }
    pub fn sessions(&self) -> String {
        format!("/carts/{}/payment_sessions", self.id)
    }
    pub fn session(&self, session: &Value) -> String {
        format!("{}/{}", self.sessions(), session["id"].as_str().unwrap())
    }
}

impl Shop {
    pub async fn new() -> Self {
        Self::in_country("US", "USD").await
    }

    pub async fn in_country(country: &str, currency: &'static str) -> Self {
        Self::build(country, currency, None).await
    }

    /// A shop with the Stripe plugin installed against `mock`.
    pub async fn with_stripe(mock: &ecom_test_support::stripe_mock::StripeMock) -> Self {
        Self::build("US", "USD", Some(mock)).await
    }

    async fn build(country: &str, currency: &'static str, mock: Option<&ecom_test_support::stripe_mock::StripeMock>) -> Self {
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
                first_name: "Hosted".into(),
                last_name: "Shop".into(),
                store_name: "Hosted".into(),
                country_code: country.into(),
            },
        )
        .await
        .expect("setup");
        let gateway = Arc::new(Gateway {
            inner: match mock {
                Some(mock) => ecom_test_support::stripe_plugins(&db, mock).await,
                None => ecom_test_support::fixture_plugins(&db).await,
            },
            db: db.clone(),
            services: Mutex::default(),
            calls: Mutex::default(),
            paid: Mutex::default(),
            fail: Mutex::default(),
            delay: Mutex::default(),
            expires_at: Mutex::default(),
            modify: Mutex::default(),
            during: Mutex::default(),
            tax_down: Default::default(),
            during_refund: Mutex::default(),
            during_quote: Mutex::default(),
        });
        let files = std::env::temp_dir().join(format!("ecom-hosted-{}", setup.store_id));
        let plugins = Arc::new(Plugins::new(gateway.clone()));
        let state = AppState::commerce_with_plugins(db, keys, files.clone(), plugins);
        let shop = Self {
            _db: test_db,
            app: build_router(state.clone()),
            state,
            store_id: setup.store_id,
            staff: setup.access_token,
            publishable: setup.publishable_key,
            gateway,
            method: Uuid::now_v7(),
            currency,
            files,
        };
        shop.exec(
            &format!(
                "INSERT INTO payment_methods (id, store_id, name, provider, position, created_at, updated_at) \
                 VALUES ($2, $1, 'Card', '{GATEWAY}', 5, now(), now())"
            ),
            &[shop.method],
        )
        .await;
        let store = shop.admin("GET", "/store", Value::Null).await;
        shop.admin("PATCH", "/store", json!({"storefront_url": "https://shop.example", "lock_version": store["lock_version"]})).await;
        shop
    }

    pub fn ctx(&self) -> TenantContext {
        TenantContext::new(self.store_id, "test")
    }

    /// Runs SQL where `$1` is the store and `$2..` are `ids`.
    pub async fn exec(&self, sql: &str, ids: &[Uuid]) -> u64 {
        let tx = self.state.db.begin(&self.ctx()).await.unwrap();
        let ids: Vec<Uuid> = std::iter::once(self.store_id).chain(ids.iter().copied()).collect();
        let statement = statement(&tx, sql, &ids);
        let done = tx.conn().execute_raw(statement).await.expect(sql).rows_affected();
        tx.commit().await.unwrap();
        done
    }

    pub async fn count(&self, table: &str, filter: &str) -> u64 {
        self.exec(&format!("UPDATE {table} SET updated_at = updated_at WHERE store_id = $1 AND {filter}"), &[]).await
    }

    pub async fn raw(&self, method: &str, path: &str, headers: &[(&str, &str)], body: Vec<u8>) -> (u16, Value) {
        let mut builder = axum::http::Request::builder().method(method).uri(format!("/api/v1{path}"));
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        if !body.is_empty() {
            builder = builder.header("content-type", "application/json");
        }
        let response = self.app.clone().oneshot(builder.body(axum::body::Body::from(body)).unwrap()).await.unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    pub async fn staff_call(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let bearer = format!("Bearer {}", self.staff);
        let store = self.store_id.to_string();
        let bytes = if body.is_null() { Vec::new() } else { serde_json::to_vec(&body).unwrap() };
        self.raw(method, &format!("/admin{path}"), &[("authorization", &bearer), ("x-ecom-store-id", &store)], bytes).await
    }

    pub async fn admin(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, out) = self.staff_call(method, path, body).await;
        assert!(status < 300, "{method} {path}: {status} {out}");
        out
    }

    pub async fn send(&self, method: &str, path: &str, token: &str, key: Option<&str>, body: Value) -> (u16, Value) {
        let mut headers = vec![("x-ecom-api-key", self.publishable.as_str())];
        if !token.is_empty() {
            headers.push(("x-ecom-cart-token", token));
        }
        if let Some(key) = key {
            headers.push(("idempotency-key", key));
        }
        let bytes = if body.is_null() { Vec::new() } else { serde_json::to_vec(&body).unwrap() };
        self.raw(method, &format!("/store{path}"), &headers, bytes).await
    }

    pub async fn call(&self, cart: &Cart, method: &str, path: &str, body: Value) -> (u16, Value) {
        self.send(method, path, &cart.token, None, body).await
    }

    pub async fn ok(&self, cart: &Cart, method: &str, path: &str, body: Value) -> Value {
        let (status, out) = self.call(cart, method, path, body).await;
        assert!(status < 300, "{method} {path}: {status} {out}");
        out
    }

    /// A cart ready for payment.
    pub async fn cart(&self) -> Cart {
        let product = self
            .admin("POST", "/products", json!({"name": "Tote", "stock": 20, "price": {"amount": "18", "currency": self.currency}}))
            .await;
        self.admin("POST", &format!("/products/{}/activate", product["id"].as_str().unwrap()), json!({})).await;
        let (_, created) = self.send("POST", "/carts", "", None, json!({})).await;
        let cart = Cart { id: created["id"].as_str().unwrap().into(), token: created["token"].as_str().unwrap().into() };
        self.ok(&cart, "POST", &format!("{}/items", cart.path()), json!({"variant_id": product["default_variant_id"], "quantity": 1}))
            .await;
        let (_, methods) = self.send("GET", "/delivery_methods", "", None, Value::Null).await;
        let country = if self.currency == "JPY" { "JP" } else { "US" };
        self.ok(
            &cart,
            "PATCH",
            &cart.path(),
            json!({
                "email": "buyer@example.com",
                "delivery_method_id": methods["data"][0]["id"],
                "shipping_address": {"first_name": "Ada", "last_name": "Buyer", "address1": "1 Main", "city": "Austin",
                    "postal_code": "78701", "country_code": country},
            }),
        )
        .await;
        cart
    }

    pub async fn deactivate_products(&self) {
        self.exec("UPDATE products SET status = 'draft' WHERE store_id = $1", &[]).await;
    }

    pub fn input(&self) -> Value {
        json!({"payment_method_id": self.method, "return_url": RETURN_URL})
    }

    pub async fn session(&self, cart: &Cart) -> Value {
        let (status, out) = self.call(cart, "POST", &cart.sessions(), self.input()).await;
        assert_eq!(status, 201, "{out}");
        out
    }

    pub async fn complete(&self, cart: &Cart, session: &Value) -> Value {
        self.ok(cart, "POST", &format!("{}/complete", cart.session(session)), json!({})).await
    }
}
