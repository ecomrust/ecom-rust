//! Transactional email: built-in templates, rendering, and delivery through the email provider.

use std::str::FromStr;
use std::sync::{Arc, RwLock};

use ecom_kernel::ports::dto::{EmailOutcome, EmailRequest, OrderEmail, SkipReason, WorkflowError};
use ecom_kernel::ports::{
    CustomerPort, EmailPort, FULFILLMENT_FULFILLED, FulfillmentPort, ORDER_CANCELED, ORDER_PLACED, OrderPort,
    RETURN_REFUND_COMPLETED,
};
use ecom_kernel::{Db, Plugins, ProviderCall, TenantContext, Tx};
use ecom_types::CurrencyCode;
use minijinja::value::Serde;
use minijinja::{AutoEscape, Environment};
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::retry;
use crate::sql::{self, Res, args, exec, get, one};

pub const RETRY: &str = "email.retry";
const TABLE: &str = "email_deliveries";
const MAX_ATTEMPTS: i32 = 8;

pub const PROVIDER: &str = "ecom.email:smtp";
const DEFAULT_SENDER: &str = "no-reply@localhost";
const MAX_OUTPUT: usize = 1024 * 1024;
/// Longer than one provider call, so a live sender is never overtaken.
const LEASE_SECONDS: i64 = 60;

pub struct Template {
    pub key: &'static str,
    pub subject: &'static str,
    pub body: &'static str,
    pub text: &'static str,
}

pub const TEMPLATES: &[Template] = &[
    Template {
        key: "order.confirm",
        subject: "Order {{ order.number }} confirmed",
        body: "<h1>Thanks for your order</h1><p>We received order {{ order.number }}.</p>\
               <ul>{% for line in order.lines %}<li>{{ line.quantity }} × {{ line.name }} — {{ line.amount }}</li>{% endfor %}</ul>\
               <p>Items: {{ order.item_total }}<br>Delivery: {{ order.delivery_total }}<br>Discounts: {{ order.discount_total }}<br>\
               {% if order.fee_total %}Fees: {{ order.fee_total }}<br>{% endif %}Tax: {{ order.additional_tax_total }}<br><strong>Total: {{ order.total }} {{ order.currency }}</strong></p>",
        text: "Thanks for your order.\nWe received order {{ order.number }}.\n\n\
               {% for line in order.lines %}{{ line.quantity }} x {{ line.name }} - {{ line.amount }}\n{% endfor %}\n\
               Items: {{ order.item_total }}\nDelivery: {{ order.delivery_total }}\nDiscounts: {{ order.discount_total }}\n\
               {% if order.fee_total %}Fees: {{ order.fee_total }}\n{% endif %}Tax: {{ order.additional_tax_total }}\nTotal: {{ order.total }} {{ order.currency }}\n",
    },
    Template {
        key: "order.cancel",
        subject: "Order {{ order.number }} canceled",
        body: "<h1>Your order was canceled</h1><p>Order {{ order.number }} for {{ order.total }} {{ order.currency }} was canceled.</p>",
        text: "Your order was canceled.\nOrder {{ order.number }} for {{ order.total }} {{ order.currency }} was canceled.\n",
    },
    Template {
        key: "fulfillment.fulfilled",
        subject: "Order {{ order.number }} is {% if fulfillment.fulfillment_type == 'pickup' %}ready for pickup{% else %}on its way{% endif %}",
        body: "{% if fulfillment.fulfillment_type == 'pickup' %}<h1>Your order is ready for pickup</h1>\
               <p>Items from order {{ order.number }} are ready to collect.</p>\
               {% else %}<h1>Your order is on its way</h1><p>Items from order {{ order.number }} have shipped.</p>{% endif %}\
               <ul>{% for item in fulfillment.items %}<li>{{ item.quantity }} × {{ item.name }}</li>{% endfor %}</ul>\
               {% if fulfillment.tracking_number %}<p>Tracking: {{ fulfillment.tracking_number }}\
               {% if fulfillment.carrier %} ({{ fulfillment.carrier }}){% endif %}</p>{% endif %}",
        text: "{% if fulfillment.fulfillment_type == 'pickup' %}Your order is ready for pickup.\n\
               Items from order {{ order.number }} are ready to collect.\n\n\
               {% else %}Your order is on its way.\nItems from order {{ order.number }} have shipped.\n\n{% endif %}\
               {% for item in fulfillment.items %}{{ item.quantity }} x {{ item.name }}\n{% endfor %}\
               {% if fulfillment.tracking_number %}\nTracking: {{ fulfillment.tracking_number }}\
               {% if fulfillment.carrier %} ({{ fulfillment.carrier }}){% endif %}\n{% endif %}",
    },
    Template {
        key: "return.refunded",
        subject: "Refund for order {{ order.number }}",
        body: "<h1>Your return was refunded</h1><p>We refunded {% if amount %}{{ amount }} {{ order.currency }} {% endif %}\
               your return from order {{ order.number }}.</p>",
        text: "Your return was refunded.\nWe refunded {% if amount %}{{ amount }} {{ order.currency }} {% endif %}\
               your return from order {{ order.number }}.\n",
    },
    Template {
        key: "customer.password_reset",
        subject: "Reset your {{ store.name }} password",
        body: "<h1>Reset your password</h1><p>Use the link below to choose a new password.</p>\
               <p><a href=\"{{ reset_url }}\">Reset password</a></p>\
               <p>If you did not ask for this, you can ignore this email.</p>",
        text: "Reset your password.\nOpen this link to choose a new password:\n{{ reset_url }}\n\n\
               If you did not ask for this, you can ignore this email.\n",
    },
    Template {
        key: "order.digital_links",
        subject: "Downloads for order {{ order.number }}",
        body: "<h1>Your downloads are ready</h1><p>Downloads from order {{ order.number }}:</p>\
               <ul>{% for link in links %}<li><a href=\"{{ link.url }}\">{{ link.name }}</a></li>{% endfor %}</ul>",
        text: "Your downloads are ready.\nDownloads from order {{ order.number }}:\n\n\
               {% for link in links %}{{ link.name }}: {{ link.url }}\n{% endfor %}",
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub subject: String,
    pub html: String,
    pub text: String,
}

struct Bounded(Vec<u8>);

impl std::io::Write for Bounded {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.0.len() + buf.len() > MAX_OUTPUT {
            return Err(std::io::Error::other("email is too large"));
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn render_one(source: &str, ctx: &Value, escape: AutoEscape) -> Res<String> {
    let mut env = Environment::new();
    env.set_fuel(Some(1_000_000));
    env.set_recursion_limit(64);
    env.set_auto_escape_callback(move |_| escape.clone());
    let failed = |e: minijinja::Error| WorkflowError::new("invalid_template", e.to_string());
    let mut out = Bounded(Vec::new());
    env.template_from_str(source)
        .map_err(failed)?
        .render_captured_to(Serde(ctx), &mut out)
        .map_err(failed)?;
    String::from_utf8(out.0).map_err(sql::internal)
}

pub fn render(template: &Template, ctx: &Value) -> Res<Rendered> {
    let subject = render_one(template.subject, ctx, AutoEscape::None)?;
    let body = render_one(template.body, ctx, AutoEscape::Html)?;
    let text = render_one(template.text, ctx, AutoEscape::None)?;
    let store = minijinja::HtmlEscape(ctx["store"]["name"].as_str().unwrap_or_default()).to_string();
    let html = format!(
        "<!DOCTYPE html><html><body style=\"font-family:sans-serif;max-width:600px;margin:auto\">\
         <p><strong>{store}</strong></p>{body}</body></html>"
    );
    Ok(Rendered { subject: subject.replace(['\r', '\n'], " "), html, text })
}

/// A money amount at its currency's number of decimals.
fn money(raw: &str, currency: &str) -> Res<String> {
    let currency = CurrencyCode::parse(currency).map_err(sql::internal)?;
    let mut value = Decimal::from_str(raw).map_err(sql::internal)?;
    value.rescale(currency.exponent());
    Ok(value.to_string())
}

fn order_json(o: &OrderEmail) -> Res<Value> {
    let m = |raw: &str| money(raw, &o.currency);
    let fees = Decimal::from_str(&o.fee_total).map_err(sql::internal)?;
    let fees = if fees.is_zero() { None } else { Some(m(&o.fee_total)?) };
    let lines = o
        .lines
        .iter()
        .map(|l| Ok(json!({"name": l.name, "quantity": l.quantity, "amount": m(&l.amount)?})))
        .collect::<Res<Vec<_>>>()?;
    Ok(json!({
        "number": o.number,
        "currency": o.currency,
        "item_total": m(&o.item_total)?,
        "delivery_total": m(&o.delivery_total)?,
        "discount_total": m(&o.discount_total)?,
        "fee_total": fees,
        "additional_tax_total": m(&o.additional_tax_total)?,
        "total": m(&o.total)?,
        "lines": lines,
    }))
}

struct Subject {
    recipient: Option<String>,
    customer_id: Option<Uuid>,
    locale: Option<String>,
    vars: Map<String, Value>,
}

pub struct Email {
    db: Db,
    plugins: Arc<Plugins>,
    orders: Arc<dyn OrderPort>,
    fulfillments: Arc<dyn FulfillmentPort>,
    customers: Arc<dyn CustomerPort>,
    sender: RwLock<String>,
}

impl Email {
    pub fn new(
        db: Db,
        plugins: Arc<Plugins>,
        orders: Arc<dyn OrderPort>,
        fulfillments: Arc<dyn FulfillmentPort>,
        customers: Arc<dyn CustomerPort>,
    ) -> Self {
        Self { db, plugins, orders, fulfillments, customers, sender: RwLock::new(DEFAULT_SENDER.into()) }
    }

    async fn order(&self, tx: &Tx, id: Uuid) -> Res<Option<Subject>> {
        let Some(order) = self.orders.email_data(tx, id).await? else { return Ok(None) };
        let mut vars = Map::new();
        vars.insert("order".into(), order_json(&order)?);
        Ok(Some(Subject { recipient: order.email, customer_id: order.customer_id, locale: Some(order.locale), vars }))
    }

    async fn subject(&self, tx: &Tx, kind: &str, id: Uuid) -> Res<Option<Subject>> {
        match kind {
            "order" => self.order(tx, id).await,
            "fulfillment" => {
                let Some(f) = self.fulfillments.email_data(tx, id).await? else { return Ok(None) };
                let Some(mut subject) = self.order(tx, f.order_id).await? else { return Ok(None) };
                let items: Vec<Value> = f.items.iter().map(|(name, quantity)| json!({"name": name, "quantity": quantity})).collect();
                subject.vars.insert(
                    "fulfillment".into(),
                    json!({
                        "number": f.number,
                        "fulfillment_type": f.fulfillment_type,
                        "tracking_number": f.tracking_number,
                        "carrier": f.carrier,
                        "items": items,
                    }),
                );
                Ok(Some(subject))
            }
            "customer" => match self.customers.customer(tx, id).await {
                Ok(c) => Ok(Some(Subject { recipient: Some(c.email), customer_id: Some(c.id), locale: None, vars: Map::new() })),
                Err(err) if err.code == "not_found" => Ok(None),
                Err(err) => Err(err),
            },
            _ => Err(WorkflowError::invalid("subject_type", "unknown email subject")),
        }
    }
}

fn address(raw: &str) -> String {
    raw.trim().to_lowercase()
}

fn setting(settings: &Value, key: &str) -> Option<String> {
    settings[key].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

enum Claim {
    Mine(Uuid, i32),
    Done,
}

#[async_trait::async_trait]
impl EmailPort for Email {
    fn use_sender(&self, from: &str) {
        *self.sender.write().unwrap_or_else(|e| e.into_inner()) = address(from);
    }

    async fn settled(&self, tx: &Tx, dedupe_key: &str) -> Res<bool> {
        let Some(row) = one(
            tx,
            "SELECT status, CASE WHEN status = 'sending' AND updated_at >= $3 THEN 1 ELSE 0 END AS held \
             FROM email_deliveries WHERE store_id = $1 AND dedupe_key = $2",
            args![dedupe_key.trim(), sql::unix_now() - LEASE_SECONDS],
        )
        .await?
        else {
            return Ok(false);
        };
        if get::<i32>(&row, "held")? == 1 {
            return Err(WorkflowError::new("email_in_progress", "this email is being sent"));
        }
        Ok(matches!(get::<String>(&row, "status")?.as_str(), "sent" | "skipped"))
    }

    async fn send(&self, tenant: &TenantContext, req: EmailRequest) -> Res<EmailOutcome> {
        self.deliver(tenant, req, None).await
    }

    async fn dispatch(&self, tenant: &TenantContext, event: Uuid, name: &str, payload: &Value) -> Res<()> {
        self.dispatch_event(tenant, event, name, payload).await
    }

    async fn retry(&self, tenant: &TenantContext, delivery: Uuid, schedule: Option<i32>) -> Res<()> {
        self.run_retry(tenant, delivery, schedule).await
    }
}

impl Email {
    /// Send the email of an outbox event and schedule retries for it.
    async fn dispatch_event(&self, tenant: &TenantContext, event: Uuid, name: &str, payload: &Value) -> Res<()> {
        let Some(req) = for_event(event, name, payload)? else { return Ok(()) };
        let context = json!({"event_id": event, "name": name, "payload": payload});
        match self.deliver(tenant, req, Some((context, None))).await {
            Ok(_) => Ok(()),
            Err(err) if err.code == "email_failed" || err.code == "email_in_progress" || err.code == "invalid_template" => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Run a scheduled retry.
    async fn run_retry(&self, tenant: &TenantContext, id: Uuid, schedule: Option<i32>) -> Res<()> {
        let tx = self.db.begin_read(tenant).await.map_err(sql::internal)?;
        let row = one(&tx, "SELECT retry::text AS retry FROM email_deliveries WHERE store_id = $1 AND id = $2 AND retry IS NOT NULL", args![id]).await?;
        let context = row.map(|r| sql::json(&r, "retry")).transpose()?;
        sql::commit(tx).await?;
        let Some(context) = context else { return Ok(()) };
        let request = context["event_id"]
            .as_str()
            .and_then(|e| e.parse().ok())
            .ok_or_else(|| sql::internal("email retry has no event"))
            .and_then(|event| for_event(event, context["name"].as_str().unwrap_or_default(), &context["payload"]))
            .and_then(|req| req.ok_or_else(|| sql::internal("email retry has no email")));
        let outcome = match request {
            Ok(req) => self.deliver(tenant, req, Some((context, schedule))).await.map(drop),
            Err(err) => Err(err),
        };
        match outcome {
            Ok(()) => Ok(()),
            Err(err) if err.code == "email_failed" || err.code == "email_in_progress" || err.code == "invalid_template" => Ok(()),
            Err(err) => self.count_failure(tenant, id, schedule, &err).await,
        }
    }

    /// Count an error that stopped a retry before it was sent, so it cannot repeat forever.
    async fn count_failure(&self, tenant: &TenantContext, id: Uuid, schedule: Option<i32>, err: &WorkflowError) -> Res<()> {
        let mut tx = sql::write(&self.db, tenant, TABLE).await?;
        let Some(row) = one(
            &tx,
            "SELECT attempts, schedule, CASE WHEN status = 'sending' AND updated_at >= $3 THEN 1 ELSE 0 END AS held \
             FROM email_deliveries WHERE store_id = $1 AND id = $2 AND next_attempt_at IS NOT NULL FOR UPDATE",
            args![id, sql::unix_now() - LEASE_SECONDS],
        )
        .await?
        else {
            return Ok(());
        };
        if schedule.is_some_and(|n| get::<i32>(&row, "schedule").ok() != Some(n)) {
            return Ok(());
        }
        if get::<i32>(&row, "held")? == 1 {
            retry::schedule(&mut tx, TABLE, RETRY, id, LEASE_SECONDS).await?;
            return sql::commit(tx).await;
        }
        let attempt = get::<i32>(&row, "attempts")? + 1;
        let last = attempt >= MAX_ATTEMPTS || retry::expired(&tx, TABLE, id).await?;
        exec(
            &tx,
            "UPDATE email_deliveries SET status = 'failed', attempts = $3, error_message = $4, recoveries = 0, updated_at = now() \
             WHERE store_id = $1 AND id = $2",
            args![id, attempt, sql::stored(&err.message, 1000)],
        )
        .await?;
        if last {
            exec(&tx, "UPDATE email_deliveries SET next_attempt_at = NULL, retry = NULL WHERE store_id = $1 AND id = $2", args![id]).await?;
        } else {
            retry::schedule(&mut tx, TABLE, RETRY, id, retry::backoff(attempt)).await?;
        }
        sql::commit(tx).await
    }

    async fn deliver(&self, tenant: &TenantContext, req: EmailRequest, managed: Option<(Value, Option<i32>)>) -> Res<EmailOutcome> {
        let template = TEMPLATES
            .iter()
            .find(|t| t.key == req.key)
            .ok_or_else(|| WorkflowError::new("unknown_email_template", "unknown email template"))?;
        let dedupe = req.dedupe_key.trim().to_string();
        if dedupe.is_empty() {
            return Err(WorkflowError::invalid("dedupe_key", "is required"));
        }
        let tx = self.db.begin_read(tenant).await.map_err(sql::internal)?;
        let store = one(
            &tx,
            "SELECT name, content_locale, settings::text AS settings FROM stores WHERE id = $1 AND deleted_at IS NULL",
            vec![],
        )
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "store was not found"))?;
        let store_name: String = get(&store, "name")?;
        let store_locale: String = get(&store, "content_locale")?;
        let settings = sql::json(&store, "settings")?;
        let subject = self.subject(&tx, req.subject_type, req.subject_id).await?;
        sql::commit(tx).await?;

        let mut skip = None;
        if !req.force && settings["send_customer_emails"] == false {
            skip = Some(SkipReason::Disabled);
        } else if subject.is_none() {
            skip = Some(SkipReason::SubjectGone);
        }
        let subject = subject.unwrap_or(Subject { recipient: None, customer_id: None, locale: None, vars: Map::new() });
        let recipients: Vec<String> = req
            .to
            .unwrap_or_else(|| subject.recipient.clone().into_iter().collect())
            .iter()
            .map(|r| address(r))
            .filter(|r| !r.is_empty())
            .collect();
        if skip.is_none() && recipients.is_empty() {
            skip = Some(SkipReason::NoRecipient);
        }
        let locale = req.locale.or(subject.locale).filter(|l| !l.is_empty()).unwrap_or(store_locale);

        let mut tx = sql::write(&self.db, tenant, TABLE).await?;
        let fresh = Uuid::now_v7();
        let (status, attempts) = if skip.is_some() { ("skipped", 0) } else { ("sending", 1) };
        let inserted = exec(
            &tx,
            "INSERT INTO email_deliveries (id, store_id, key, dedupe_key, subject_type, subject_id, customer_id, \
             recipient, locale, status, provider, attempts, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, now(), now()) \
             ON CONFLICT (store_id, dedupe_key) DO NOTHING",
            args![
                fresh,
                template.key,
                &dedupe,
                req.subject_type,
                req.subject_id,
                subject.customer_id,
                recipients.first().cloned(),
                &locale,
                status,
                PROVIDER,
                attempts
            ],
        )
        .await?;
        let claim = if inserted == 1 {
            if let (Some((context, _)), None) = (&managed, skip) {
                exec(
                    &tx,
                    "UPDATE email_deliveries SET retry = $3, next_attempt_at = $4 WHERE store_id = $1 AND id = $2",
                    args![fresh, context, sql::unix_now() + LEASE_SECONDS],
                )
                .await?;
            }
            Claim::Mine(fresh, attempts)
        } else {
            let row = one(
                &tx,
                "SELECT id, status, attempts, schedule, CASE WHEN next_attempt_at IS NULL THEN 0 ELSE 1 END AS due \
                 FROM email_deliveries WHERE store_id = $1 AND dedupe_key = $2 FOR UPDATE",
                args![&dedupe],
            )
            .await?
            .ok_or_else(|| sql::internal("email delivery is missing"))?;
            let id = sql::id(&tx, &row, "id")?;
            let current: String = get(&row, "status")?;
            let tried: i32 = get(&row, "attempts")?;
            if let Some((_, schedule)) = &managed {
                let stale = schedule.is_some_and(|n| get::<i32>(&row, "schedule").ok() != Some(n));
                // A replayed event leaves an existing delivery to its own schedule.
                if stale || schedule.is_none() || get::<i32>(&row, "due")? == 0 {
                    return Ok(EmailOutcome::AlreadySent);
                }
                if current != "sent" && current != "skipped" && (tried >= MAX_ATTEMPTS || retry::expired(&tx, TABLE, id).await?) {
                    let ended = exec(
                        &tx,
                        "UPDATE email_deliveries SET status = 'failed', next_attempt_at = NULL, retry = NULL, \
                         error_message = COALESCE(error_message, 'the last attempt did not finish'), updated_at = now() \
                         WHERE store_id = $1 AND id = $2 AND (status = 'failed' OR updated_at < $3)",
                        args![id, sql::unix_now() - LEASE_SECONDS],
                    )
                    .await?;
                    if ended == 0 {
                        retry::schedule(&mut tx, TABLE, RETRY, id, LEASE_SECONDS).await?;
                    }
                    sql::commit(tx).await?;
                    return Ok(EmailOutcome::AlreadySent);
                }
            }
            match current.as_str() {
                "sent" | "skipped" => Claim::Done,
                _ => {
                    let next = if skip.is_some() { tried } else { tried + 1 };
                    let taken = exec(
                        &tx,
                        "UPDATE email_deliveries SET status = $3, attempts = $4, error_message = NULL, updated_at = now() \
                         WHERE store_id = $1 AND id = $2 AND (status = 'failed' OR (status = 'sending' AND updated_at < $5))",
                        args![id, status, next, sql::unix_now() - LEASE_SECONDS],
                    )
                    .await?;
                    if taken == 0 {
                        if managed.is_some() {
                            retry::schedule(&mut tx, TABLE, RETRY, id, LEASE_SECONDS).await?;
                            sql::commit(tx).await?;
                        }
                        return Err(WorkflowError::new("email_in_progress", "this email is being sent"));
                    }
                    if managed.is_some() {
                        if skip.is_some() {
                            exec(&tx, "UPDATE email_deliveries SET next_attempt_at = NULL, retry = NULL WHERE store_id = $1 AND id = $2", args![id]).await?;
                        } else {
                            exec(&tx, "UPDATE email_deliveries SET next_attempt_at = $3, recoveries = 0 WHERE store_id = $1 AND id = $2", args![id, sql::unix_now() + LEASE_SECONDS]).await?;
                        }
                    }
                    Claim::Mine(id, next)
                }
            }
        };
        sql::commit(tx).await?;
        let Claim::Mine(id, attempt) = claim else { return Ok(EmailOutcome::AlreadySent) };
        if let Some(reason) = skip {
            return Ok(EmailOutcome::Skipped(reason));
        }

        let mut vars = subject.vars;
        vars.extend(req.vars);
        vars.extend(req.secrets);
        if let (Some(amount), Some(currency)) = (
            vars.get("amount").and_then(Value::as_str).map(str::to_string),
            vars.get("order").and_then(|o| o["currency"].as_str()).map(str::to_string),
        ) && let Ok(amount) = money(&amount, &currency)
        {
            vars.insert("amount".into(), amount.into());
        }
        vars.insert(
            "store".into(),
            json!({"name": store_name, "url": setting(&settings, "storefront_url")}),
        );
        let from = setting(&settings, "sender_email")
            .map(|s| address(&s))
            .unwrap_or_else(|| self.sender.read().unwrap_or_else(|e| e.into_inner()).clone());
        let reply_to = setting(&settings, "support_email").map(|s| json!({"address": address(&s)}));

        let outcome = match render(template, &Value::Object(vars)) {
            Err(err) => Err(err),
            Ok(mail) => {
                let call = ProviderCall {
                    contract: "email_delivery".into(),
                    provider: PROVIDER.into(),
                    operation: "send".into(),
                    idempotency_key: id.to_string(),
                    config: json!({}),
                    payload: json!({
                        "from": {"address": from, "name": store_name},
                        "to": recipients.iter().map(|r| json!({"address": r})).collect::<Vec<_>>(),
                        "cc": [],
                        "bcc": [],
                        "reply_to": reply_to,
                        "subject": mail.subject,
                        "html": mail.html,
                        "text": mail.text,
                        "headers": [],
                        "attachments": [],
                        "template_key": template.key,
                    }),
                    ..Default::default()
                };
                match self.plugins.invoke_provider(tenant, call).await {
                    Ok(receipt) => receipt["message_id"]
                        .as_str()
                        .map(|m| sql::stored(m, 512))
                        .ok_or_else(|| WorkflowError::new("email_failed", "provider returned no message id")),
                    Err(err) => Err(WorkflowError::new("email_failed", err.message)),
                }
            }
        };

        let mut tx = sql::write(&self.db, tenant, TABLE).await?;
        // Only the claim that sent may record its outcome.
        let recorded = match &outcome {
            Ok(message_id) => {
                exec(
                    &tx,
                    "UPDATE email_deliveries SET status = 'sent', message_id = $4, sent_at = now(), updated_at = now(), \
                     next_attempt_at = NULL, retry = NULL \
                     WHERE store_id = $1 AND id = $2 AND attempts = $3 AND status = 'sending'",
                    args![id, attempt, message_id],
                )
                .await?
            }
            Err(err) => {
                exec(
                    &tx,
                    "UPDATE email_deliveries SET status = 'failed', error_message = $4, updated_at = now() \
                     WHERE store_id = $1 AND id = $2 AND attempts = $3 AND status = 'sending'",
                    args![id, attempt, sql::stored(&err.message, 1000)],
                )
                .await?
            }
        };
        if managed.is_some() && recorded == 1 && outcome.is_err() {
            if attempt < MAX_ATTEMPTS {
                retry::schedule(&mut tx, TABLE, RETRY, id, retry::backoff(attempt)).await?;
            } else {
                exec(&tx, "UPDATE email_deliveries SET next_attempt_at = NULL, retry = NULL WHERE store_id = $1 AND id = $2", args![id]).await?;
            }
        }
        sql::commit(tx).await?;
        outcome.map(|message_id| EmailOutcome::Sent { message_id })
    }
}

/// Requeue managed emails whose job was lost, and fail abandoned direct sends.
pub(crate) async fn recover(db: &Db, tenant: &TenantContext, late: i64) -> Res<()> {
    const OPEN: &str = "status IN ('sending', 'failed')";
    let mut tx = sql::write(db, tenant, TABLE).await?;
    for row in retry::overdue(&tx, TABLE, OPEN, "").await? {
        let id = sql::id(&tx, &row, "id")?;
        one(&tx, "SELECT id FROM email_deliveries WHERE store_id = $1 AND id = $2 FOR UPDATE", args![id]).await?;
        if retry::still_overdue(&tx, TABLE, OPEN, id).await? {
            retry::requeue(&mut tx, TABLE, RETRY, id).await?;
        }
    }
    exec(
        &tx,
        "UPDATE email_deliveries SET status = 'failed', error_message = 'the send did not finish', updated_at = now() \
         WHERE store_id = $1 AND status = 'sending' AND next_attempt_at IS NULL AND updated_at < $2",
        args![late],
    )
    .await?;
    sql::commit(tx).await
}

/// The email an outbox event sends, if any.
pub fn for_event(event: Uuid, name: &str, payload: &Value) -> Res<Option<EmailRequest>> {
    let id = |key: &str| {
        payload[key]
            .as_str()
            .and_then(|raw| raw.parse::<Uuid>().ok())
            .ok_or_else(|| WorkflowError::invalid("payload", "event payload has no valid id"))
    };
    let (key, subject_type, subject_id) = match name {
        ORDER_PLACED => ("order.confirm", "order", "order_id"),
        ORDER_CANCELED => ("order.cancel", "order", "order_id"),
        FULFILLMENT_FULFILLED => ("fulfillment.fulfilled", "fulfillment", "fulfillment_id"),
        RETURN_REFUND_COMPLETED => ("return.refunded", "order", "order_id"),
        _ => return Ok(None),
    };
    if payload["notify_customer"] == false {
        return Ok(None);
    }
    // Digital items get their own download email.
    if name == FULFILLMENT_FULFILLED && payload["fulfillment_type"] == "digital" {
        return Ok(None);
    }
    let mut vars = Map::new();
    if name == RETURN_REFUND_COMPLETED && payload["amount"].is_string() {
        vars.insert("amount".into(), payload["amount"].clone());
    }
    Ok(Some(EmailRequest {
        key: key.into(),
        subject_type,
        subject_id: id(subject_id)?,
        dedupe_key: format!("{event}:{key}"),
        vars,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_render_escaped_and_keep_currency_decimals() {
        let order = OrderEmail {
            number: "R1".into(),
            email: None,
            customer_id: None,
            locale: "en".into(),
            currency: "JPY".into(),
            item_total: "1200.00".into(),
            delivery_total: "0.00".into(),
            discount_total: "0.00".into(),
            fee_total: "0.00".into(),
            additional_tax_total: "0.00".into(),
            total: "1200.00".into(),
            lines: vec![ecom_kernel::ports::dto::LineBody {
                id: Uuid::nil(),
                variant_id: Uuid::nil(),
                product_id: Uuid::nil(),
                quantity: 1,
                price: "1200.00".into(),
                amount: "1200.00".into(),
                name: "<b>Mug</b>".into(),
                sku: None,
                options_text: String::new(),
                seller_id: None,
            }],
        };
        let ctx = json!({
            "store": {"name": "A&B"},
            "order": order_json(&order).unwrap(),
            "fulfillment": {"items": [{"name": "Mug", "quantity": 1}], "tracking_number": "1Z", "carrier": null},
            "reset_url": "https://shop.test/reset?t=1",
            "links": [{"name": "Guide", "url": "https://shop.test/d/1"}],
        });
        for template in TEMPLATES {
            let mail = render(template, &ctx).unwrap();
            assert!(!mail.subject.is_empty() && !mail.text.is_empty(), "{}", template.key);
            assert!(mail.html.contains("A&amp;B"));
        }
        let confirm = render(&TEMPLATES[0], &ctx).unwrap();
        assert!(confirm.html.contains("&lt;b&gt;Mug"));
        assert!(confirm.text.contains("Total: 1200 JPY"), "{}", confirm.text);
        assert!(!confirm.text.contains("Fees"));
        let fulfilled = TEMPLATES
            .iter()
            .find(|t| t.key == "fulfillment.fulfilled")
            .unwrap();
        assert!(
            render(fulfilled, &ctx)
                .unwrap()
                .subject
                .ends_with("is on its way")
        );
        let mut pickup = ctx.clone();
        pickup["fulfillment"]["fulfillment_type"] = "pickup".into();
        let mail = render(fulfilled, &pickup).unwrap();
        assert!(
            mail.subject.ends_with("is ready for pickup"),
            "{}",
            mail.subject
        );
        for body in [&mail.html, &mail.text] {
            assert!(
                body.contains("ready to collect") && !body.contains("shipped"),
                "{body}"
            );
        }
        assert_eq!(money("12.5", "USD").unwrap(), "12.50");
        let charged = OrderEmail { fee_total: "150.00".into(), total: "1350.00".into(), ..order };
        let mail = render(&TEMPLATES[0], &json!({"store": {"name": "S"}, "order": order_json(&charged).unwrap()})).unwrap();
        assert!(mail.text.contains("Fees: 150\n") && mail.html.contains("Fees: 150<br>"), "{}", mail.text);
    }

    #[test]
    fn rendering_is_bounded() {
        let loop_forever = "{% for a in range(100000) %}{% for b in range(100000) %}x{% endfor %}{% endfor %}";
        assert!(render_one(loop_forever, &json!({}), AutoEscape::None).is_err());
    }

    #[test]
    fn events_choose_their_email() {
        let (event, id) = (Uuid::now_v7(), Uuid::now_v7());
        let req = for_event(event, ORDER_PLACED, &json!({"order_id": id})).unwrap().unwrap();
        assert_eq!((req.key.as_str(), req.subject_id), ("order.confirm", id));
        assert_eq!(req.dedupe_key, format!("{event}:order.confirm"));
        let quiet = json!({"fulfillment_id": id, "notify_customer": false});
        assert!(for_event(event, FULFILLMENT_FULFILLED, &quiet).unwrap().is_none());
        assert!(for_event(event, ORDER_PLACED, &json!({})).is_err());
    }
}
