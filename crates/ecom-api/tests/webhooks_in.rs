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
