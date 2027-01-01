//! Inbound provider webhooks. The provider verifies the raw body; each event settles once.

use ecom_kernel::ports::dto::{ProviderRef, WorkflowError};
use ecom_kernel::ports::{HANDLE_WEBHOOK, Ports};
use ecom_kernel::{Db, ProviderCall, TenantContext, Tx};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::bindings::{WEBHOOK, WEBHOOK_SECRET};
use crate::operations::{clean, failure, without_nul};
use crate::sessions::{self, Settlement};
use crate::sql::{self, Res, args};
use crate::{Payments, internal, lifecycle, provider_key};

/// An inbound webhook endpoint and the payment method it belongs to.
pub struct Endpoint {
    pub id: Uuid,
    pub ctx: TenantContext,
    plugin: Uuid,
    method: Uuid,
    provider: String,
    config: Value,
}

/// The enabled payment endpoint `id`, found before any tenant is known.
pub async fn endpoint(db: &Db, id: Uuid) -> Res<Option<Endpoint>> {
    let pool = db.pool();
    let Some(store) = ecom_db::system::resolve_webhook_target(pool.conn(), pool.dialect(), id).await.map_err(internal)? else {
        return Ok(None);
    };
    let ctx = TenantContext::new(store, format!("webhook:{id}"));
    let tx = db.begin_read(&ctx).await.map_err(internal)?;
    let Some(row) = sql::one(
        &tx,
        "SELECT e.store_plugin_id, e.binding_ref, i.key FROM plugin_webhook_endpoints e \
         JOIN store_plugins p ON p.store_id = e.store_id AND p.id = e.store_plugin_id \
         JOIN plugin_installations i ON i.id = p.plugin_id \
         WHERE e.store_id = $1 AND e.id = $2 AND e.webhook = $3 AND p.status = 'enabled' AND i.status = 'installed'",
        args![id, WEBHOOK],
    )
    .await?
    else {
        return Ok(None);
    };
    let plugin = sql::id(&tx, &row, "store_plugin_id")?;
    let binding: String = sql::get(&row, "binding_ref")?;
    let installation: String = sql::get(&row, "key")?;
    let Ok(method) = Uuid::parse_str(&binding) else { return Ok(None) };
    // A removed method still receives events for the payments it took.
    let Some(row) = sql::one(
        &tx,
        "SELECT provider, provider_config::text AS provider_config FROM payment_methods WHERE store_id = $1 AND id = $2",
        args![method],
    )
    .await?
    else {
        return Ok(None);
    };
    let provider: String = sql::get(&row, "provider")?;
    let config = sql::json(&row, "provider_config")?;
    tx.commit().await.map_err(internal)?;
    if let Some((named, _)) = provider.split_once(':')
        && named != installation
        && provider_key(&provider) != "offline"
    {
        return Ok(None);
    }
    Ok(Some(Endpoint { id, ctx, plugin, method, provider, config }))
}

fn case(v: &Value) -> String {
    v.as_str().unwrap_or_default().replace('-', "_")
}

fn unavailable() -> WorkflowError {
    WorkflowError::new("provider_unavailable", "webhook could not be handled now")
}

/// Drop saved-source tokens before an event is stored.
fn storable(event: &Value) -> Value {
    let mut event = without_nul(event.clone());
    if let Some(settlement) = event.pointer_mut("/session/settlement").and_then(Value::as_object_mut) {
        settlement.remove("source");
        settlement.remove("billing_address");
    }
    event
}

impl Payments {
    /// Verify a raw webhook body with the endpoint's provider and apply its events once.
    pub async fn receive_webhook(
        &self,
        ports: &Ports,
        endpoint: &Endpoint,
        headers: Vec<(String, String)>,
        body: &[u8],
    ) -> Res<()> {
        if let Some(info) = self.provider_info(&endpoint.provider).await
            && info.secrets.iter().any(|key| key == WEBHOOK_SECRET)
        {
            let provider = ProviderRef { plugin_id: info.plugin_id, provider: info.key };
            let tx = self.db.begin_read(&endpoint.ctx).await.map_err(internal)?;
            let stored = ports.provider_binding.masked_secrets(&tx, &provider, &endpoint.method.to_string()).await?;
            tx.commit().await.map_err(internal)?;
            if !stored.contains_key(WEBHOOK_SECRET) {
                return Err(WorkflowError::new("bad_signature", "webhook secret is not set"));
            }
        }
        let call = ProviderCall {
            contract: "payment".into(),
            provider: provider_key(&endpoint.provider).into(),
            owner_id: Some(endpoint.method.to_string()),
            config: endpoint.config.clone(),
            operation: "parse-webhook".into(),
            idempotency_key: format!("ecom-{}-parse-webhook", endpoint.id),
            payload: json!({ "headers": headers, "body": body }),
        };
        let parsed = match self.plugins.invoke_provider(&endpoint.ctx, call).await {
            Ok(parsed) => parsed,
            Err(e) if matches!(e.code, "invalid" | "refused" | "unsupported") => {
                return Err(WorkflowError::new("invalid_webhook", "webhook was refused"));
            }
            Err(_) => return Err(unavailable()),
        };
        let batch = match parsed.get("accepted") {
            Some(batch) => batch,
            None => {
                return match case(&parsed).as_str() {
                    "ignored" => Ok(()),
                    "bad_signature" => Err(WorkflowError::new("bad_signature", "webhook signature is invalid")),
                    "retry_later" => Err(unavailable()),
                    _ => Err(WorkflowError::new("invalid_webhook", "webhook was refused")),
                };
            }
        };
        let event_id = clean(batch["event_id"].as_str(), 255).unwrap_or_else(|| {
            Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect()
        });
        let events: Vec<Value> = batch["events"].as_array().map(|e| e.iter().map(storable).collect()).unwrap_or_default();

        for _ in 0..3 {
            let read = self.db.begin_read(&endpoint.ctx).await.map_err(internal)?;
            let mut owed = Vec::new();
            for event in &events {
                if let Some(e) = event.get("session")
                    && matches!(case(&e["action"]).as_str(), "captured" | "authorized")
                    && let Some(id) = find_session(&read, endpoint.method, e).await?
                {
                    let s = sessions::load(&read, id).await?;
                    if s.status != "completed" && !owed.contains(&s.cart) {
                        owed.push(s.cart);
                    }
                }
            }
            read.commit().await.map_err(internal)?;
            for cart in owed {
                self.settle_totals(&endpoint.ctx, ports, cart).await?;
            }
            match self.apply_webhook(ports, endpoint, &event_id, &events).await {
                Err(e) if e.code == sessions::TOTALS_OWED => continue,
                done => return done,
            }
        }
        Err(unavailable())
    }

    async fn apply_webhook(&self, ports: &Ports, endpoint: &Endpoint, event_id: &str, events: &[Value]) -> Res<()> {
        let mut tx = self.db.begin(&endpoint.ctx).await.map_err(internal)?;
        let inbound = Uuid::now_v7();
        let binding = endpoint.method.to_string();
        let inserted = sql::exec(
            &tx,
            "INSERT INTO plugin_inbound_webhooks (id, store_id, store_plugin_id, webhook, binding_ref, external_event_id, \
             outcome, status, created_at, updated_at) VALUES ($2, $1, $3, $4, $5, $6, $7, 'received', now(), now()) \
             ON CONFLICT (store_id, store_plugin_id, webhook, binding_ref, external_event_id) DO NOTHING",
            args![inbound, endpoint.plugin, WEBHOOK, binding.as_str(), event_id, &json!({ "events": events })],
        )
        .await?;
        if inserted == 0 {
            let row = sql::one(
                &tx,
                "SELECT id FROM plugin_inbound_webhooks WHERE store_id = $1 AND store_plugin_id = $2 AND webhook = $3 \
                 AND binding_ref = $4 AND external_event_id = $5",
                args![endpoint.plugin, WEBHOOK, binding.as_str(), event_id],
            )
            .await?
            .ok_or_else(unavailable)?;
            let earlier = sql::id(&tx, &row, "id")?;
            tx.commit().await.map_err(internal)?;
            return self.finish_webhook(&endpoint.ctx, ports, earlier).await;
        }

        lock_owners(&tx, endpoint.method, events).await?;
        let mut carts = Vec::new();
        let mut applied = false;
        for event in events {
            if let Some(e) = event.get("session") {
                if let Some(paid) = session_event(&mut tx, ports, endpoint.method, e, &mut applied).await?
                    && !carts.contains(&paid)
                {
                    carts.push(paid);
                }
            } else if let Some(e) = event.get("modification") {
                applied |= lifecycle::modify_by_event(&mut tx, ports, endpoint.method, e).await?;
            }
        }
        if carts.is_empty() {
            mark(&tx, inbound, if applied { "processed" } else { "ignored" }).await?;
            return tx.commit().await.map_err(internal);
        }
        sql::exec(
            &tx,
            "UPDATE plugin_inbound_webhooks SET outcome = $3 WHERE store_id = $1 AND id = $2",
            args![inbound, &json!({ "events": events, "payments": carts.iter().map(|(c, p)| json!({"cart_id": c, "payment_id": p})).collect::<Vec<_>>() })],
        )
        .await?;
        // Finishes the checkout even if this request stops after committing.
        tx.enqueue(HANDLE_WEBHOOK, &json!({ "webhook_id": inbound }).to_string()).await.map_err(internal)?;
        tx.commit().await.map_err(internal)?;
        if let Err(e) = self.finish_webhook(&endpoint.ctx, ports, inbound).await {
            tracing::warn!(code = e.code, "webhook checkout left for the queued job");
        }
        Ok(())
    }

    async fn still_on_cart(&self, ctx: &TenantContext, cart: Uuid, payment: Uuid) -> Res<bool> {
        let tx = self.db.begin_read(ctx).await.map_err(internal)?;
        let row = sql::one(
            &tx,
            "SELECT id FROM payments WHERE store_id = $1 AND id = $2 AND cart_id = $3 AND status IN ('pending', 'completed')",
            args![payment, cart],
        )
        .await?;
        tx.commit().await.map_err(internal)?;
        Ok(row.is_some())
    }

    async fn unapplied(&self, ctx: &TenantContext, payment: Uuid) -> Res<bool> {
        let tx = self.db.begin_read(ctx).await.map_err(internal)?;
        let row = sql::one(&tx, "SELECT id FROM payments WHERE store_id = $1 AND id = $2 AND unapplied_at IS NOT NULL", args![payment]).await?;
        tx.commit().await.map_err(internal)?;
        Ok(row.is_some())
    }

    async fn on_draft(&self, ctx: &TenantContext, payment: Uuid) -> Res<bool> {
        let tx = self.db.begin_read(ctx).await.map_err(internal)?;
        let row = sql::one(
            &tx,
            "SELECT p.id FROM payments p JOIN orders o ON o.store_id = p.store_id AND o.id = p.order_id \
             WHERE p.store_id = $1 AND p.id = $2 AND o.status = 'draft'",
            args![payment],
        )
        .await?;
        tx.commit().await.map_err(internal)?;
        Ok(row.is_some())
    }

    /// Complete the carts a recorded webhook paid for. Safe to repeat.
    pub async fn finish_webhook(&self, ctx: &TenantContext, ports: &Ports, inbound: Uuid) -> Res<()> {
        let tx = self.db.begin_read(ctx).await.map_err(internal)?;
        let row = sql::one(
            &tx,
            "SELECT outcome::text AS outcome FROM plugin_inbound_webhooks WHERE store_id = $1 AND id = $2 AND status = 'received'",
            args![inbound],
        )
        .await?;
        tx.commit().await.map_err(internal)?;
        let Some(row) = row else { return Ok(()) };
        let outcome = sql::json(&row, "outcome")?;
        let mut status = "processed";
        let id = |v: &Value| v.as_str().and_then(|c| c.parse::<Uuid>().ok());
        for paid in outcome["payments"].as_array().into_iter().flatten() {
            let (Some(cart), Some(payment)) = (id(&paid["cart_id"]), id(&paid["payment_id"])) else { continue };
            let Err(e) = ports.cart.complete_with_payment(&self.db, ports, ctx, cart, payment).await else { continue };
            match e.code {
                "payment_superseded" => {}
                "checkout_incomplete" | "out_of_stock" | "insufficient_stock" | "not_orderable" | "cart_changed" => {
                    if self.release_blocked(ctx, ports, cart, Some(payment)).await? {
                        status = "failed";
                    } else if self.still_on_cart(ctx, cart, payment).await? {
                        // Completion may still succeed.
                        return Err(e);
                    } else if self.on_draft(ctx, payment).await? {
                        return Err(e);
                    } else if e.code == "insufficient_stock" || self.unapplied(ctx, payment).await? {
                        // Checkout returned the payment.
                        status = "failed";
                    }
                }
                "provider_outcome_unknown" | "payment_failed" | "not_found" => {
                    tracing::warn!(code = e.code, "paid cart could not be completed");
                    status = "failed";
                }
                // Completion returned the payment of a cart it refused for good.
                code if sessions::REFUSED.contains(&code) && !self.still_on_cart(ctx, cart, payment).await?
                    && !self.on_draft(ctx, payment).await? =>
                {
                    status = "failed";
                }
                _ => return Err(e),
            }
        }
        let tx = self.db.begin(ctx).await.map_err(internal)?;
        mark(&tx, inbound, status).await?;
        tx.commit().await.map_err(internal)
    }
}

async fn mark(tx: &Tx, inbound: Uuid, status: &str) -> Res<()> {
    sql::exec(
        tx,
        "UPDATE plugin_inbound_webhooks SET status = $3, processed_at = now(), updated_at = now() \
         WHERE store_id = $1 AND id = $2 AND status = 'received'",
        args![inbound, status],
    )
    .await?;
    Ok(())
}

async fn find_session(tx: &Tx, method: Uuid, event: &Value) -> Res<Option<Uuid>> {
    let Some(external) = clean(event["session_external_id"].as_str(), 255) else { return Ok(None) };
    let row = sql::one(
        tx,
        "SELECT id FROM payment_sessions WHERE store_id = $1 AND payment_method_id = $2 AND external_id = $3 \
         AND cart_id IS NOT NULL AND deleted_at IS NULL",
        args![method, external],
    )
    .await?;
    row.map(|row| sql::id(tx, &row, "id")).transpose()
}

/// Take every cart lock of a batch in one order, so two batches cannot deadlock.
async fn lock_owners(tx: &Tx, method: Uuid, events: &[Value]) -> Res<()> {
    let mut carts = Vec::new();
    for event in events {
        if let Some(e) = event.get("session")
            && let Some(id) = find_session(tx, method, e).await?
        {
            carts.push(sessions::load(tx, id).await?.cart);
        }
    }
    carts.sort();
    carts.dedup();
    for cart in carts {
        sessions::lock_owner(tx, cart).await?;
    }
    Ok(())
}

/// Apply one session event. Returns the cart to complete when the event paid for it.
async fn session_event(tx: &mut Tx, ports: &Ports, method: Uuid, event: &Value, applied: &mut bool) -> Res<Option<(Uuid, Uuid)>> {
    let Some(id) = find_session(tx, method, event).await? else { return Ok(None) };
    let s = sessions::locked(tx, id).await?;
    *applied = true;
    let mut settlement = Settlement::parse(&event["settlement"]);
    match case(&event["action"]).as_str() {
        action @ ("captured" | "authorized") => {
            settlement.status = "completed".into();
            settlement.captured = action == "captured";
            return Ok(sessions::settle(tx, ports, &s, &settlement).await?.map(|payment| (s.cart, payment)));
        }
        "processing" => {
            settlement.status = "processing".into();
            sessions::settle(tx, ports, &s, &settlement).await?;
        }
        "canceled" => {
            settlement.status = "canceled".into();
            sessions::settle(tx, ports, &s, &settlement).await?;
        }
        action @ ("failed" | "refused") => {
            let (kind, code, message) = failure(&settlement.failure);
            let linked = sql::one(
                tx,
                "SELECT id, order_id FROM payments WHERE store_id = $1 AND payment_session_id = $2 \
                 AND status IN ('checkout', 'pending')",
                args![s.id],
            )
            .await?;
            if let Some(row) = linked {
                let payment = sql::id(tx, &row, "id")?;
                let order = sql::opt_id(tx, &row, "order_id")?;
                sql::exec(
                    tx,
                    "UPDATE payments SET status = 'failed', previous_status = status, operation = NULL, failure_kind = $3, \
                     failure_code = $4, failure_message = $5, updated_at = now() WHERE store_id = $1 AND id = $2",
                    args![payment, &kind, &code, &message],
                )
                .await?;
                if let Some(order) = order {
                    ports.order.refresh_payment_status(tx, order).await?;
                }
            } else if action == "failed" {
                settlement.status = "failed".into();
                sessions::settle(tx, ports, &s, &settlement).await?;
            } else {
                sql::exec(
                    tx,
                    "UPDATE payment_sessions SET failure_kind = $3, failure_code = $4, failure_message = $5, updated_at = now() \
                     WHERE store_id = $1 AND id = $2 AND status IN ('pending', 'processing')",
                    args![s.id, kind, code, message],
                )
                .await?;
            }
        }
        _ => {}
    }
    Ok(None)
}
