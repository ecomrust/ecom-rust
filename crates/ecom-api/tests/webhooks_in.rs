mod hosted;

use std::collections::BTreeMap;

use ecom_kernel::ports::dto::ProviderRef;
use hosted::{Shop, sign};
use serde_json::{Value, json};
use uuid::Uuid;

const SECRET: &str = "whsec_test_secret";

async fn endpoint(shop: &Shop) -> Uuid {
    let bindings = &shop.state.kernel.ports.provider_binding;
    let provider = ProviderRef { plugin_id: "ecom.payments".into(), provider: "hosted".into() };
    let owner = shop.method.to_string();
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    let secrets = BTreeMap::from([("webhook_secret".to_string(), SECRET.to_string())]);
    bindings.set_secrets(&mut tx, &provider, &owner, &secrets).await.unwrap();
    let id = bindings.ensure_webhook(&mut tx, &provider, &owner).await.unwrap();
    tx.commit().await.unwrap();
    id
}

fn event(id: &str, action: &str, session: &Value, settlement: Value) -> Value {
    json!({"accepted": {"event_id": id, "events": [
        {"session": {"action": action, "session_external_id": session["external_id"], "settlement": settlement}}
    ]}})
}

async fn deliver(shop: &Shop, endpoint: Uuid, body: &Value) -> (u16, Value) {
    let bytes = serde_json::to_vec(body).unwrap();
    let signature = sign(SECRET, &bytes);
    shop.raw("POST", &format!("/webhooks/{endpoint}"), &[("x-signature", &signature)], bytes).await
}

#[tokio::test]
async fn duplicate_event_settles_once() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let body = event("evt_1", "captured", &session, shop.gateway.pay(&session));
    assert_eq!(deliver(&shop, hook, &body).await.0, 200);
    assert_eq!(deliver(&shop, hook, &body).await.0, 200);
    assert_eq!(shop.count("plugin_inbound_webhooks", "status = 'processed'").await, 1);
    assert_eq!(shop.count("payments", "status = 'completed' AND order_id IS NOT NULL").await, 1);
    assert_eq!(shop.count("orders", "status = 'placed'").await, 1);

    // A second event for the same session changes nothing either.
    let again = event("evt_2", "captured", &session, shop.gateway.pay(&session));
    assert_eq!(deliver(&shop, hook, &again).await.0, 200);
    assert_eq!(shop.count("payments", "id IS NOT NULL").await, 1);
    assert_eq!(shop.count("payment_captures", "id IS NOT NULL").await, 1);
}

#[tokio::test]
async fn webhook_before_browser_settles_once() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let body = event("evt_1", "captured", &session, shop.gateway.pay(&session));
    assert_eq!(deliver(&shop, hook, &body).await.0, 200);
    let done = shop.complete(&cart, &session).await;
    assert_eq!(done["status"], "completed");
    assert!(done["order_id"].is_string());
    assert_eq!(shop.gateway.count("complete-session"), 0);
    let order = shop.ok(&cart, "POST", &format!("{}/complete", cart.path()), json!({})).await;
    assert_eq!(order["order"]["id"], done["order_id"]);
    assert_eq!(shop.count("payments", "id IS NOT NULL").await, 1);
}

#[tokio::test]
async fn browser_before_webhook_settles_once() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let settlement = shop.gateway.pay(&session);
    let done = shop.complete(&cart, &session).await;
    assert_eq!(done["status"], "completed");
    assert_eq!(deliver(&shop, hook, &event("evt_1", "captured", &session, settlement)).await.0, 200);
    assert_eq!(shop.count("payments", "id IS NOT NULL").await, 1);
    assert_eq!(shop.count("orders", "status = 'placed'").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_webhooks_and_browser_settle_once() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let settlement = shop.gateway.pay(&session);
    let one = event("evt_1", "captured", &session, settlement.clone());
    let two = event("evt_2", "captured", &session, settlement);
    let (a, b, c, d) = tokio::join!(
        deliver(&shop, hook, &one),
        deliver(&shop, hook, &one),
        deliver(&shop, hook, &two),
        shop.complete(&cart, &session)
    );
    assert_eq!((a.0, b.0, c.0), (200, 200, 200), "{a:?} {b:?} {c:?}");
    assert_eq!(d["status"], "completed");
    assert_eq!(shop.count("plugin_inbound_webhooks", "id IS NOT NULL").await, 2);
    assert_eq!(shop.count("payments", "id IS NOT NULL").await, 1);
    assert_eq!(shop.count("orders", "status = 'placed'").await, 1);
}

#[tokio::test]
async fn unverified_and_unusable_webhooks_change_nothing() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let body = serde_json::to_vec(&event("evt_1", "captured", &session, shop.gateway.pay(&session))).unwrap();
    let path = format!("/webhooks/{hook}");
    let forged = sign("whsec_other", &body);
    let (status, out) = shop.raw("POST", &path, &[("x-signature", &forged)], body.clone()).await;
    assert_eq!((status, &out["error"]["code"]), (401, &json!("bad_signature")));
    assert_eq!(shop.raw("POST", &path, &[], body.clone()).await.0, 401);
    let sent = shop.gateway.last("parse-webhook");
    assert_eq!(sent.payload["body"], json!(body));

    assert_eq!(deliver(&shop, hook, &json!("ignored")).await.0, 200);
    assert_eq!(deliver(&shop, hook, &json!("retry-later")).await.0, 503);
    assert_eq!(shop.count("plugin_inbound_webhooks", "id IS NOT NULL").await, 0);
    assert_eq!(shop.count("payments", "id IS NOT NULL").await, 0);

    let unknown = event("evt_2", "captured", &json!({"external_id": "cs_unknown"}), json!({"status": "completed"}));
    assert_eq!(deliver(&shop, hook, &unknown).await.0, 200);
    assert_eq!(shop.count("plugin_inbound_webhooks", "status = 'ignored'").await, 1);

    let mut call = sent;
    call.provider = "offline".into();
    let refused = shop.state.kernel.plugins.invoke_provider(&shop.ctx(), call).await.unwrap_err();
    assert_eq!(refused.code, "unsupported", "{}", refused.message);

    shop.exec("UPDATE store_plugins SET status = 'disabled' WHERE store_id = $1", &[]).await;
    assert_eq!(deliver(&shop, hook, &json!("ignored")).await.0, 404);
}

#[tokio::test]
async fn failed_and_canceled_events_close_sessions() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let why = json!({"status": "failed", "failure": {"kind": "declined", "message": "Declined"}});
    assert_eq!(deliver(&shop, hook, &event("evt_1", "refused", &session, why.clone())).await.0, 200);
    let read = shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await;
    assert_eq!((&read["status"], &read["failure_kind"]), (&json!("pending"), &json!("declined")));
    assert_eq!(deliver(&shop, hook, &event("evt_2", "failed", &session, why.clone())).await.0, 200);
    assert_eq!(shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await["status"], "failed");
    assert_eq!(deliver(&shop, hook, &event("evt_3", "canceled", &session, why)).await.0, 200);
    assert_eq!(shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await["status"], "canceled");

    // Money taken on a closed session is returned.
    let late = event("evt_4", "authorized", &session, shop.gateway.pay(&session));
    assert_eq!(deliver(&shop, hook, &late).await.0, 200);
    assert_eq!(shop.count("payments", "status = 'void' AND unapplied_at IS NOT NULL AND previous_status = 'pending'").await, 1);
    assert_eq!(shop.count("orders", "id IS NOT NULL").await, 0);
}

#[tokio::test]
async fn modification_events_settle_waiting_changes() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let settlement = shop.gateway.pay(&session);
    assert_eq!(deliver(&shop, hook, &event("evt_1", "captured", &session, settlement.clone())).await.0, 200);
    let refund = Uuid::now_v7();
    shop.exec(
        "INSERT INTO refunds (id, store_id, payment_id, order_id, amount, currency, status, provider_reference, submitted_at, created_at, updated_at) \
         SELECT $2, store_id, id, order_id, amount, currency, 'requested', 're_9', now(), now(), now() FROM payments WHERE store_id = $1",
        &[refund],
    )
    .await;
    let body = json!({"accepted": {"event_id": "evt_2", "events": [{"modification": {
        "action": "refund-succeeded", "reference": "re_9", "payment_reference": settlement["reference"], "provider_data": "{}"
    }}]}});
    assert_eq!(deliver(&shop, hook, &body).await.0, 200);
    assert_eq!(shop.count("refunds", "status = 'completed'").await, 1);
}

#[tokio::test]
async fn webhooks_are_rate_limited() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    for _ in 0..600 {
        let _ = ecom_api::limit_webhook(&shop.state, shop.store_id, hook);
    }
    let mut limited = false;
    for _ in 0..50 {
        if deliver(&shop, hook, &json!("ignored")).await.0 == 429 {
            limited = true;
            break;
        }
    }
    assert!(limited, "known endpoints are limited per endpoint");

    let mut limited = false;
    for _ in 0..800 {
        let (status, _) = shop.raw("POST", "/webhooks/unknown", &[], Vec::new()).await;
        if status == 429 {
            limited = true;
            break;
        }
        assert_eq!(status, 404);
    }
    assert!(limited, "unknown endpoints are limited per client address");
    let mut shared = false;
    for _ in 0..20 {
        shared |= shop.raw("POST", &format!("/webhooks/{}", Uuid::now_v7()), &[], Vec::new()).await.0 == 429;
    }
    assert!(shared);
}

fn modification(id: &str, action: &str, reference: &str, payment: &Value) -> Value {
    json!({"accepted": {"event_id": id, "events": [{"modification": {
        "action": action, "reference": reference, "payment_reference": payment, "provider_data": "{}"
    }}]}})
}

fn uuid(v: &Value) -> Uuid {
    Uuid::parse_str(v.as_str().unwrap()).unwrap()
}

/// Leave a recorded webhook waiting for its checkout, as after a stopped request.
async fn pending_webhook(shop: &Shop, cart: &hosted::Cart, payment: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    shop.exec(
        &format!(
            "INSERT INTO plugin_inbound_webhooks (id, store_id, store_plugin_id, webhook, binding_ref, external_event_id, outcome, status, created_at, updated_at) \
             SELECT $2, store_id, store_plugin_id, webhook, binding_ref, '{id}', \
             '{{\"payments\":[{{\"cart_id\":\"{}\",\"payment_id\":\"{payment}\"}}]}}', 'received', now(), now() \
             FROM plugin_webhook_endpoints WHERE store_id = $1",
            cart.id
        ),
        &[id],
    )
    .await;
    id
}

#[tokio::test]
async fn a_blocked_paid_cart_gets_its_money_back() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let ports = &shop.state.kernel.ports;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    shop.gateway.pay(&session);
    let done = shop.complete(&cart, &session).await;
    let payment = uuid(&done["payment"]["id"]);
    let inbound = pending_webhook(&shop, &cart, payment).await;
    shop.deactivate_products().await;
    ports.payment.handle_webhook(&shop.ctx(), ports, inbound).await.unwrap();
    ports.payment.handle_webhook(&shop.ctx(), ports, inbound).await.unwrap();
    assert_eq!(shop.count("payments", "status = 'void' AND unapplied_at IS NOT NULL AND previous_status = 'completed'").await, 1);
    assert_eq!(shop.count("plugin_inbound_webhooks", "status = 'failed'").await, 1);
    assert_eq!(shop.exec("UPDATE outbox_events SET name = name WHERE store_id = $1 AND name = 'payments.return_unapplied'", &[]).await, 1);

    // A webhook arriving for a blocked cart returns the money at once.
    shop.exec("UPDATE products SET status = 'active' WHERE store_id = $1", &[]).await;
    let next = shop.session(&cart).await;
    shop.deactivate_products().await;
    assert_eq!(deliver(&shop, hook, &event("evt_1", "captured", &next, shop.gateway.pay(&next))).await.0, 200);
    assert_eq!(shop.count("payments", "status = 'void' AND unapplied_at IS NOT NULL").await, 2);
    assert_eq!(shop.count("orders", "id IS NOT NULL").await, 0);
}

#[tokio::test]
async fn a_cart_being_completed_keeps_its_payment() {
    let shop = Shop::new().await;
    let ports = &shop.state.kernel.ports;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    shop.gateway.pay(&session);
    let payment = uuid(&shop.complete(&cart, &session).await["payment"]["id"]);
    let cart_id = Uuid::parse_str(&cart.id).unwrap();
    let payments = ecom_payments::Payments::new(shop.state.db.clone(), shop.state.kernel.plugins.clone());
    // Nothing blocks this cart, so the payment stays.
    assert!(!payments.release_blocked(&shop.ctx(), ports, cart_id, Some(payment)).await.unwrap());

    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    let view = ports.cart.lock(&mut tx, cart_id).await.unwrap();
    let draft = ports.order.create_from_cart(&mut tx, &view).await.unwrap();
    tx.commit().await.unwrap();
    shop.deactivate_products().await;
    assert!(!payments.release_blocked(&shop.ctx(), ports, cart_id, Some(payment)).await.unwrap());
    assert_eq!(shop.exec("UPDATE payments SET status = status WHERE store_id = $1 AND order_id = $2 AND status = 'completed'", &[draft.order_id]).await, 1);
}

#[tokio::test]
async fn a_late_success_does_not_place_another_payment() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let ports = &shop.state.kernel.ports;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let mut settlement = shop.gateway.pay(&session);
    settlement["captured"] = json!(false);
    shop.gateway.paid.lock().unwrap().insert(session["external_id"].as_str().unwrap().into(), settlement.clone());
    let payment = uuid(&shop.complete(&cart, &session).await["payment"]["id"]);
    let delayed = pending_webhook(&shop, &cart, payment).await;
    assert_eq!(deliver(&shop, hook, &event("evt_1", "failed", &session, json!({"status": "failed"}))).await.0, 200);
    assert_eq!(shop.count("payments", "status = 'failed'").await, 1);

    let methods = shop.ok(&cart, "GET", &format!("{}/payment_methods", cart.path()), Value::Null).await;
    let offline = methods["data"].as_array().unwrap().iter().find(|m| m["session_required"] == false).unwrap();
    shop.ok(&cart, "POST", &format!("{}/payments", cart.path()), json!({"payment_method_id": offline["id"]})).await;
    assert_eq!(deliver(&shop, hook, &event("evt_2", "authorized", &session, settlement)).await.0, 200);
    ports.payment.handle_webhook(&shop.ctx(), ports, delayed).await.unwrap();
    assert_eq!(shop.count("orders", "id IS NOT NULL").await, 0);
    assert_eq!(shop.count("payments", "status = 'checkout'").await, 1);
    let cart_id = Uuid::parse_str(&cart.id).unwrap();
    let refused = ports.cart.complete_with_payment(&shop.state.db, ports, &shop.ctx(), cart_id, payment).await.unwrap_err();
    assert_eq!(refused.code, "payment_superseded");
}

#[tokio::test]
async fn a_capture_after_authorization_completes_the_payment() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let settlement = shop.gateway.pay(&session);
    assert_eq!(deliver(&shop, hook, &event("evt_1", "authorized", &session, settlement.clone())).await.0, 200);
    assert_eq!(shop.count("payments", "status = 'pending' AND order_id IS NOT NULL").await, 1);
    assert_eq!(deliver(&shop, hook, &event("evt_2", "captured", &session, settlement.clone())).await.0, 200);
    assert_eq!(deliver(&shop, hook, &event("evt_3", "captured", &session, settlement)).await.0, 200);
    assert_eq!(shop.count("payments", "status = 'completed' AND captured_at IS NOT NULL").await, 1);
    assert_eq!(shop.count("payment_captures", "status = 'completed'").await, 1);
    let read = shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await;
    let order = shop.admin("GET", &format!("/orders/{}", read["order_id"].as_str().unwrap()), Value::Null).await;
    assert_eq!(order["payment_status"], "paid");
}

#[tokio::test]
async fn modification_events_only_settle_their_own_operation() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let settlement = shop.gateway.pay(&session);
    let reference = settlement["reference"].clone();
    assert_eq!(deliver(&shop, hook, &event("evt_1", "authorized", &session, settlement)).await.0, 200);
    let read = shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await;
    let payment = uuid(&read["payment"]["id"]);
    let ports = &shop.state.kernel.ports;

    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    let unsent = ecom_payments::lifecycle::claim_capture(&mut tx, payment, None).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(deliver(&shop, hook, &modification("evt_2", "capture-failed", "ch_old", &reference)).await.0, 200);
    assert_eq!(shop.count("payments", "status = 'processing'").await, 1);

    *shop.gateway.modify.lock().unwrap() = Some(json!({"outcome": "requested", "operation_reference": "ch_mine"}));
    let payments = ecom_payments::Payments::new(shop.state.db.clone(), shop.state.kernel.plugins.clone());
    payments.run(&shop.ctx(), ports, unsent).await.unwrap();
    assert_eq!(deliver(&shop, hook, &modification("evt_3", "capture-failed", "ch_old", &reference)).await.0, 200);
    assert_eq!(shop.count("payments", "status = 'processing'").await, 1);
    assert_eq!(deliver(&shop, hook, &modification("evt_4", "capture-succeeded", "ch_mine", &reference)).await.0, 200);
    assert_eq!(shop.count("payments", "status = 'completed'").await, 1);
    assert_eq!(shop.count("payment_captures", "status = 'completed' AND provider_reference = 'ch_mine'").await, 1);

    shop.exec(
        "INSERT INTO refunds (id, store_id, payment_id, order_id, amount, currency, status, provider_reference, submitted_at, created_at, updated_at) \
         SELECT $2, store_id, id, order_id, amount, currency, 'requested', 're_mine', now(), now(), now() FROM payments WHERE store_id = $1",
        &[Uuid::now_v7()],
    )
    .await;
    assert_eq!(deliver(&shop, hook, &modification("evt_5", "refund-failed", "re_other", &reference)).await.0, 200);
    assert_eq!(shop.count("refunds", "status = 'requested' AND provider_reference = 're_mine'").await, 1);
    shop.exec("UPDATE refunds SET provider_reference = NULL WHERE store_id = $1", &[]).await;
    assert_eq!(deliver(&shop, hook, &modification("evt_6", "refund-failed", "re_new", &reference)).await.0, 200);
    assert_eq!(shop.count("refunds", "status = 'failed' AND provider_reference = 're_new'").await, 1);
}

#[tokio::test]
async fn void_events_finish_a_waiting_void() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let settlement = shop.gateway.pay(&session);
    let reference = settlement["reference"].clone();
    assert_eq!(deliver(&shop, hook, &event("evt_1", "authorized", &session, settlement)).await.0, 200);
    let payment = uuid(&shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await["payment"]["id"]);
    let ports = &shop.state.kernel.ports;
    *shop.gateway.modify.lock().unwrap() = Some(json!({"outcome": "requested"}));
    ports.payment.void(&shop.ctx(), ports, payment).await.unwrap();
    assert_eq!(deliver(&shop, hook, &modification("evt_2", "void-failed", "v_1", &reference)).await.0, 200);
    assert_eq!(shop.count("payments", "status = 'pending'").await, 1);
    ports.payment.void(&shop.ctx(), ports, payment).await.unwrap();
    assert_eq!(deliver(&shop, hook, &modification("evt_3", "void-succeeded", "v_2", &reference)).await.0, 200);
    assert_eq!(shop.count("payments", "status = 'void'").await, 1);
}

#[tokio::test]
async fn unapplied_money_is_followed_until_returned() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let ports = &shop.state.kernel.ports;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let mut settlement = shop.gateway.pay(&session);
    settlement["amount"]["amount"] = json!("20.00");
    let reference = settlement["reference"].clone();
    assert_eq!(deliver(&shop, hook, &event("evt_1", "captured", &session, settlement)).await.0, 200);
    let payment = unapplied(&shop).await;

    *shop.gateway.modify.lock().unwrap() = Some(json!({"outcome": "requested", "operation_reference": "re_back"}));
    ports.payment.return_unapplied(&shop.ctx(), payment).await.unwrap();
    assert_eq!(shop.count("refunds", "status = 'requested'").await, 1);
    assert_eq!(deliver(&shop, hook, &modification("evt_2", "refund-succeeded", "re_back", &reference)).await.0, 200);
    assert_eq!(shop.count("refunds", "status = 'completed'").await, 1);
    assert_eq!(deliver(&shop, hook, &modification("evt_3", "refund-failed", "re_back", &reference)).await.0, 200);
    assert_eq!(shop.count("payments", "needs_review").await, 1);
    assert_eq!(shop.exec("UPDATE outbox_events SET name = name WHERE store_id = $1 AND name = 'payment.review_required'", &[]).await, 1);

    // Money whose return never ran is flagged by the stale-operation job.
    let other = shop.cart().await;
    let second = shop.session(&other).await;
    let mut late = shop.gateway.pay(&second);
    late["amount"]["amount"] = json!("30.00");
    assert_eq!(deliver(&shop, hook, &event("evt_4", "captured", &second, late)).await.0, 200);
    ecom_payments::lifecycle::flag_stale_operations(&shop.state.db, &shop.ctx(), ports).await.unwrap();
    assert_eq!(shop.count("payments", "needs_review").await, 1);
    let tx = shop.state.db.begin_read(&shop.ctx()).await.unwrap();
    let old = if tx.dialect() == ecom_db::Dialect::Postgres { "now() - interval '1 hour'" } else { "datetime('now', '-1 hour')" };
    tx.commit().await.unwrap();
    shop.exec(&format!("UPDATE payments SET unapplied_at = {old} WHERE store_id = $1"), &[]).await;
    ecom_payments::lifecycle::flag_stale_operations(&shop.state.db, &shop.ctx(), ports).await.unwrap();
    ecom_payments::lifecycle::flag_stale_operations(&shop.state.db, &shop.ctx(), ports).await.unwrap();
    assert_eq!(shop.count("payments", "needs_review").await, 2);
    assert_eq!(shop.exec("UPDATE outbox_events SET name = name WHERE store_id = $1 AND name = 'payment.review_required'", &[]).await, 2);
}

async fn unapplied(shop: &Shop) -> Uuid {
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
    let tx = shop.state.db.begin_read(&shop.ctx()).await.unwrap();
    let statement = match tx.dialect() {
        ecom_db::Dialect::Postgres => Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT id FROM payments WHERE store_id = $1::uuid AND unapplied_at IS NOT NULL",
            [tx.store_id().to_string().into()],
        ),
        ecom_db::Dialect::Sqlite => Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "SELECT id FROM payments WHERE store_id = ? AND unapplied_at IS NOT NULL",
            [tx.store_id().as_bytes().to_vec().into()],
        ),
    };
    let id = tx.conn().query_one_raw(statement).await.unwrap().unwrap().try_get("", "id").unwrap();
    tx.commit().await.unwrap();
    id
}

#[tokio::test]
async fn oversized_webhooks_are_refused() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let (status, _) = shop.raw("POST", &format!("/webhooks/{hook}"), &[], vec![b' '; 1024 * 1024 + 1]).await;
    assert_eq!(status, 413);
    assert_eq!(shop.gateway.count("parse-webhook"), 0);
}

fn half_off() -> Value {
    json!([{"kind": "order_discount", "calculator": {"kind": "flat_percent_item_total", "config": {"percent": "50"}}}])
}

const RETURNED: &str = "status = 'void' AND unapplied_at IS NOT NULL";

#[tokio::test]
async fn refused_paid_carts_get_their_money_back() {
    let shop = Shop::new().await;
    endpoint(&shop).await;
    let ports = &shop.state.kernel.ports;
    let promo = shop.admin("POST", "/promotions", json!({"name": "Once", "kind": "automatic", "usage_limit": 1, "actions": half_off()})).await;
    let (first, second, third) = (shop.cart().await, shop.cart().await, shop.cart().await);
    let mut payments = Vec::new();
    for cart in [&first, &second, &third] {
        let session = shop.session(cart).await;
        assert_eq!(session["amount"], "9.00");
        shop.gateway.pay(&session);
        payments.push(uuid(&shop.complete(cart, &session).await["payment"]["id"]));
    }
    shop.ok(&first, "POST", &format!("{}/complete", first.path()), json!({})).await;

    // The webhook path returns the payment of a cart whose promotion ran out.
    let inbound = pending_webhook(&shop, &second, payments[1]).await;
    ports.payment.handle_webhook(&shop.ctx(), ports, inbound).await.unwrap();
    assert_eq!(shop.count("payments", RETURNED).await, 1);
    assert_eq!(shop.count("plugin_inbound_webhooks", "status = 'failed'").await, 1);

    // So does the shopper's own completion.
    let (status, out) = shop.call(&third, "POST", &format!("{}/complete", third.path()), json!({})).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("promotion_limit_reached")), "{out}");
    assert_eq!(shop.count("payments", RETURNED).await, 2);
    let shown = shop.ok(&third, "GET", &third.path(), Value::Null).await;
    assert_eq!(shown["total"], "18.00", "{shown}");

    // An expired promotion returns the payment on both paths.
    shop.admin("PATCH", &format!("/promotions/{}", promo["id"].as_str().unwrap()), json!({"usage_limit": 10})).await;
    let (a, b) = (shop.cart().await, shop.cart().await);
    let mut held = Vec::new();
    for cart in [&a, &b] {
        let session = shop.session(cart).await;
        shop.gateway.pay(&session);
        held.push(uuid(&shop.complete(cart, &session).await["payment"]["id"]));
    }
    shop.exec("UPDATE promotions SET expires_at = starts_at WHERE store_id = $1", &[]).await;
    let inbound = pending_webhook(&shop, &a, held[0]).await;
    ports.payment.handle_webhook(&shop.ctx(), ports, inbound).await.unwrap();
    let (status, out) = shop.call(&b, "POST", &format!("{}/complete", b.path()), json!({})).await;
    assert_eq!((status, &out["error"]["code"]), (422, &json!("coupon_code_unavailable")), "{out}");
    assert_eq!(shop.count("payments", RETURNED).await, 4);

    // A payment that no longer covers the total is returned too.
    let c = shop.cart().await;
    let session = shop.session(&c).await;
    shop.gateway.pay(&session);
    shop.complete(&c, &session).await;
    shop.exec("UPDATE carts SET total = total + 1 WHERE store_id = $1 AND id = $2", &[Uuid::parse_str(&c.id).unwrap()]).await;
    let (status, out) = shop.call(&c, "POST", &format!("{}/complete", c.path()), json!({})).await;
    assert_eq!((status, &out["error"]["code"]), (409, &json!("cart_changed")), "{out}");
    assert_eq!(shop.count("payments", RETURNED).await, 5);

    // A shopper's stale expected total keeps the payment.
    let d = shop.cart().await;
    let session = shop.session(&d).await;
    shop.gateway.pay(&session);
    shop.complete(&d, &session).await;
    let (status, _) = shop.call(&d, "POST", &format!("{}/complete", d.path()), json!({"expected_total": "1.00"})).await;
    assert_eq!(status, 409);
    assert_eq!(shop.count("payments", RETURNED).await, 5);
    assert_eq!(shop.count("orders", "id IS NOT NULL").await, 1);
}

/// Change a line's quantity and commit without recalculating.
async fn edit_quantity(shop: &Shop, cart: &hosted::Cart, quantity: i32) {
    let shown = shop.ok(cart, "GET", &cart.path(), Value::Null).await;
    let line = uuid(&shown["items"][0]["id"]);
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    let edited = ecom_checkout::update_item(&mut tx, &shop.state.kernel.ports, Uuid::parse_str(&cart.id).unwrap(), line, quantity).await.unwrap();
    assert!(edited.totals_stale);
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn sessions_settle_only_on_finished_totals() {
    use std::sync::atomic::Ordering;
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let ports = &shop.state.kernel.ports;
    shop.admin("POST", "/promotions", json!({"name": "Half", "kind": "automatic", "actions": half_off()})).await;

    // Two items at half off cost what one item's provisional total shows.
    let cart = shop.cart().await;
    edit_quantity(&shop, &cart, 2).await;
    let session = shop.session(&cart).await;
    assert_eq!(session["amount"], "18.00");
    edit_quantity(&shop, &cart, 1).await;
    assert_eq!(deliver(&shop, hook, &event("evt_1", "captured", &session, shop.gateway.pay(&session))).await.0, 200);
    assert_eq!(shop.count("orders", "id IS NOT NULL").await, 0);
    assert_eq!(shop.count("payments", RETURNED).await, 1);

    // A coupon applied without recalculating is settled against the discounted total.
    shop.admin("POST", "/promotions", json!({"name": "More", "code": "MORE", "actions": [{"kind": "order_discount", "calculator": {"kind": "flat_percent_item_total", "config": {"percent": "75"}}}]})).await;
    let other = shop.cart().await;
    let session = shop.session(&other).await;
    assert_eq!(session["amount"], "9.00");
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    ecom_checkout::apply_code(&mut tx, ports, Uuid::parse_str(&other.id).unwrap(), "more").await.unwrap();
    tx.commit().await.unwrap();
    shop.gateway.pay(&session);
    assert_eq!(shop.complete(&other, &session).await["status"], "canceled");
    assert_eq!(shop.count("orders", "id IS NOT NULL").await, 0);

    // While the tax provider fails, the webhook stays retryable and no payment is recorded.
    shop.admin("POST", "/tax_rates", json!({"name": "Sales", "rate": "0.1"})).await;
    let third = shop.cart().await;
    let session = shop.session(&third).await;
    assert_eq!(session["amount"], "9.90");
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    ecom_checkout::update(&mut tx, ports, Uuid::parse_str(&third.id).unwrap(), Default::default()).await.unwrap();
    tx.commit().await.unwrap();
    shop.gateway.tax_down.store(true, Ordering::SeqCst);
    let body = event("evt_2", "captured", &session, shop.gateway.pay(&session));
    assert_eq!(deliver(&shop, hook, &body).await.0, 503);
    let (status, out) = shop.call(&third, "POST", &format!("{}/complete", third.session(&session)), json!({})).await;
    assert_eq!(status, 503, "{out}");
    assert_eq!(shop.count("payments", "id IS NOT NULL").await, 2);
    assert_eq!(shop.count("plugin_inbound_webhooks", "external_event_id = 'evt_2'").await, 0);
    shop.gateway.tax_down.store(false, Ordering::SeqCst);
    assert_eq!(deliver(&shop, hook, &body).await.0, 200);
    assert_eq!(shop.count("orders", "status = 'placed'").await, 1);

    // No completion copies owed totals onto a draft.
    let fourth = shop.cart().await;
    let session = shop.session(&fourth).await;
    shop.gateway.pay(&session);
    let payment = uuid(&shop.complete(&fourth, &session).await["payment"]["id"]);
    let id = Uuid::parse_str(&fourth.id).unwrap();
    shop.exec("UPDATE carts SET totals_stale = TRUE WHERE store_id = $1 AND id = $2", &[id]).await;
    let refused = ports.cart.complete_with_payment(&shop.state.db, ports, &shop.ctx(), id, payment).await.unwrap_err();
    assert_eq!(refused.code, "cart_changed");
    assert_eq!(shop.count("orders", "id IS NOT NULL").await, 1);
    assert_eq!(shop.count("payments", RETURNED).await, 3);
}

#[tokio::test]
async fn a_processing_event_extends_the_session() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let body = event("evt_1", "processing", &session, json!({"status": "processing"}));
    assert_eq!(deliver(&shop, hook, &body).await.0, 200);
    assert_eq!(deliver(&shop, hook, &body).await.0, 200);
    let waiting = shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await;
    assert_eq!(waiting["status"], "processing");
    assert!(waiting["expires_at"].as_str().unwrap() > session["expires_at"].as_str().unwrap());
    assert_eq!(shop.count("payments", "id IS NOT NULL").await, 0);

    let paid = event("evt_2", "captured", &session, shop.gateway.pay(&session));
    assert_eq!(deliver(&shop, hook, &paid).await.0, 200);
    // A late processing event leaves the completed session alone.
    let late = event("evt_3", "processing", &session, json!({"status": "processing"}));
    assert_eq!(deliver(&shop, hook, &late).await.0, 200);
    assert_eq!(shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await["status"], "completed");
    assert_eq!(shop.count("orders", "status = 'placed'").await, 1);
}

#[tokio::test]
async fn an_early_refund_event_finds_the_unapplied_refund() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let ports = &shop.state.kernel.ports;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let mut settlement = shop.gateway.pay(&session);
    settlement["amount"]["amount"] = json!("20.00");
    assert_eq!(deliver(&shop, hook, &event("evt_1", "captured", &session, settlement)).await.0, 200);
    let payment = unapplied(&shop).await;

    // Stands in for a refund event settled while the provider is still answering.
    *shop.gateway.during_refund.lock().unwrap() = Some(
        "UPDATE refunds SET status = 'completed', provider_reference = 're_early' WHERE store_id = $1 \
         AND status = 'requested' AND submitted_at IS NOT NULL AND provider_reference IS NULL"
            .into(),
    );
    *shop.gateway.modify.lock().unwrap() = Some(json!({"outcome": "requested", "operation_reference": "re_early"}));
    ports.payment.return_unapplied(&shop.ctx(), payment).await.unwrap();
    assert_eq!(shop.count("refunds", "status = 'completed' AND provider_reference = 're_early'").await, 1);
    assert_eq!(shop.count("refunds", "id IS NOT NULL").await, 1);
}

#[tokio::test]
async fn a_refund_event_settles_an_unconfirmed_unapplied_refund() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let ports = &shop.state.kernel.ports;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    let mut settlement = shop.gateway.pay(&session);
    settlement["amount"]["amount"] = json!("20.00");
    let reference = settlement["reference"].clone();
    assert_eq!(deliver(&shop, hook, &event("evt_1", "captured", &session, settlement)).await.0, 200);
    let payment = unapplied(&shop).await;

    *shop.gateway.fail.lock().unwrap() = Some("ambiguous");
    assert!(ports.payment.return_unapplied(&shop.ctx(), payment).await.is_err());
    *shop.gateway.fail.lock().unwrap() = None;
    assert_eq!(deliver(&shop, hook, &modification("evt_2", "refund-succeeded", "re_1", &reference)).await.0, 200);
    assert_eq!(shop.count("refunds", "status = 'completed'").await, 1);
    assert_eq!(shop.count("payments", "voided_at IS NOT NULL AND NOT needs_review").await, 1);
    ports.payment.return_unapplied(&shop.ctx(), payment).await.unwrap();
    assert_eq!(shop.gateway.count("refund"), 1);
}

#[tokio::test]
async fn a_webhook_for_a_draft_out_of_stock_returns_the_payment() {
    let shop = Shop::new().await;
    endpoint(&shop).await;
    let ports = &shop.state.kernel.ports;
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    shop.gateway.pay(&session);
    let payment = uuid(&shop.complete(&cart, &session).await["payment"]["id"]);
    let inbound = pending_webhook(&shop, &cart, payment).await;
    let cart_id = Uuid::parse_str(&cart.id).unwrap();
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    let view = ports.cart.lock(&mut tx, cart_id).await.unwrap();
    let draft = ports.order.create_from_cart(&mut tx, &view).await.unwrap();
    ports.fulfillment.transfer_owner(&mut tx, cart_id, draft.order_id).await.unwrap();
    ports.payment.sync_owner(&mut tx, draft.order_id).await.unwrap();
    tx.commit().await.unwrap();
    shop.exec("UPDATE stock_levels SET count_on_hand = 0 WHERE store_id = $1", &[]).await;
    ports.payment.handle_webhook(&shop.ctx(), ports, inbound).await.unwrap();
    assert_eq!(shop.count("plugin_inbound_webhooks", "status = 'failed'").await, 1);
    assert_eq!(shop.count("orders", "id IS NOT NULL").await, 0);
    assert_eq!(shop.count("payments", "unapplied_at IS NOT NULL").await, 1);
}

async fn profile(shop: &Shop, kind: &str) -> Value {
    let profiles = shop.admin("GET", "/delivery_profiles", Value::Null).await;
    profiles["data"].as_array().unwrap().iter().find(|p| p["kind"] == kind).unwrap()["id"].clone()
}

/// A digital-only cart ready for payment, and its product.
async fn digital_cart(shop: &Shop) -> (hosted::Cart, Value) {
    let digital = profile(shop, "digital").await;
    let product = shop
        .admin("POST", "/products", json!({"name": "Guide", "price": {"amount": "12", "currency": "USD"}, "delivery_profile_id": digital}))
        .await;
    shop.admin("POST", &format!("/products/{}/activate", product["id"].as_str().unwrap()), json!({})).await;
    let (_, created) = shop.send("POST", "/carts", "", None, json!({})).await;
    let cart = hosted::Cart { id: created["id"].as_str().unwrap().into(), token: created["token"].as_str().unwrap().into() };
    shop.ok(&cart, "POST", &format!("{}/items", cart.path()), json!({"variant_id": product["default_variant_id"], "quantity": 1})).await;
    let shown = shop.ok(&cart, "PATCH", &cart.path(), json!({"email": "buyer@example.com"})).await;
    assert!(shown["delivery_method_id"].is_string(), "{shown}");
    (cart, product)
}

async fn make_physical(shop: &Shop, product: &Value) {
    let shipping = profile(shop, "shipping").await;
    shop.admin("PATCH", &format!("/products/{}", product["id"].as_str().unwrap()), json!({"delivery_profile_id": shipping})).await;
}

async fn auto_jobs(shop: &Shop) -> u64 {
    shop.exec("UPDATE outbox_events SET name = name WHERE store_id = $1 AND name = 'fulfillment.auto_fulfill'", &[]).await
}

#[tokio::test]
async fn gateway_webhooks_pay_for_digital_delivery() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let ports = &shop.state.kernel.ports;
    let (cart, _) = digital_cart(&shop).await;
    let session = shop.session(&cart).await;
    let settlement = shop.gateway.pay(&session);
    assert_eq!(deliver(&shop, hook, &event("evt_1", "authorized", &session, settlement.clone())).await.0, 200);
    let order = uuid(&shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await["order_id"]);
    let tx = shop.state.db.begin_read(&shop.ctx()).await.unwrap();
    assert!(ports.order.state(&tx, order).await.unwrap().funds_held);
    tx.commit().await.unwrap();

    // A capture webhook queues the delivery again while it waits.
    let payment = uuid(&shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await["payment"]["id"]);
    *shop.gateway.modify.lock().unwrap() = Some(json!({"outcome": "requested", "operation_reference": "ch_1"}));
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    let claim = ecom_payments::lifecycle::claim_capture(&mut tx, payment, None).await.unwrap();
    tx.commit().await.unwrap();
    let payments = ecom_payments::Payments::new(shop.state.db.clone(), shop.state.kernel.plugins.clone());
    payments.run(&shop.ctx(), ports, claim).await.unwrap();
    let before = auto_jobs(&shop).await;
    assert_eq!(deliver(&shop, hook, &modification("evt_2", "capture-succeeded", "ch_1", &settlement["reference"])).await.0, 200);
    assert_eq!(shop.count("payments", "status = 'completed'").await, 1);
    assert_eq!(auto_jobs(&shop).await, before + 1);
    ports.fulfillment.auto_fulfill(&shop.ctx(), ports, order).await.unwrap();
    assert_eq!(shop.count("fulfillments", "fulfillment_type = 'digital' AND status = 'fulfilled'").await, 1);
}

#[tokio::test]
async fn digital_delivery_proceeds_during_a_capture() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let ports = &shop.state.kernel.ports;
    let (cart, _) = digital_cart(&shop).await;
    let session = shop.session(&cart).await;
    let settlement = shop.gateway.pay(&session);
    assert_eq!(deliver(&shop, hook, &event("evt_1", "authorized", &session, settlement)).await.0, 200);
    let shown = shop.ok(&cart, "GET", &cart.session(&session), Value::Null).await;
    let order = uuid(&shown["order_id"]);
    let payment = uuid(&shown["payment"]["id"]);
    *shop.gateway.modify.lock().unwrap() = Some(json!({"outcome": "requested", "operation_reference": "ch_1"}));
    let mut tx = shop.state.db.begin(&shop.ctx()).await.unwrap();
    let claim = ecom_payments::lifecycle::claim_capture(&mut tx, payment, None).await.unwrap();
    tx.commit().await.unwrap();
    let payments = ecom_payments::Payments::new(shop.state.db.clone(), shop.state.kernel.plugins.clone());
    payments.run(&shop.ctx(), ports, claim).await.unwrap();
    let tx = shop.state.db.begin_read(&shop.ctx()).await.unwrap();
    let state = ports.order.state(&tx, order).await.unwrap();
    tx.commit().await.unwrap();
    assert!(state.unpaid && state.funds_held);
    ports.fulfillment.auto_fulfill(&shop.ctx(), ports, order).await.unwrap();
    assert_eq!(shop.count("fulfillments", "fulfillment_type = 'digital' AND status = 'fulfilled'").await, 1);
}

#[tokio::test]
async fn paid_carts_keep_their_quoted_delivery() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;

    // A digital product made physical while its payment is held stays digital.
    let (cart, product) = digital_cart(&shop).await;
    let session = shop.session(&cart).await;
    shop.gateway.pay(&session);
    shop.complete(&cart, &session).await;
    make_physical(&shop, &product).await;
    let order = shop.ok(&cart, "POST", &format!("{}/complete", cart.path()), json!({})).await["order"].clone();
    assert_eq!(order["fulfillments"].as_array().unwrap().len(), 1);
    assert_eq!(order["fulfillments"][0]["fulfillment_type"], "digital");

    // The same edit before a webhook settles the payment.
    let (cart, product) = digital_cart(&shop).await;
    let session = shop.session(&cart).await;
    make_physical(&shop, &product).await;
    assert_eq!(deliver(&shop, hook, &event("evt_1", "captured", &session, shop.gateway.pay(&session))).await.0, 200);
    assert_eq!(shop.count("fulfillments", "fulfillment_type = 'digital'").await, 2);

    // A shipping method turned into pickup still ships to the quoted address.
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    shop.gateway.pay(&session);
    shop.complete(&cart, &session).await;
    shop.exec("UPDATE delivery_methods SET fulfillment_type = 'pickup' WHERE store_id = $1 AND fulfillment_type = 'shipping'", &[]).await;
    let order = shop.ok(&cart, "POST", &format!("{}/complete", cart.path()), json!({})).await["order"].clone();
    assert_eq!(order["fulfillments"][0]["fulfillment_type"], "shipping");
    assert!(order["shipping_address"].is_object());
    assert_eq!(shop.count("payments", RETURNED).await, 0);
}

#[tokio::test]
async fn paid_carts_without_a_destination_are_refused() {
    let shop = Shop::new().await;
    let hook = endpoint(&shop).await;
    let ports = &shop.state.kernel.ports;

    // A physical line the digital quote never covered still needs an address.
    let (cart, product) = digital_cart(&shop).await;
    let session = shop.session(&cart).await;
    make_physical(&shop, &product).await;
    shop.exec("UPDATE delivery_rates SET metadata = '{\"lines\":[]}' WHERE store_id = $1", &[]).await;
    assert_eq!(deliver(&shop, hook, &event("evt_1", "captured", &session, shop.gateway.pay(&session))).await.0, 200);
    assert_eq!(shop.count("payments", RETURNED).await, 1);

    // A remembered method without a selected rate is not a quote.
    let cart = shop.cart().await;
    let session = shop.session(&cart).await;
    shop.gateway.pay(&session);
    shop.complete(&cart, &session).await;
    shop.exec("UPDATE delivery_rates SET selected = FALSE WHERE store_id = $1", &[]).await;
    shop.exec("UPDATE delivery_methods SET fulfillment_type = 'pickup' WHERE store_id = $1 AND fulfillment_type = 'shipping'", &[]).await;
    let (status, out) = shop.call(&cart, "POST", &format!("{}/complete", cart.path()), json!({})).await;
    assert_eq!(status, 422, "{out}");
    assert_eq!(shop.count("payments", RETURNED).await, 2);

    // A pickup quote without its location is not kept either.
    shop.exec("UPDATE delivery_rates SET fulfillment_type = 'pickup', selected = TRUE WHERE store_id = $1 AND fulfillment_type = 'shipping'", &[]).await;
    let tx = shop.state.db.begin_read(&shop.ctx()).await.unwrap();
    assert!(!ports.fulfillment.keeps_quote(&tx, Uuid::parse_str(&cart.id).unwrap()).await.unwrap());
    tx.commit().await.unwrap();
    assert_eq!(shop.count("orders", "id IS NOT NULL").await, 0);
}
