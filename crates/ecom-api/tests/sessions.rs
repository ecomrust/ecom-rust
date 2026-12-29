mod hosted;

use std::collections::BTreeMap;

use ecom_kernel::ports::dto::ProviderRef;
use hosted::{RETURN_URL, Shop};
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test]
async fn session_create_replay() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    let methods = shop.ok(&cart, "GET", &format!("{}/payment_methods", cart.path()), Value::Null).await;
    let hosted = methods["data"].as_array().unwrap().iter().find(|m| m["id"] == json!(shop.method)).unwrap();
    assert_eq!((&hosted["session_required"], &hosted["storefront_adapter"]), (&json!(true), &json!("redirect")));
    let (status, refused) = shop.call(&cart, "POST", &format!("{}/payments", cart.path()), json!({"payment_method_id": shop.method})).await;
    assert_eq!((status, &refused["error"]["code"]), (422, &json!("session_required")));

    let first = shop.send("POST", &cart.sessions(), &cart.token, Some("open-1"), shop.input()).await;
    assert_eq!(first.0, 201, "{}", first.1);
    let session = first.1.clone();
    assert_eq!(session["status"], "pending");
    assert_eq!(session["amount"], "18.00");
    assert!(session["client_data"]["redirect_url"].as_str().unwrap().starts_with("https://pay.example/"));
    assert!(session["expires_at"].as_str().unwrap().ends_with('Z'));
    assert!(session.get("provider_data").is_none());
    assert_eq!(shop.send("POST", &cart.sessions(), &cart.token, Some("open-1"), shop.input()).await, first);
    // Without a key the open session of the same amount is reused.
    assert_eq!(shop.session(&cart).await, session);
    assert_eq!(shop.gateway.count("create-session"), 1);
    let created = shop.gateway.last("create-session");
    assert_eq!(created.payload["return_url"], RETURN_URL);
    assert_eq!(created.payload["capture_immediately"], true);
    assert_eq!(created.owner_id, Some(shop.method.to_string()));

    assert_eq!(shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await, session);
    assert_eq!(shop.complete(&cart, &session).await["status"], "pending");

    shop.gateway.pay(&session);
    let path = format!("{}/complete", cart.session(&session));
    let body = json!({"client_data": {"external_id": "cs_forged", "session": "cs_forged"}});
    let done = shop.send("POST", &path, &cart.token, Some("done-1"), body.clone()).await;
    assert_eq!(done.0, 200, "{}", done.1);
    assert_eq!(done.1["status"], "completed");
    assert_eq!(done.1["payment"]["status"], "completed");
    assert_eq!(shop.gateway.last("complete-session").payload["session"]["external_id"], session["external_id"]);
    assert_eq!(shop.send("POST", &path, &cart.token, Some("done-1"), body).await, done);
    assert_eq!(shop.complete(&cart, &session).await, done.1);
    assert_eq!(shop.count("payments", "payment_session_id IS NOT NULL").await, 1);
    assert_eq!(shop.count("payment_captures", "status = 'completed'").await, 1);

    let order = shop.ok(&cart, "POST", &format!("{}/complete", cart.path()), json!({})).await;
    assert_eq!(order["order"]["payment_status"], "paid");
    let after = shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await;
    assert_eq!(after["order_id"], order["order"]["id"]);
}

#[tokio::test]
async fn foreign_return_url_rejected() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    for url in [
        "https://evil.example/back",
        "http://shop.example/back",
        "https://shop.example:8443/back",
        "https://shop.example.evil.example/back",
        "https://user@shop.example/back",
        "https://evil.example\\@shop.example/",
        "//shop.example/back",
        "/back",
        "javascript:alert(1)",
        "",
    ] {
        let input = json!({"payment_method_id": shop.method, "return_url": url});
        let (status, out) = shop.call(&cart, "POST", &cart.sessions(), input).await;
        assert_eq!((status, &out["error"]["code"]), (422, &json!("invalid_return_url")), "{url}");
    }
    assert_eq!(shop.count("payment_sessions", "id IS NOT NULL").await, 0);

    shop.exec(
        "INSERT INTO allowed_origins (id, store_id, origin, created_at, updated_at) VALUES ($2, $1, 'https://other.example', now(), now())",
        &[Uuid::now_v7()],
    )
    .await;
    let input = json!({"payment_method_id": shop.method, "return_url": " HTTPS://Other.Example:443/back "});
    shop.ok(&cart, "POST", &cart.sessions(), input).await;
    assert_eq!(shop.gateway.last("create-session").payload["return_url"], "https://other.example/back");
}

#[tokio::test]
async fn sessions_are_scoped_to_their_cart_and_store() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    let other = shop.cart().await;
    let session = shop.session(&cart).await;
    let path = cart.session(&session);
    for (method, suffix) in [("GET", ""), ("POST", "/complete")] {
        let target = format!("{path}{suffix}");
        assert_eq!(shop.send(method, &target, "", None, Value::Null).await.0, 404);
        assert_eq!(shop.send(method, &target, &other.token, None, Value::Null).await.0, 404);
        let crossed = format!("{}{suffix}", other.session(&session));
        assert_eq!(shop.call(&other, method, &crossed, Value::Null).await.0, 404);
    }
    assert_eq!(shop.send("POST", &cart.sessions(), &other.token, None, shop.input()).await.0, 404);

    let store_b = Uuid::now_v7();
    let mut tx = shop.state.db.begin(&ecom_kernel::TenantContext::new(store_b, "system:test")).await.unwrap();
    let new = ecom_stores::NewStore { id: store_b, name: "Other".into(), country_code: "US".into(), currency: None, locale: None };
    ecom_stores::create_store(&mut tx, new).await.unwrap();
    tx.commit().await.unwrap();
    let key = ecom_identity::create_publishable_key(&shop.state.db, &shop.state.keys, store_b, "b", None, false)
        .await
        .unwrap()
        .plaintext_token;
    let headers = [("x-ecom-api-key", key.as_str()), ("x-ecom-cart-token", cart.token.as_str())];
    let (status, out) = shop.raw("GET", &format!("/store{path}"), &headers, Vec::new()).await;
    assert_eq!(status, 404, "{out}");
    let tx = shop.state.db.begin_read(&ecom_kernel::TenantContext::new(store_b, "test")).await.unwrap();
    let id = |v: &str| Uuid::parse_str(v).unwrap();
    let found = ecom_payments::sessions::get(&tx, id(&cart.id), id(session["id"].as_str().unwrap())).await;
    assert_eq!(found.unwrap_err().code, "not_found");
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn amount_change_replaces_the_session() {
    let shop = Shop::in_country("JP", "JPY").await;
    let cart = shop.cart().await;
    let first = shop.session(&cart).await;
    assert_eq!(first["amount"], "18");
    assert_eq!(shop.gateway.last("create-session").payload["amount"], json!({"amount": "18", "currency": "JPY"}));
    let body = shop.ok(&cart, "GET", &cart.path(), Value::Null).await;
    let item = body["items"][0]["id"].as_str().unwrap();
    shop.ok(&cart, "PATCH", &format!("{}/items/{item}", cart.path()), json!({"quantity": 2})).await;
    let second = shop.session(&cart).await;
    assert_ne!(second["id"], first["id"]);
    assert_eq!(second["amount"], "36");
    assert_eq!(shop.ok(&cart, "GET", &cart.session(&first), Value::Null).await["status"], "expired");
    assert_eq!(shop.exec("UPDATE outbox_events SET name = name WHERE store_id = $1 AND name = 'payments.cancel_sessions'", &[]).await, 1);
    let id = Uuid::parse_str(first["id"].as_str().unwrap()).unwrap();
    shop.state.kernel.ports.payment.cancel_session(&shop.ctx(), id).await.unwrap();
    assert_eq!(shop.gateway.last("cancel-session").payload["external_id"], first["external_id"]);
    let (status, out) = shop.call(&cart, "POST", &format!("{}/complete", cart.session(&first)), json!({})).await;
    assert_eq!((status, &out["error"]["code"]), (409, &json!("session_not_open")));
}

#[tokio::test]
async fn mismatched_settlement_is_returned() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let mut settlement = shop.gateway.pay(&session);
    settlement["amount"]["amount"] = json!("20.00");
    shop.gateway.paid.lock().unwrap().insert(session["external_id"].as_str().unwrap().into(), settlement);
    let done = shop.complete(&cart, &session).await;
    assert_eq!(done["status"], "canceled");
    assert!(done["payment"].is_null());
    assert_eq!(shop.count("payments", "status = 'void' AND unapplied_at IS NOT NULL").await, 1);
    assert_eq!(shop.exec("UPDATE outbox_events SET name = name WHERE store_id = $1 AND name = 'payments.return_unapplied'", &[]).await, 1);

    let tx = shop.state.db.begin_read(&shop.ctx()).await.unwrap();
    let payment = payment_id(&tx).await;
    tx.commit().await.unwrap();
    let ports = &shop.state.kernel.ports;
    ports.payment.return_unapplied(&shop.ctx(), payment).await.unwrap();
    ports.payment.return_unapplied(&shop.ctx(), payment).await.unwrap();
    assert_eq!(shop.gateway.count("refund"), 1);
    assert_eq!(shop.count("refunds", "status = 'completed'").await, 1);
    // The cart stays editable and can open a new session.
    assert_ne!(shop.session(&cart).await["id"], session["id"]);
}

async fn payment_id(tx: &ecom_kernel::Tx) -> Uuid {
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
    let statement = match tx.dialect() {
        ecom_db::Dialect::Postgres => Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT id FROM payments WHERE store_id = $1::uuid",
            [tx.store_id().to_string().into()],
        ),
        ecom_db::Dialect::Sqlite => Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "SELECT id FROM payments WHERE store_id = ?",
            [tx.store_id().as_bytes().to_vec().into()],
        ),
    };
    tx.conn().query_one_raw(statement).await.unwrap().unwrap().try_get("", "id").unwrap()
}

#[tokio::test]
async fn provider_failures_leave_a_usable_state() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    let methods = shop.ok(&cart, "GET", &format!("{}/payment_methods", cart.path()), Value::Null).await;
    let offline = methods["data"].as_array().unwrap().iter().find(|m| m["session_required"] == false).unwrap();
    let (status, out) = shop
        .call(&cart, "POST", &cart.sessions(), json!({"payment_method_id": offline["id"], "return_url": RETURN_URL}))
        .await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("sessions_unsupported")));

    *shop.gateway.fail.lock().unwrap() = Some("unavailable");
    assert_eq!(shop.call(&cart, "POST", &cart.sessions(), shop.input()).await.0, 503);
    let key = shop.gateway.last("create-session").idempotency_key;
    *shop.gateway.fail.lock().unwrap() = None;
    let session = shop.session(&cart).await;
    assert_eq!(shop.gateway.last("create-session").idempotency_key, key);

    *shop.gateway.fail.lock().unwrap() = Some("unavailable");
    assert_eq!(shop.call(&cart, "POST", &format!("{}/complete", cart.session(&session)), json!({})).await.0, 503);
    assert_eq!(shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await["status"], "pending");
    *shop.gateway.fail.lock().unwrap() = Some("refused");
    let failed = shop.complete(&cart, &session).await;
    assert_eq!((&failed["status"], &failed["failure_kind"]), (&json!("failed"), &json!("processing_error")));
    *shop.gateway.fail.lock().unwrap() = None;

    // Paying offline closes the open hosted session.
    let again = shop.session(&cart).await;
    shop.ok(&cart, "POST", &format!("{}/payments", cart.path()), json!({"payment_method_id": offline["id"]})).await;
    shop.ok(&cart, "POST", &format!("{}/complete", cart.path()), json!({})).await;
    assert_eq!(shop.ok(&cart, "GET", &cart.session(&again), Value::Null).await["status"], "canceled");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_session_calls_settle_once() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    *shop.gateway.delay.lock().unwrap() = 100;
    let (a, b) = tokio::join!(shop.session(&cart), shop.session(&cart));
    assert_eq!(a["id"], b["id"]);
    assert_eq!(a["external_id"], b["external_id"]);
    shop.gateway.pay(&a);
    let (x, y) = tokio::join!(shop.complete(&cart, &a), shop.complete(&cart, &a));
    assert_eq!((&x["status"], &y["status"]), (&json!("completed"), &json!("completed")));
    assert_eq!(shop.count("payments", "payment_session_id IS NOT NULL").await, 1);
}

#[tokio::test]
async fn provider_secrets_are_sealed_and_masked() {
    let shop = Shop::new().await;
    let bindings = &shop.state.kernel.ports.provider_binding;
    let provider = ProviderRef { plugin_id: "ecom.payments".into(), provider: "hosted".into() };
    let owner = shop.method.to_string();
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    let secrets = BTreeMap::from([("secret_key".to_string(), " sk_test_12345678 ".to_string())]);
    bindings.set_secrets(&mut tx, &provider, &owner, &secrets).await.unwrap();
    bindings.set_secrets(&mut tx, &provider, &owner, &secrets).await.unwrap();
    let masked = bindings.masked_secrets(&tx, &provider, &owner).await.unwrap();
    assert_eq!(masked["secret_key"], "••••5678");
    let endpoint = bindings.ensure_webhook(&mut tx, &provider, &owner).await.unwrap();
    assert_eq!(bindings.ensure_webhook(&mut tx, &provider, &owner).await.unwrap(), endpoint);
    tx.commit().await.unwrap();
    assert_eq!(shop.count("store_plugin_secrets", "id IS NOT NULL").await, 1);
    let ctx = shop.ctx();
    let read = bindings.binding_secret(&ctx, &provider, Some(&owner), "secret_key").await.unwrap();
    assert_eq!(read.as_deref(), Some("sk_test_12345678"));
    assert_eq!(bindings.binding_secret(&ctx, &provider, Some("other"), "secret_key").await.unwrap(), None);
    let store_b = ecom_test_support::seed_two_stores(shop.state.db.pool()).await.unwrap().store_b;
    let other = ecom_kernel::TenantContext::new(store_b, "test");
    assert_eq!(bindings.binding_secret(&other, &provider, Some(&owner), "secret_key").await.unwrap(), None);
}

#[tokio::test]
async fn session_payloads_match_the_provider_contract() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    shop.complete(&cart, &session).await;
    let id = Uuid::parse_str(session["id"].as_str().unwrap()).unwrap();
    shop.exec("UPDATE payment_sessions SET status = 'expired' WHERE store_id = $1", &[]).await;
    shop.state.kernel.ports.payment.cancel_session(&shop.ctx(), id).await.unwrap();
    for operation in ["create-session", "complete-session", "cancel-session"] {
        let mut call = shop.gateway.last(operation);
        call.provider = "offline".into();
        let refused = shop.state.kernel.plugins.invoke_provider(&shop.ctx(), call).await.unwrap_err();
        assert_eq!(refused.code, "unsupported", "{operation}: {}", refused.message);
    }
}

fn code(out: &Value) -> &str {
    out["error"]["code"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn sessions_need_a_cart_that_can_check_out() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    shop.exec("UPDATE carts SET email = NULL WHERE store_id = $1", &[]).await;
    let (status, out) = shop.call(&cart, "POST", &cart.sessions(), shop.input()).await;
    assert_eq!((status, code(&out)), (422, "checkout_incomplete"));
    assert_eq!(shop.gateway.count("create-session"), 0);

    shop.exec("UPDATE carts SET email = 'buyer@example.com' WHERE store_id = $1", &[]).await;
    let session = shop.session(&cart).await;
    shop.gateway.pay(&session);
    shop.deactivate_products().await;
    assert_eq!(shop.complete(&cart, &session).await["status"], "canceled");
    assert_eq!(shop.count("payments", "status = 'void' AND unapplied_at IS NOT NULL").await, 1);

    // A cart blocked after its payment was applied releases that payment when checkout is tried.
    shop.exec("UPDATE products SET status = 'active' WHERE store_id = $1", &[]).await;
    let next = shop.session(&cart).await;
    shop.gateway.pay(&next);
    assert_eq!(shop.complete(&cart, &next).await["status"], "completed");
    shop.deactivate_products().await;
    let (status, out) = shop.call(&cart, "POST", &format!("{}/complete", cart.path()), json!({})).await;
    assert_eq!((status, code(&out)), (422, "checkout_incomplete"));
    assert_eq!(shop.ok(&cart, "GET", &cart.session(&next), Value::Null).await["status"], "canceled");
    assert_eq!(shop.count("payments", "status = 'void' AND unapplied_at IS NOT NULL").await, 2);
}

#[tokio::test]
async fn a_stale_delivery_quote_keeps_the_payment() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    shop.gateway.pay(&session);
    shop.exec("UPDATE carts SET delivery_quote_fingerprint = 'old' WHERE store_id = $1", &[]).await;
    assert_eq!(shop.complete(&cart, &session).await["status"], "completed");
    shop.ok(&cart, "POST", &format!("{}/complete", cart.path()), json!({})).await;
}

#[tokio::test]
async fn provider_outages_free_the_idempotency_key() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    let sessions = cart.sessions();
    let open = || shop.send("POST", &sessions, &cart.token, Some("open"), shop.input());
    *shop.gateway.fail.lock().unwrap() = Some("unavailable");
    assert_eq!(open().await.0, 503);
    *shop.gateway.fail.lock().unwrap() = None;
    let (status, session) = open().await;
    assert_eq!(status, 201, "{session}");

    let path = format!("{}/complete", cart.session(&session));
    let complete = || shop.send("POST", &path, &cart.token, Some("done"), json!({}));
    *shop.gateway.fail.lock().unwrap() = Some("unavailable");
    assert_eq!(complete().await.0, 503);
    *shop.gateway.fail.lock().unwrap() = None;
    shop.gateway.pay(&session);
    let (status, done) = complete().await;
    assert_eq!((status, &done["status"]), (200, &json!("completed")));

    // A refusal stays final under its key.
    let other = shop.cart().await;
    let others = other.sessions();
    let refuse = || shop.send("POST", &others, &other.token, Some("refused"), shop.input());
    *shop.gateway.fail.lock().unwrap() = Some("refused");
    assert_eq!(refuse().await.0, 422);
    *shop.gateway.fail.lock().unwrap() = None;
    assert_eq!(refuse().await.0, 422);
}

#[tokio::test]
async fn processing_sessions_outlive_the_checkout_expiry() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    let soon = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 3_600_000;
    *shop.gateway.expires_at.lock().unwrap() = Some(soon);
    let session = shop.session(&cart).await;
    let expires = session["expires_at"].as_str().unwrap().to_string();

    let external = session["external_id"].as_str().unwrap().to_string();
    shop.gateway.paid.lock().unwrap().insert(external, json!({"status": "processing"}));
    let waiting = shop.complete(&cart, &session).await;
    assert_eq!(waiting["status"], "processing");
    assert!(waiting["expires_at"].as_str().unwrap() > expires.as_str());
    assert_eq!(ecom_payments::sessions::expire_sessions(&shop.state.db, &shop.ctx()).await.unwrap(), 0);
    shop.gateway.pay(&session);
    assert_eq!(shop.complete(&cart, &session).await["status"], "completed");
}

#[tokio::test]
async fn provider_expiry_is_stored() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let at = (now + 7_200) * 1000;
    *shop.gateway.expires_at.lock().unwrap() = Some(at);
    let session = shop.session(&cart).await;
    let tx = shop.state.db.begin_read(&shop.ctx()).await.unwrap();
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => format!("SELECT count(*)::bigint AS n FROM payment_sessions WHERE store_id = '{}' AND expires_at = to_timestamp({})", shop.store_id, at / 1000),
        ecom_db::Dialect::Sqlite => format!("SELECT count(*) AS n FROM payment_sessions WHERE store_id = x'{}' AND expires_at = datetime({}, 'unixepoch')", shop.store_id.simple(), at / 1000),
    };
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
    let backend = if tx.dialect() == ecom_db::Dialect::Postgres { DatabaseBackend::Postgres } else { DatabaseBackend::Sqlite };
    let row = tx.conn().query_one_raw(Statement::from_string(backend, sql)).await.unwrap().unwrap();
    assert_eq!(row.try_get::<i64>("", "n").unwrap(), 1);
    tx.commit().await.unwrap();
    assert!(session["expires_at"].is_string());
}

#[tokio::test]
async fn a_paid_replaced_session_is_returned_on_completion() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    let first = shop.session(&cart).await;
    shop.gateway.pay(&first);
    let body = shop.ok(&cart, "GET", &cart.path(), Value::Null).await;
    let item = body["items"][0]["id"].as_str().unwrap();
    shop.ok(&cart, "PATCH", &format!("{}/items/{item}", cart.path()), json!({"quantity": 2})).await;
    shop.session(&cart).await;
    assert_eq!(shop.complete(&cart, &first).await["status"], "canceled");
    assert_eq!(shop.count("payments", "status = 'void' AND unapplied_at IS NOT NULL").await, 1);
    let (status, out) = shop.call(&cart, "POST", &format!("{}/complete", cart.session(&first)), json!({})).await;
    assert_eq!((status, code(&out)), (409, "session_not_open"));
}

#[tokio::test]
async fn a_cart_edit_during_completion_returns_the_money() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    shop.gateway.pay(&session);
    *shop.gateway.during.lock().unwrap() = Some("UPDATE carts SET total = total + total WHERE store_id = $1".into());
    assert_eq!(shop.complete(&cart, &session).await["status"], "canceled");
    assert_eq!(shop.count("payments", "status = 'void' AND unapplied_at IS NOT NULL").await, 1);
}

#[tokio::test]
async fn plain_payments_need_a_known_provider_unless_free() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    shop.exec("UPDATE payment_methods SET position = -1 WHERE store_id = $1 AND id = $2", &[shop.method]).await;
    let path = format!("{}/payments", cart.path());
    assert_eq!(code(&shop.call(&cart, "POST", &path, json!({})).await.1), "session_required");
    shop.exec("UPDATE payment_methods SET provider = 'missing:gateway' WHERE store_id = $1 AND id = $2", &[shop.method]).await;
    let (status, out) = shop.call(&cart, "POST", &path, json!({})).await;
    assert_eq!((status, code(&out)), (503, "provider_unavailable"));
    assert_eq!(shop.count("payments", "id IS NOT NULL").await, 0);

    shop.exec(&format!("UPDATE payment_methods SET provider = '{}' WHERE store_id = $1 AND id = $2", hosted::GATEWAY), &[shop.method]).await;
    shop.exec("UPDATE carts SET total = 0, item_total = 0 WHERE store_id = $1", &[]).await;
    shop.exec("UPDATE line_items SET price = 0 WHERE store_id = $1", &[]).await;
    let (status, out) = shop.call(&cart, "POST", &path, json!({})).await;
    assert_eq!((status, &out["status"]), (200, &json!("not_required")), "{out}");
}

#[tokio::test]
async fn storefront_url_must_be_a_web_address() {
    let shop = Shop::new().await;
    let bearer = format!("Bearer {}", shop.staff);
    let store = shop.store_id.to_string();
    let headers = [("authorization", bearer.as_str()), ("x-ecom-store-id", store.as_str())];
    let patch = |body: Value| shop.raw("PATCH", "/admin/store", &headers, serde_json::to_vec(&body).unwrap());
    let version = shop.admin("GET", "/store", Value::Null).await["lock_version"].clone();
    for bad in ["shop.example", "ftp://shop.example", "https://user@shop.example", "https://shop example"] {
        let (status, out) = patch(json!({"storefront_url": bad, "lock_version": version})).await;
        assert_eq!(status, 422, "{bad}: {out}");
        assert!(out["error"]["fields"]["storefront_url"].is_array(), "{out}");
    }
    let saved = shop.admin("PATCH", "/store", json!({"storefront_url": "HTTPS://Shop.Example:443/", "lock_version": version})).await;
    assert_eq!(saved["storefront_url"], "https://shop.example");

    shop.exec(r#"UPDATE stores SET settings = '{"storefront_url":"legacy.example"}' WHERE id = $1"#, &[]).await;
    let legacy = shop.admin("GET", "/store", Value::Null).await;
    assert_eq!(legacy["storefront_url"], "legacy.example");
    let kept = shop.admin("PATCH", "/store", json!({"name": "Renamed", "lock_version": legacy["lock_version"]})).await;
    assert_eq!(kept["storefront_url"], "legacy.example");
    let resent = shop.admin("PATCH", "/store", json!({"storefront_url": "legacy.example", "lock_version": kept["lock_version"]})).await;
    assert_eq!(resent["storefront_url"], "legacy.example");
}

#[tokio::test]
async fn discounted_and_taxed_carts_complete_through_a_session() {
    let shop = Shop::new().await;
    let ports = &shop.state.kernel.ports;
    let payments = ecom_payments::Payments::new(shop.state.db.clone(), shop.state.kernel.plugins.clone());
    let cart = shop.cart().await;
    let cart_id = Uuid::parse_str(&cart.id).unwrap();
    let off = |percent: &str| json!([{"kind": "order_discount", "calculator": {"kind": "flat_percent_item_total", "config": {"percent": percent}}}]);
    let promo = shop.admin("POST", "/promotions", json!({"name": "Half", "kind": "automatic", "actions": off("50")})).await;
    let rate = shop.admin("POST", "/tax_rates", json!({"name": "Sales", "rate": "0.1"})).await;

    // Opening the session prices the cart with the settings added since.
    let session = shop.session(&cart).await;
    assert_eq!(session["amount"], "9.90", "{session}");

    // A settlement during a pending recalculation sees the finished total.
    shop.exec("UPDATE carts SET totals_stale = TRUE WHERE store_id = $1", &[]).await;
    shop.gateway.pay(&session);
    let done = shop.complete(&cart, &session).await;
    assert_eq!(done["status"], "completed", "{done}");
    let payment = Uuid::parse_str(done["payment"]["id"].as_str().unwrap()).unwrap();
    assert!(!payments.release_blocked(&shop.ctx(), ports, cart_id, Some(payment)).await.unwrap());

    shop.admin("PATCH", &format!("/promotions/{}", promo["id"].as_str().unwrap()), json!({"actions": off("10")})).await;
    shop.admin("DELETE", &format!("/tax_rates/{}", rate["id"].as_str().unwrap()), Value::Null).await;
    ports.cart.complete_with_payment(&shop.state.db, ports, &shop.ctx(), cart_id, payment).await.unwrap();

    let paid = shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await;
    let order = shop.admin("GET", &format!("/orders/{}", paid["order_id"].as_str().unwrap()), Value::Null).await;
    assert_eq!(order["status"], "placed", "{order}");
    assert_eq!(order["payment_status"], "paid");
    assert_eq!((&order["discount_total"], &order["additional_tax_total"], &order["total"]), (&json!("9.00"), &json!("0.90"), &json!("9.90")), "{order}");
    assert_eq!(paid["payment"]["amount"], "9.90");
    assert_eq!(shop.count("promotion_redemptions", "status = 'consumed'").await, 1);

    // A cart that just became free needs no session.
    let free = shop.cart().await;
    shop.admin("PATCH", &format!("/promotions/{}", promo["id"].as_str().unwrap()), json!({"actions": off("100")})).await;
    let (status, out) = shop.call(&free, "POST", &format!("{}/payments", free.path()), json!({"payment_method_id": shop.method})).await;
    assert_eq!((status, &out["status"]), (200, &json!("not_required")), "{out}");
}

#[tokio::test]
async fn a_paid_draft_out_of_stock_returns_its_payment() {
    let shop = Shop::new().await;
    let ports = &shop.state.kernel.ports;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    shop.gateway.pay(&session);
    assert_eq!(shop.complete(&cart, &session).await["status"], "completed");

    let cart_id = Uuid::parse_str(&cart.id).unwrap();
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    let view = ports.cart.lock(&mut tx, cart_id).await.unwrap();
    let draft = ports.order.create_from_cart(&mut tx, &view).await.unwrap();
    ports.fulfillment.transfer_owner(&mut tx, cart_id, draft.order_id).await.unwrap();
    ports.payment.sync_owner(&mut tx, draft.order_id).await.unwrap();
    tx.commit().await.unwrap();
    shop.exec("UPDATE stock_levels SET count_on_hand = 0 WHERE store_id = $1", &[]).await;

    let path = format!("{}/complete", cart.path());
    let (a, b) = tokio::join!(shop.call(&cart, "POST", &path, json!({})), shop.call(&cart, "POST", &path, json!({})));
    assert!(a.0 >= 400 && b.0 >= 400, "{a:?} {b:?}");
    assert_eq!(shop.count("orders", "id IS NOT NULL").await, 0);
    assert_eq!(shop.count("payments", "cart_id IS NOT NULL AND status = 'void' AND unapplied_at IS NOT NULL").await, 1);
    assert_eq!(shop.exec("UPDATE outbox_events SET name = name WHERE store_id = $1 AND name = 'payments.return_unapplied'", &[]).await, 1);
    assert_eq!(shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await["status"], "canceled");
}

#[tokio::test]
async fn delivery_is_refreshed_before_a_free_cart_skips_its_session() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    shop.exec("UPDATE carts SET total = 0, item_total = 0 WHERE store_id = $1", &[]).await;
    shop.exec("UPDATE line_items SET price = 0 WHERE store_id = $1", &[]).await;
    let methods = shop.admin("GET", "/delivery_methods", Value::Null).await;
    let method = methods["data"][0]["id"].as_str().unwrap();
    shop.admin("PATCH", &format!("/delivery_methods/{method}"), json!({"calculator": {"kind": "flat_rate", "amount": "5"}})).await;
    shop.exec("UPDATE carts SET delivery_quote_fingerprint = 'old' WHERE store_id = $1", &[]).await;

    let path = format!("{}/payments", cart.path());
    let (status, out) = shop.call(&cart, "POST", &path, json!({"payment_method_id": shop.method})).await;
    assert_eq!((status, code(&out)), (422, "session_required"), "{out}");
    assert_eq!(shop.count("payments", "id IS NOT NULL").await, 0);
}

#[tokio::test]
async fn a_retired_method_cannot_complete_a_cart() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    let methods = shop.ok(&cart, "GET", &format!("{}/payment_methods", cart.path()), Value::Null).await;
    let offline = methods["data"][0]["id"].as_str().unwrap().to_string();
    let pay = format!("{}/payments", cart.path());
    let complete = format!("{}/complete", cart.path());
    shop.ok(&cart, "POST", &pay, json!({"payment_method_id": offline})).await;

    let path = format!("/payment_methods/{offline}");
    shop.admin("PATCH", &path, json!({"active": false})).await;
    let (status, out) = shop.call(&cart, "POST", &complete, json!({})).await;
    assert_eq!((status, code(&out)), (422, "checkout_incomplete"));
    assert!(out["error"]["details"]["requirements"].to_string().contains("payment_required"), "{out}");
    assert_eq!(shop.call(&cart, "POST", &pay, json!({"payment_method_id": offline})).await.0, 422);

    shop.admin("PATCH", &path, json!({"active": true})).await;
    // Retired after the preflight check, the locked completion still refuses it.
    let ports = &shop.state.kernel.ports;
    let cart_id = Uuid::parse_str(&cart.id).unwrap();
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    let view = ports.cart.lock(&mut tx, cart_id).await.unwrap();
    let draft = ports.order.create_from_cart(&mut tx, &view).await.unwrap();
    ecom_payments::methods::delete(&mut tx, Uuid::parse_str(&offline).unwrap()).await.unwrap();
    assert_eq!(ports.payment.sync_owner(&mut tx, draft.order_id).await.unwrap_err().code, "checkout_incomplete");
    tx.rollback().await.unwrap();

    assert_eq!(shop.staff_call("DELETE", &path, Value::Null).await.0, 204);
    let (status, out) = shop.call(&cart, "POST", &complete, json!({})).await;
    assert_eq!((status, code(&out)), (422, "checkout_incomplete"));
    assert_eq!(shop.count("orders", "id IS NOT NULL").await, 0);
}

#[tokio::test]
async fn a_paid_cart_completes_after_every_method_is_turned_off() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    shop.gateway.pay(&session);
    assert_eq!(shop.complete(&cart, &session).await["status"], "completed");
    shop.exec("UPDATE payment_methods SET active = FALSE WHERE store_id = $1", &[]).await;
    shop.ok(&cart, "POST", &format!("{}/complete", cart.path()), json!({})).await;
    assert_eq!(shop.count("orders", "status = 'placed'").await, 1);
    assert_eq!(shop.count("payments", "status = 'completed' AND unapplied_at IS NULL").await, 1);
}

#[tokio::test]
async fn a_method_enabled_during_a_payment_request_is_not_used() {
    let shop = Shop::new().await;
    let cart = shop.cart().await;
    shop.exec("UPDATE payment_methods SET active = FALSE WHERE store_id = $1", &[]).await;
    shop.exec("UPDATE carts SET delivery_quote_fingerprint = 'old' WHERE store_id = $1", &[]).await;
    *shop.gateway.during_quote.lock().unwrap() =
        Some(format!("UPDATE payment_methods SET active = TRUE WHERE store_id = $1 AND provider = '{}'", hosted::GATEWAY));
    let (status, out) = shop.call(&cart, "POST", &format!("{}/payments", cart.path()), json!({})).await;
    assert!(shop.gateway.during_quote.lock().unwrap().is_none(), "delivery was quoted");
    assert_eq!(status, 422, "{out}");
    assert_eq!(shop.count("payments", "id IS NOT NULL").await, 0);
}
