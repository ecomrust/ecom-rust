use std::sync::Arc;

use base64::Engine;
use ecom_api::{AppState, build_router};
use ecom_db::Dialect;
use ecom_identity::{AuthKeys, SetupInput, consume_setup, issue_setup_token};
use ecom_kernel::ports::dto::{EmailOutcome, EmailRequest, SkipReason};
use ecom_kernel::{Db, Kernel, Plugins, TenantContext, Tx};
use ecom_test_support::{MailSink, TestDb};
use http_body_util::BodyExt;
use sea_orm::{ConnectionTrait, DatabaseBackend, QueryResult, Statement};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Shop {
    _db: TestDb,
    sink: MailSink,
    kernel: Kernel,
    ctx: TenantContext,
    admin: String,
    publishable: String,
    app: axum::Router,
}

async fn shop() -> Shop {
    let test = TestDb::new().await;
    let db = Db::new(test.db().clone());
    let keys = AuthKeys::generate().unwrap();
    let token = issue_setup_token(&db, &keys).await.unwrap();
    let setup = consume_setup(
        &db,
        &keys,
        SetupInput {
            setup_token: token,
            email: "owner@example.com".into(),
            password: "correct-horse".into(),
            first_name: "Mail".into(),
            last_name: "Owner".into(),
            store_name: "Mail Shop".into(),
            country_code: "US".into(),
        },
    )
    .await
    .unwrap();
    let sink = MailSink::new();
    let plugins = ecom_test_support::fixture_plugins_with_mail(&db, sink.path()).await;
    let ports = ecom_app::commerce_ports(db.clone(), plugins.clone());
    let kernel = Kernel::with_ports(db.clone(), plugins, ports);
    let app = build_router(AppState::new(db, keys, kernel.clone()));
    Shop {
        _db: test,
        sink,
        kernel,
        ctx: TenantContext::new(setup.store_id, "test"),
        admin: setup.access_token,
        publishable: setup.publishable_key,
        app,
    }
}

/// SQL where `$1` is the store and `$2` an optional id.
fn stmt(tx: &Tx, sql: &str, id: Option<Uuid>) -> Statement {
    let ids: Vec<Uuid> = std::iter::once(tx.store_id()).chain(id).collect();
    match tx.dialect() {
        Dialect::Postgres => Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            sql.replace("$1", "$1::uuid").replace("$2", "$2::uuid"),
            ids.iter().map(|i| sea_orm::Value::from(i.to_string())).collect::<Vec<_>>(),
        ),
        Dialect::Sqlite => Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            sql.replace('$', "?").replace("now()", "datetime('now')").replace("::text", ""),
            ids.iter().map(|i| sea_orm::Value::from(i.as_bytes().to_vec())).collect::<Vec<_>>(),
        ),
    }
}

fn uuid(row: &QueryResult, col: &str) -> Uuid {
    row.try_get::<Uuid>("", col)
        .unwrap_or_else(|_| Uuid::from_slice(&row.try_get::<Vec<u8>>("", col).unwrap()).unwrap())
}

fn text(row: &QueryResult, col: &str) -> String {
    row.try_get("", col).unwrap()
}

/// The decoded parts of a sink message.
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

impl Shop {
    async fn call(&self, method: &str, path: &str, cart: Option<&str>, body: Option<Value>) -> Value {
        let mut req = axum::http::Request::builder().method(method).uri(format!("/api/v1{path}"));
        if path.starts_with("/admin") {
            req = req
                .header("authorization", format!("Bearer {}", self.admin))
                .header("x-ecom-store-id", self.ctx.store_id().to_string());
        } else {
            req = req.header("x-ecom-api-key", &self.publishable);
            if let Some(token) = cart {
                req = req.header("x-ecom-cart-token", token);
            }
        }
        let bytes = body.map(|b| serde_json::to_vec(&b).unwrap()).unwrap_or_default();
        if !bytes.is_empty() {
            req = req.header("content-type", "application/json");
        }
        let res = self.app.clone().oneshot(req.body(axum::body::Body::from(bytes)).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        assert!(status.is_success(), "{method} {path}: {status} {value}");
        value
    }

    async fn rows(&self, sql: &str, id: Option<Uuid>) -> Vec<QueryResult> {
        let tx = self.kernel.db.begin_read(&self.ctx).await.unwrap();
        let rows = tx.conn().query_all_raw(stmt(&tx, sql, id)).await.unwrap();
        tx.commit().await.unwrap();
        rows
    }

    async fn exec(&self, sql: &str, id: Option<Uuid>) {
        let tx = self.kernel.db.begin(&self.ctx).await.unwrap();
        tx.conn().execute_raw(stmt(&tx, sql, id)).await.unwrap();
        tx.commit().await.unwrap();
    }

    fn jobs(&self) -> ecom_jobs::Jobs {
        ecom_app::job_handlers(&self.kernel, &ecom_app::JobsConfig::default())
    }

    async fn place(&self) -> (Uuid, String) {
        let product = self
            .call("POST", "/admin/products", None, Some(json!({"name": "Mug", "price": {"amount": "18.00", "currency": "USD"}, "stock": 5})))
            .await;
        let pid = product["id"].as_str().unwrap();
        self.call("POST", &format!("/admin/products/{pid}/activate"), None, Some(json!({}))).await;
        let cart = self.call("POST", "/store/carts", None, Some(json!({}))).await;
        let id = cart["id"].as_str().unwrap();
        let token = Some(cart["token"].as_str().unwrap());
        self.call("POST", &format!("/store/carts/{id}/items"), token, Some(json!({"variant_id": product["default_variant_id"], "quantity": 2})))
            .await;
        let methods = self.call("GET", "/store/delivery_methods", None, None).await;
        self.call(
            "PATCH",
            &format!("/store/carts/{id}"),
            token,
            Some(json!({
                "email": "Buyer@Example.com",
                "delivery_method_id": methods["data"][0]["id"],
                "shipping_address": {"first_name": "Ada", "last_name": "B", "address1": "1 Main", "city": "Austin", "postal_code": "78701", "country_code": "US"}
            })),
        )
        .await;
        self.call("POST", &format!("/store/carts/{id}/payments"), token, Some(json!({}))).await;
        let done = self.call("POST", &format!("/store/carts/{id}/complete"), token, Some(json!({}))).await;
        let order = &done["order"];
        (order["id"].as_str().unwrap().parse().unwrap(), order["number"].as_str().unwrap().into())
    }

    async fn events(&self, name: &str) -> Vec<(Uuid, Value)> {
        self.rows(&format!("SELECT id, payload::text AS payload FROM outbox_events WHERE store_id = $1 AND name = '{name}'"), None)
            .await
            .iter()
            .map(|r| (uuid(r, "id"), serde_json::from_str(&text(r, "payload")).unwrap()))
            .collect()
    }

    async fn emails(&self) -> Vec<(String, String)> {
        self.rows("SELECT key, status FROM email_deliveries WHERE store_id = $1 ORDER BY id", None)
            .await
            .iter()
            .map(|r| (text(r, "key"), text(r, "status")))
            .collect()
    }

    /// The same kernel on a host with the production mail policy and no SMTP relay.
    async fn production(&self) -> Kernel {
        let host = ecom_plugin_host::Host::new(self.kernel.db.pool().clone()).unwrap();
        host.reload_installed().await.unwrap();
        let plugins = Arc::new(Plugins::new(Arc::new(host)));
        let ports = ecom_app::commerce_ports(self.kernel.db.clone(), plugins.clone());
        Kernel::with_ports(self.kernel.db.clone(), plugins, ports)
    }
}

fn pair(key: &str, status: &str) -> (String, String) {
    (key.into(), status.into())
}

#[tokio::test]
async fn order_confirm_sent_once() {
    let s = shop().await;
    let (order, number) = s.place().await;
    let events = s.events("order.placed").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].1["order_id"], order.to_string());
    assert_eq!(events[0].1["total"], "36.00");

    s.jobs().run_once().await.unwrap();
    assert_eq!(s.emails().await, [pair("order.confirm", "sent")]);
    let mail = s.sink.messages();
    assert_eq!(mail.len(), 1);
    assert!(mail[0].contains("To: buyer@example.com\r\n"), "{}", mail[0]);
    assert!(mail[0].contains(&format!("Subject: Order {number} confirmed")));
    let body = decoded(&mail[0]);
    assert!(body.contains("2 x Mug - 36.00") && body.contains("Total: 36.00 USD"), "{body}");

    s.jobs().run_once().await.unwrap();
    assert_eq!(s.sink.messages().len(), 1);
}

#[tokio::test]
async fn second_delivery_does_not_resend() {
    let s = shop().await;
    s.place().await;
    s.jobs().run_once().await.unwrap();
    // Replay the event as if the subscriber's completion was never recorded.
    s.exec("DELETE FROM event_deliveries WHERE store_id = $1", None).await;
    s.exec("UPDATE outbox_events SET status = 'pending', available_at = now() WHERE store_id = $1 AND name = 'order.placed'", None).await;
    s.jobs().run_once().await.unwrap();
    assert_eq!(s.sink.messages().len(), 1);
    assert_eq!(s.emails().await, [pair("order.confirm", "sent")]);
}

#[tokio::test]
async fn concurrent_sends_deliver_one_email() {
    let s = shop().await;
    let (order, _) = s.place().await;
    let request = EmailRequest {
        key: "order.confirm".into(),
        subject_type: "order",
        subject_id: order,
        dedupe_key: "race".into(),
        ..Default::default()
    };
    let email = &s.kernel.ports.email;
    let (a, b) = tokio::join!(email.send(&s.ctx, request.clone()), email.send(&s.ctx, request.clone()));
    let sent = [&a, &b].iter().filter(|r| matches!(r, Ok(EmailOutcome::Sent { .. }))).count();
    assert_eq!(sent, 1, "{a:?} {b:?}");
    assert_eq!(email.send(&s.ctx, request).await.unwrap(), EmailOutcome::AlreadySent);
    assert_eq!(s.sink.messages().len(), 1);
}

#[tokio::test]
async fn production_without_smtp_leaves_email_failed_for_retry() {
    let s = shop().await;
    s.place().await;
    let production = s.production().await;
    let jobs = ecom_app::job_handlers(&production, &ecom_app::JobsConfig::default());
    assert!(jobs.run_once().await.is_err());
    assert_eq!(s.emails().await, [pair("order.confirm", "failed")]);
    assert!(s.sink.messages().is_empty());

    s.exec("UPDATE outbox_events SET available_at = now() WHERE store_id = $1", None).await;
    s.jobs().run_once().await.unwrap();
    assert_eq!(s.emails().await, [pair("order.confirm", "sent")]);
    let attempts: i32 = s.rows("SELECT attempts FROM email_deliveries WHERE store_id = $1", None).await[0].try_get("", "attempts").unwrap();
    assert_eq!(attempts, 2);
}

#[tokio::test]
async fn cancel_and_fulfillment_emails_follow_notify_customer() {
    let s = shop().await;
    let (canceled, _) = s.place().await;
    s.call("POST", &format!("/admin/orders/{canceled}/cancel"), None, None).await;
    assert_eq!(s.events("order.canceled").await.len(), 1);
    s.jobs().run_once().await.unwrap();
    assert!(s.emails().await.contains(&pair("order.cancel", "sent")));

    let (order, number) = s.place().await;
    let payments = s.call("GET", &format!("/admin/orders/{order}/payments"), None, None).await;
    let payment = payments["data"][0]["id"].as_str().unwrap().parse().unwrap();
    s.kernel.ports.payment.capture(&s.ctx, &s.kernel.ports, payment, None).await.unwrap();
    let list = s.call("GET", &format!("/admin/orders/{order}/fulfillments"), None, None).await;
    let first = &list["data"][0];
    let line = first["items"][0]["line_item_id"].clone();
    let fid = first["id"].as_str().unwrap();
    s.call(
        "POST",
        &format!("/admin/orders/{order}/fulfillments/{fid}/fulfill"),
        None,
        Some(json!({"items": [{"line_item_id": line, "quantity": 1}], "notify_customer": false})),
    )
    .await;
    let events = s.events("fulfillment.fulfilled").await;
    assert_eq!(events[0].1["notify_customer"], false);
    s.jobs().run_once().await.unwrap();
    assert!(!s.emails().await.iter().any(|(k, _)| k == "fulfillment.fulfilled"));

    let list = s.call("GET", &format!("/admin/orders/{order}/fulfillments"), None, None).await;
    let rest = list["data"].as_array().unwrap().iter().find(|f| f["status"] == "unfulfilled").unwrap();
    let rid = rest["id"].as_str().unwrap();
    s.call("POST", &format!("/admin/orders/{order}/fulfillments/{rid}/fulfill"), None, Some(json!({"tracking_number": "1Z9"}))).await;
    s.jobs().run_once().await.unwrap();
    assert!(s.emails().await.contains(&pair("fulfillment.fulfilled", "sent")));
    let last = s.sink.messages().pop().unwrap();
    assert!(last.contains(&format!("Order {number} is on its way")));
    assert!(decoded(&last).contains("Tracking: 1Z9"));

    let mut tx = s.kernel.db.begin(&s.ctx).await.unwrap();
    tx.emit(ecom_kernel::ports::RETURN_REFUND_COMPLETED, &json!({"order_id": order, "amount": "5"}).to_string()).await.unwrap();
    tx.commit().await.unwrap();
    s.jobs().run_once().await.unwrap();
    assert!(decoded(&s.sink.messages().pop().unwrap()).contains("5.00 USD"));
}

#[tokio::test]
async fn stores_can_turn_customer_email_off() {
    let s = shop().await;
    let (order, _) = s.place().await;
    let store = s.call("GET", "/admin/store", None, None).await;
    s.call("PATCH", "/admin/store", None, Some(json!({"send_customer_emails": false, "lock_version": store["lock_version"]})))
        .await;
    s.jobs().run_once().await.unwrap();
    assert_eq!(s.emails().await, [pair("order.confirm", "skipped")]);
    assert!(s.sink.messages().is_empty());

    let mut secrets = serde_json::Map::new();
    secrets.insert("links".into(), json!([{"name": "Guide", "url": "https://shop.test/d/secret-link"}]));
    let forced = EmailRequest {
        key: "order.digital_links".into(),
        subject_type: "order",
        subject_id: order,
        dedupe_key: "links".into(),
        secrets,
        force: true,
        ..Default::default()
    };
    assert!(matches!(s.kernel.ports.email.send(&s.ctx, forced).await.unwrap(), EmailOutcome::Sent { .. }));
    assert!(decoded(&s.sink.messages()[0]).contains("secret-link"));
    let gone = EmailRequest {
        key: "customer.password_reset".into(),
        subject_type: "customer",
        subject_id: Uuid::now_v7(),
        dedupe_key: "gone".into(),
        force: true,
        ..Default::default()
    };
    assert_eq!(s.kernel.ports.email.send(&s.ctx, gone).await.unwrap(), EmailOutcome::Skipped(SkipReason::SubjectGone));
}

mod webhooks {
    use super::*;
    use ecom_kernel::network::WebhookPolicy;
    use ecom_kernel::permissions::admin_role_permissions;
    use ecom_platform::webhooks::{self, NewEndpoint};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU16, Ordering};

    type Seen = Arc<Mutex<Vec<(axum::http::HeaderMap, Vec<u8>)>>>;

    struct Receiver {
        url: String,
        seen: Seen,
        status: Arc<AtomicU16>,
    }

    async fn receiver() -> Receiver {
        let seen: Seen = Arc::default();
        let status = Arc::new(AtomicU16::new(200));
        let (s, c) = (seen.clone(), status.clone());
        let app = axum::Router::new().route(
            "/hook",
            axum::routing::post(move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                let (s, c) = (s.clone(), c.clone());
                async move {
                    s.lock().unwrap().push((headers, body.to_vec()));
                    let code = axum::http::StatusCode::from_u16(c.load(Ordering::SeqCst)).unwrap();
                    (code, [("location", "http://127.0.0.1:1/")], "ok")
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Receiver { url, seen, status }
    }

    struct Hooks {
        _db: TestDb,
        kernel: Kernel,
        ctx: TenantContext,
        other: TenantContext,
        receiver: Receiver,
        endpoint: Uuid,
        secret: String,
    }

    async fn hooks() -> Hooks {
        let test = TestDb::new().await;
        let stores = ecom_test_support::seed_two_stores(test.db()).await.unwrap();
        let db = Db::new(test.db().clone());
        let plugins = Arc::new(Plugins::new(Arc::new(ecom_kernel::EmptyPluginHost)));
        let ports = ecom_app::commerce_ports(db.clone(), plugins.clone());
        let kernel = Kernel::with_ports(db, plugins, ports);
        let runtime = kernel.ports.webhooks.clone();
        runtime.use_secrets(&ecom_kernel::SecretBox::new(vec![[3; 32]]).unwrap());
        runtime.set_policy(WebhookPolicy { allowed_internal_hosts: vec!["127.0.0.1".into()], ..Default::default() });
        let ctx = TenantContext::new(stores.store_a, "test");
        let receiver = receiver().await;
        let url = webhooks::check_url(&runtime, &receiver.url).await.unwrap();
        let mut tx = kernel.db.begin(&ctx).await.unwrap();
        let input = NewEndpoint { name: Some(" ERP ".into()), url, subscriptions: vec!["order.*".into()], active: true };
        let (endpoint, secret) = webhooks::create(&mut tx, &runtime, &admin_role_permissions(), input).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(endpoint.name.as_deref(), Some("ERP"));
        Hooks {
            _db: test,
            kernel,
            ctx,
            other: TenantContext::new(stores.store_b, "test"),
            receiver,
            endpoint: endpoint.id,
            secret,
        }
    }

    impl Hooks {
        async fn emit(&self, name: &str) -> Uuid {
            let mut tx = self.kernel.db.begin(&self.ctx).await.unwrap();
            let id = tx.emit(name, &json!({"order_id": self.endpoint}).to_string()).await.unwrap();
            tx.commit().await.unwrap();
            id
        }

        async fn run(&self) -> Result<usize, ecom_db::DbError> {
            let tx = self.kernel.db.begin(&self.ctx).await.unwrap();
            tx.conn().execute_raw(stmt(&tx, "UPDATE outbox_events SET available_at = now() WHERE store_id = $1", None)).await.unwrap();
            tx.commit().await.unwrap();
            ecom_app::job_handlers(&self.kernel, &ecom_app::JobsConfig::default()).run_once().await
        }

        async fn deliveries(&self) -> Vec<webhooks::Delivery> {
            let tx = self.kernel.db.begin_read(&self.ctx).await.unwrap();
            let page = webhooks::list_deliveries(&tx, self.endpoint, None, None, 50).await.unwrap();
            tx.commit().await.unwrap();
            page.data
        }
    }

    #[tokio::test]
    async fn webhook_signature_and_retry() {
        let h = hooks().await;
        h.emit("product.created").await;
        h.emit("session.created").await;
        let event = h.emit("order.placed").await;
        h.receiver.status.store(500, Ordering::SeqCst);
        assert!(h.run().await.is_err());
        let d = h.deliveries().await;
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].status.as_str(), d[0].attempts, d[0].response_code), ("retrying", 1, Some(500)));
        assert_eq!(d[0].error_type.as_deref(), Some("http_status"));

        h.receiver.status.store(204, Ordering::SeqCst);
        h.run().await.unwrap();
        let d = h.deliveries().await;
        assert_eq!((d[0].status.as_str(), d[0].attempts), ("succeeded", 2));

        let seen = h.receiver.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        let (headers, body) = &seen[1];
        let header = |k: &str| headers[k].to_str().unwrap().to_string();
        let ts: i64 = header("x-ecom-webhook-timestamp").parse().unwrap();
        assert_eq!(header("x-ecom-webhook-signature"), webhooks::signature(h.secret.as_bytes(), ts, body));
        assert_eq!(header("x-ecom-webhook-id"), event.to_string());
        assert_eq!(header("x-ecom-webhook-event"), "order.placed");
        let payload: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(payload["data"]["order_id"], h.endpoint.to_string());
        assert_eq!(payload["store_id"], h.ctx.store_id().to_string());

        let tx = h.kernel.db.begin_read(&h.other).await.unwrap();
        assert!(webhooks::get_endpoint(&tx, h.endpoint).await.is_err());
        assert!(webhooks::get_delivery(&tx, h.endpoint, d[0].id).await.is_err());
    }

    #[tokio::test]
    async fn webhook_replay_does_not_duplicate_success() {
        let h = hooks().await;
        let event = h.emit("order.updated").await;
        h.run().await.unwrap();
        let runtime = &h.kernel.ports.webhooks;
        webhooks::fan_out(&h.kernel.db, runtime, &h.ctx, event, "order.updated", &json!({})).await.unwrap();
        let d = h.deliveries().await;
        assert_eq!(d.len(), 1);
        webhooks::deliver(&h.kernel.db, runtime, &h.ctx, d[0].id).await.unwrap();
        assert_eq!(h.receiver.seen.lock().unwrap().len(), 1);

        let mut tx = h.kernel.db.begin(&h.ctx).await.unwrap();
        let test = webhooks::send_test(&mut tx, h.endpoint).await.unwrap();
        tx.commit().await.unwrap();
        let (a, b) = tokio::join!(
            webhooks::deliver(&h.kernel.db, runtime, &h.ctx, test.id),
            webhooks::deliver(&h.kernel.db, runtime, &h.ctx, test.id)
        );
        assert!(a.is_ok() || b.is_ok());
        assert_eq!(h.receiver.seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn webhook_failures_end_and_blocked_targets_are_refused() {
        let h = hooks().await;
        let runtime = &h.kernel.ports.webhooks;
        h.receiver.status.store(302, Ordering::SeqCst);
        h.emit("order.updated").await;
        for _ in 0..4 {
            assert!(h.run().await.is_err());
        }
        h.run().await.unwrap();
        let d = h.deliveries().await;
        assert_eq!((d[0].status.as_str(), d[0].attempts), ("failed", 5));
        assert_eq!(h.receiver.seen.lock().unwrap().len(), 5);

        // A stored internal target is refused once the policy no longer allows it.
        let mut tx = h.kernel.db.begin(&h.ctx).await.unwrap();
        let again = webhooks::redeliver(&mut tx, &admin_role_permissions(), h.endpoint, d[0].id).await.unwrap();
        tx.commit().await.unwrap();
        runtime.set_policy(WebhookPolicy::default());
        assert!(webhooks::deliver(&h.kernel.db, runtime, &h.ctx, again.id).await.is_err());
        let d = h.deliveries().await;
        assert_eq!(d[0].error_type.as_deref(), Some("blocked_address"));
        assert_eq!(h.receiver.seen.lock().unwrap().len(), 5);

        let mut tx = h.kernel.db.begin(&h.ctx).await.unwrap();
        webhooks::disable(&mut tx, h.endpoint, None).await.unwrap();
        tx.commit().await.unwrap();
        webhooks::deliver(&h.kernel.db, runtime, &h.ctx, again.id).await.unwrap();
        assert_eq!(h.deliveries().await[0].status, "canceled");
    }

    #[tokio::test]
    async fn repeated_webhook_failures_disable_the_endpoint() {
        let h = hooks().await;
        let runtime = &h.kernel.ports.webhooks;
        h.receiver.status.store(500, Ordering::SeqCst);
        let tx = h.kernel.db.begin(&h.ctx).await.unwrap();
        tx.conn().execute_raw(stmt(&tx, "UPDATE webhook_endpoints SET consecutive_failures = 14 WHERE store_id = $1", None)).await.unwrap();
        tx.commit().await.unwrap();
        h.emit("order.updated").await;
        assert!(h.run().await.is_err());
        let id = h.deliveries().await[0].id;
        for _ in 0..3 {
            assert!(webhooks::deliver(&h.kernel.db, runtime, &h.ctx, id).await.is_err());
        }
        webhooks::deliver(&h.kernel.db, runtime, &h.ctx, id).await.unwrap();
        let tx = h.kernel.db.begin_read(&h.ctx).await.unwrap();
        let e = webhooks::get_endpoint(&tx, h.endpoint).await.unwrap();
        assert_eq!((e.status.as_str(), e.consecutive_failures, e.recent_failure_count), ("disabled", 15, 1));
        assert!(e.last_delivery_at.is_some());
    }
}
