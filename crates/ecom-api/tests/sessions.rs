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
