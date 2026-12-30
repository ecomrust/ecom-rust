//! Hosted payment sessions. Each step claims in a transaction and calls the provider after commit.

use ecom_db::Dialect;
use ecom_kernel::ports::dto::WorkflowError;
use ecom_kernel::ports::{CANCEL_SESSION, Ports, RETURN_UNAPPLIED};
use ecom_kernel::{Db, PluginInvokeError, ProviderCall, ProviderInfo, TenantContext, Tx};
use ecom_types::{CurrencyCode, Money};
use rust_decimal::Decimal;
use sea_orm::QueryResult;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::operations::{Outcome, ProviderResult, clean, failure, object};
use crate::reads::PaymentBody;
use crate::sql::{self, Res, args};
use crate::{Payments, internal, invalidate_checkout, lifecycle, provider_key};

/// How long a session lives when its provider names no expiry.
const DEFAULT_LIFETIME_MS: i64 = 24 * 60 * 60 * 1000;
/// How long a payment the provider is still processing may take to settle.
const PROCESSING_LIFETIME_MS: i64 = 30 * DEFAULT_LIFETIME_MS;

fn err(code: &'static str, message: &str) -> WorkflowError {
    WorkflowError::new(code, message)
}

fn not_found() -> WorkflowError {
    err("not_found", "payment session was not found")
}

fn not_open() -> WorkflowError {
    err("session_not_open", "payment session is not open")
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn money_json(m: Money) -> Value {
    json!({ "amount": sql::amount(m), "currency": m.currency.as_str() })
}

/// Whether a provider takes payment through hosted sessions.
pub fn requires_session(info: &ProviderInfo) -> bool {
    info.features.iter().any(|f| f == "sessions")
}

/// A session as the storefront sees it. Provider data stays private.
#[derive(Clone, Debug)]
pub struct SessionBody {
    pub id: Uuid,
    pub status: String,
    pub amount: String,
    pub currency: String,
    pub payment_method_id: Uuid,
    pub cart_id: Uuid,
    pub order_id: Option<Uuid>,
    pub external_id: Option<String>,
    pub client_data: Value,
    pub expires_at: Option<String>,
    pub failure_kind: Option<String>,
    pub payment: Option<PaymentBody>,
}

pub(crate) struct Session {
    pub id: Uuid,
    pub cart: Uuid,
    pub method: Uuid,
    pub amount: Money,
    pub status: String,
    pub external_id: Option<String>,
    pub client_data: Value,
    pub provider_data: Value,
    pub capture_immediately: bool,
    pub return_url: Option<String>,
    pub expires_at: Option<String>,
    pub failure_kind: Option<String>,
    pub lapsed: bool,
    pub provider: String,
    pub config: Value,
}

fn session_sql(tx: &Tx) -> String {
    let expires = ecom_db::dialect::rfc3339_expr(tx.dialect(), "s.expires_at");
    format!(
        "SELECT s.id, s.cart_id, s.payment_method_id, s.amount, s.currency, s.status, s.external_id, \
         s.client_data::text AS client_data, s.provider_data::text AS provider_data, s.capture_immediately, \
         s.return_url, {expires} AS expires, s.failure_kind, \
         CASE WHEN s.expires_at <= now() THEN 1 ELSE 0 END AS lapsed, m.provider, m.provider_config::text AS provider_config \
         FROM payment_sessions s JOIN payment_methods m ON m.store_id = s.store_id AND m.id = s.payment_method_id \
         WHERE s.store_id = $1 AND s.cart_id IS NOT NULL AND s.deleted_at IS NULL"
    )
}

fn session_of(tx: &Tx, row: &QueryResult) -> Res<Session> {
    Ok(Session {
        id: sql::id(tx, row, "id")?,
        cart: sql::id(tx, row, "cart_id")?,
        method: sql::id(tx, row, "payment_method_id")?,
        amount: sql::money(tx, row, "amount", sql::currency(row)?)?,
        status: sql::get(row, "status")?,
        external_id: sql::get(row, "external_id")?,
        client_data: sql::json(row, "client_data")?,
        provider_data: sql::json(row, "provider_data")?,
        capture_immediately: sql::flag(row, "capture_immediately")?,
        return_url: sql::get(row, "return_url")?,
        expires_at: sql::get(row, "expires")?,
        failure_kind: sql::get(row, "failure_kind")?,
        lapsed: sql::get::<i32>(row, "lapsed")? != 0,
        provider: sql::get(row, "provider")?,
        config: sql::json(row, "provider_config")?,
    })
}

pub(crate) async fn load(tx: &Tx, id: Uuid) -> Res<Session> {
    let row = sql::one(tx, &format!("{} AND s.id = $2", session_sql(tx)), args![id]).await?.ok_or_else(not_found)?;
    session_of(tx, &row)
}

async fn of_cart(tx: &Tx, cart: Uuid, id: Uuid) -> Res<Session> {
    let s = load(tx, id).await?;
    if s.cart != cart {
        return Err(not_found());
    }
    Ok(s)
}

/// Lock the cart, then its order and their payments, in the order checkout uses.
pub(crate) async fn lock_owner(tx: &Tx, cart: Uuid) -> Res<()> {
    if tx.dialect() == Dialect::Sqlite {
        sql::exec(tx, "UPDATE carts SET updated_at = updated_at WHERE store_id = $1 AND id = $2", args![cart]).await?;
    }
    sql::one(tx, "SELECT id FROM carts WHERE store_id = $1 AND id = $2 FOR UPDATE", args![cart])
        .await?
        .ok_or_else(|| err("not_found", "cart was not found"))?;
    sql::all(tx, "SELECT id FROM orders WHERE store_id = $1 AND cart_id = $2 FOR UPDATE", args![cart]).await?;
    sql::all(
        tx,
        "SELECT id FROM payments WHERE store_id = $1 AND (cart_id = $2 OR order_id IN \
         (SELECT o.id FROM orders o WHERE o.store_id = $1 AND o.cart_id = $2)) ORDER BY id FOR UPDATE",
        args![cart],
    )
    .await?;
    Ok(())
}

/// Lock the session's owner and reread the session under that lock.
pub(crate) async fn locked(tx: &Tx, id: Uuid) -> Res<Session> {
    lock_owner(tx, load(tx, id).await?.cart).await?;
    sql::one(tx, "SELECT id FROM payment_sessions WHERE store_id = $1 AND id = $2 FOR UPDATE", args![id]).await?;
    load(tx, id).await
}

impl Session {
    fn open(&self) -> bool {
        matches!(self.status.as_str(), "pending" | "processing")
    }

    fn wire(&self) -> Value {
        json!({
            "id": self.id.to_string(),
            "external_id": self.external_id,
            "amount": money_json(self.amount),
            "status": self.status,
            "provider_data": self.provider_data.to_string(),
        })
    }

    fn call(&self, operation: &str, payload: Value) -> ProviderCall {
        ProviderCall {
            contract: "payment".into(),
            provider: provider_key(&self.provider).into(),
            owner_id: Some(self.method.to_string()),
            config: self.config.clone(),
            operation: operation.into(),
            idempotency_key: format!("ecom-{}-{operation}", self.id),
            payload,
        }
    }
}

async fn body(tx: &Tx, s: Session) -> Res<SessionBody> {
    let linked = sql::one(
        tx,
        "SELECT id, order_id FROM payments WHERE store_id = $1 AND payment_session_id = $2",
        args![s.id],
    )
    .await?;
    let (mut order_id, mut payment) = (None, None);
    if let Some(row) = linked {
        let id = sql::id(tx, &row, "id")?;
        order_id = sql::opt_id(tx, &row, "order_id")?;
        payment = crate::reads::for_cart(tx, s.cart).await?.into_iter().find(|p| p.id == id);
    }
    Ok(SessionBody {
        id: s.id,
        status: s.status,
        amount: sql::amount(s.amount),
        currency: s.amount.currency.to_string(),
        payment_method_id: s.method,
        cart_id: s.cart,
        order_id,
        external_id: s.external_id,
        client_data: s.client_data,
        expires_at: s.expires_at,
        failure_kind: s.failure_kind,
        payment,
    })
}

/// Whether the cart owes nothing after its store credit.
pub async fn owes_nothing(tx: &Tx, cart: Uuid) -> Res<bool> {
    let Some(row) = sql::one(tx, "SELECT total, currency FROM carts WHERE store_id = $1 AND id = $2", args![cart]).await? else {
        return Ok(false);
    };
    let total = sql::money(tx, &row, "total", sql::currency(&row)?)?;
    Ok(crate::store_credit::due(tx, cart, total).await?.amount.is_zero())
}

/// The session `id` of `cart`.
pub async fn get(tx: &Tx, cart: Uuid, id: Uuid) -> Res<SessionBody> {
    body(tx, of_cart(tx, cart, id).await?).await
}

/// A normalized absolute http(s) URL without credentials.
fn web_url(raw: &str) -> Option<url::Url> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 2048 || raw.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return None;
    }
    let parsed = url::Url::parse(raw).ok()?;
    let web = matches!(parsed.scheme(), "http" | "https") && parsed.host().is_some();
    (web && parsed.username().is_empty() && parsed.password().is_none()).then_some(parsed)
}

fn origin(u: &url::Url) -> String {
    u.origin().ascii_serialization()
}

async fn store_settings(tx: &Tx) -> Res<Value> {
    let row = sql::one(tx, "SELECT settings::text AS settings FROM stores WHERE id = $1", vec![])
        .await?
        .ok_or_else(|| err("not_found", "store was not found"))?;
    sql::json(&row, "settings")
}

/// Accept a return URL only on the storefront origin or an allowed origin.
async fn return_url(tx: &Tx, settings: &Value, raw: &str) -> Res<String> {
    let invalid = || err("invalid_return_url", "return URL is not on an allowed origin");
    let wanted = web_url(raw).ok_or_else(invalid)?;
    let target = origin(&wanted);
    let storefront = settings["storefront_url"].as_str().and_then(web_url);
    if storefront.is_some_and(|u| origin(&u) == target) {
        return Ok(wanted.into());
    }
    for row in sql::all(tx, "SELECT origin FROM allowed_origins WHERE store_id = $1", vec![]).await? {
        if web_url(&sql::get::<String>(&row, "origin")?).is_some_and(|u| origin(&u) == target) {
            return Ok(wanted.into());
        }
    }
    Err(invalid())
}

/// A session opened in the caller's transaction. `Payments::start_session` creates it at the provider.
pub struct Opened {
    id: Uuid,
}

async fn close(tx: &mut Tx, s: &Session, status: &str) -> Res<()> {
    let closed = sql::exec(
        tx,
        "UPDATE payment_sessions SET status = $3, updated_at = now() WHERE store_id = $1 AND id = $2 \
         AND status IN ('pending', 'processing')",
        args![s.id, status],
    )
    .await?;
    if closed == 1 && s.external_id.is_some() {
        tx.enqueue(CANCEL_SESSION, &json!({ "session_id": s.id }).to_string()).await.map_err(internal)?;
    }
    Ok(())
}

/// Close the open sessions of the cart an order is being placed from.
pub(crate) async fn close_unused(tx: &mut Tx, order: Uuid) -> Res<()> {
    let rows = sql::all(
        tx,
        &format!(
            "{} AND s.status IN ('pending', 'processing') AND s.cart_id IN \
             (SELECT o.cart_id FROM orders o WHERE o.store_id = $1 AND o.id = $2) ORDER BY s.id",
            session_sql(tx)
        ),
        args![order],
    )
    .await?;
    for row in &rows {
        let s = session_of(tx, row)?;
        close(tx, &s, "canceled").await?;
    }
    Ok(())
}

/// Close the cart's open sessions. The caller holds the cart lock.
pub(crate) async fn close_cart(tx: &mut Tx, cart: Uuid) -> Res<()> {
    let rows = sql::all(
        tx,
        &format!("{} AND s.cart_id = $2 AND s.status IN ('pending', 'processing') ORDER BY s.id", session_sql(tx)),
        args![cart],
    )
    .await?;
    for row in &rows {
        let s = session_of(tx, row)?;
        close(tx, &s, "canceled").await?;
    }
    Ok(())
}

/// Record the customer who opened a session that spends their stored value.
pub async fn authorize_stored_value(tx: &Tx, opened: &Opened, owner: Uuid) -> Res<()> {
    sql::exec(tx, "UPDATE payment_sessions SET stored_value_owner_id = $3 WHERE store_id = $1 AND id = $2", args![opened.id, owner]).await?;
    Ok(())
}

/// Reuse the cart's matching open session or replace its open sessions with a new one.
/// `provider` is what `Payments::provider` found for `method` before this transaction.
pub async fn open(
    tx: &mut Tx,
    ports: &Ports,
    cart: Uuid,
    method: Uuid,
    return_to: &str,
    provider: Option<&(String, ProviderInfo)>,
) -> Res<Opened> {
    ports.cart.lock_for_edit(tx, cart).await?;
    crate::methods::hold(tx, method).await?;
    let row = sql::one(
        tx,
        "SELECT c.total, c.currency, c.customer_id, m.provider, m.capture_method FROM carts c \
         JOIN payment_methods m ON m.store_id = c.store_id AND m.id = $3 \
         WHERE c.store_id = $1 AND c.id = $2 AND m.active AND m.storefront_visible AND m.deleted_at IS NULL",
        args![cart, method],
    )
    .await?
    .ok_or_else(|| err("payment_method_unavailable", "payment method is unavailable"))?;
    let named: String = sql::get(&row, "provider")?;
    if !provider.is_some_and(|(p, info)| *p == named && requires_session(info)) {
        return Err(err("sessions_unsupported", "payment method does not use sessions"));
    }
    let settings = store_settings(tx).await?;
    let return_to = return_url(tx, &settings, return_to).await?;
    let amount = crate::store_credit::due(tx, cart, sql::money(tx, &row, "total", sql::currency(&row)?)?).await?;
    if amount.amount <= Decimal::ZERO {
        return Err(err("nothing_owed", "nothing is owed"));
    }
    let view = ports.cart.cart(tx, cart).await?;
    if ports.cart.requirements(tx, ports, &view, true).await?.iter().any(|r| r.code != "payment_required") {
        return Err(err("checkout_incomplete", "checkout requirements are unmet"));
    }
    let customer = sql::opt_id(tx, &row, "customer_id")?;
    let capture: Option<String> = sql::get(&row, "capture_method")?;
    let capture = capture.as_deref().or(settings["capture_method"].as_str()).unwrap_or("checkout");
    let capture_immediately = capture == "checkout";

    let rows = sql::all(
        tx,
        &format!("{} AND s.cart_id = $2 AND s.status IN ('pending', 'processing') ORDER BY s.id", session_sql(tx)),
        args![cart],
    )
    .await?;
    let mut reused = None;
    for row in &rows {
        let s = session_of(tx, row)?;
        let same = s.method == method
            && s.amount == amount
            && s.return_url.as_deref() == Some(return_to.as_str())
            && s.capture_immediately == capture_immediately;
        if same && !s.lapsed && reused.is_none() {
            reused = Some(s.id);
        } else {
            close(tx, &s, "expired").await?;
        }
    }
    if let Some(id) = reused {
        return Ok(Opened { id });
    }
    let id = Uuid::now_v7();
    sql::exec(
        tx,
        "INSERT INTO payment_sessions (id, store_id, cart_id, payment_method_id, customer_id, amount, currency, status, \
         capture_immediately, return_url, expires_at, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, $7, 'pending', $8, $9, $10, now(), now())",
        args![
            id,
            cart,
            method,
            customer,
            amount,
            amount.currency.as_str(),
            capture_immediately,
            return_to,
            Some(now_ms() + DEFAULT_LIFETIME_MS),
        ],
    )
    .await?;
    Ok(Opened { id })
}

/// A completion claimed in the caller's transaction. `Payments::finish_session` settles it.
pub struct Completing {
    id: Uuid,
    cart: Uuid,
    call: bool,
    closed: bool,
}

pub async fn claim_completion(tx: &mut Tx, cart: Uuid, id: Uuid) -> Res<Completing> {
    of_cart(tx, cart, id).await?;
    let s = locked(tx, id).await?;
    let done = |call| Completing { id, cart, call, closed: false };
    if s.status == "completed" {
        return Ok(done(false));
    }
    if s.external_id.is_none() {
        return Err(not_open());
    }
    if !s.open() {
        // A closed session may still have been paid at the provider.
        if linked(tx, id).await?.is_some() {
            return Err(not_open());
        }
        return Ok(Completing { id, cart, call: true, closed: true });
    }
    sql::exec(
        tx,
        "UPDATE payment_sessions SET status = 'processing', updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    Ok(done(true))
}

async fn linked(tx: &Tx, session: Uuid) -> Res<Option<Uuid>> {
    let row = sql::one(tx, "SELECT id FROM payments WHERE store_id = $1 AND payment_session_id = $2", args![session]).await?;
    row.map(|row| sql::id(tx, &row, "id")).transpose()
}

/// What a provider says became of a session.
pub(crate) struct Settlement {
    pub status: String,
    pub reference: Option<String>,
    pub captured: bool,
    /// `Err` when the provider named an amount that cannot be stored.
    pub amount: Option<Result<Money, ()>>,
    pub capture_reference: Option<String>,
    pub failure: Value,
    pub provider_data: Value,
}

impl Settlement {
    pub fn parse(v: &Value) -> Self {
        let amount = match &v["amount"] {
            Value::Null => None,
            m => Some(
                m["currency"]
                    .as_str()
                    .and_then(|c| CurrencyCode::parse(&c.trim().to_ascii_uppercase()).ok())
                    .zip(m["amount"].as_str().and_then(|a| ecom_types::parse_canonical_amount(a.trim()).ok()))
                    .and_then(|(c, a)| Money::parse(&a.normalize().to_string(), c).ok())
                    .filter(|m| m.amount > Decimal::ZERO)
                    .ok_or(()),
            ),
        };
        Self {
            status: v["status"].as_str().unwrap_or("failed").replace('-', "_"),
            reference: clean(v["reference"].as_str(), 255),
            captured: v["captured"].as_bool().unwrap_or(false),
            amount,
            capture_reference: clean(v["capture_reference"].as_str(), 255),
            failure: v["failure"].clone(),
            provider_data: object(&v["provider_data"]),
        }
    }
}

pub(crate) async fn fail(tx: &Tx, s: &Session, status: &str, why: &Value) -> Res<()> {
    let (kind, code, message) = if status == "failed" || !why.is_null() { failure(why) } else { (None, None, None) };
    sql::exec(
        tx,
        "UPDATE payment_sessions SET status = $3, failure_kind = $4, failure_code = $5, failure_message = $6, \
         updated_at = now() WHERE store_id = $1 AND id = $2 AND status IN ('pending', 'processing', 'failed')",
        args![s.id, status, kind, code, message],
    )
    .await?;
    Ok(())
}

/// Apply a settlement to a session whose owner is locked. Returns the payment now paying its cart.
pub(crate) async fn settle(tx: &mut Tx, ports: &Ports, s: &Session, settlement: &Settlement) -> Res<Option<Uuid>> {
    if s.status == "completed" {
        return follow_up(tx, ports, s, settlement).await;
    }
    match settlement.status.as_str() {
        "completed" => {}
        "pending" => {
            sql::exec(
                tx,
                "UPDATE payment_sessions SET status = 'pending', updated_at = now() WHERE store_id = $1 AND id = $2 \
                 AND status IN ('pending', 'processing')",
                args![s.id],
            )
            .await?;
            return Ok(None);
        }
        "processing" => {
            let until = now_ms() + PROCESSING_LIFETIME_MS;
            sql::exec(
                tx,
                "UPDATE payment_sessions SET status = 'processing', \
                 expires_at = CASE WHEN expires_at > $3 THEN expires_at ELSE $3 END, updated_at = now() \
                 WHERE store_id = $1 AND id = $2 AND status IN ('pending', 'processing')",
                args![s.id, Some(until)],
            )
            .await?;
            return Ok(None);
        }
        status @ ("failed" | "canceled" | "expired") => {
            if s.open() || (s.status == "failed" && status == "canceled") {
                fail(tx, s, status, &settlement.failure).await?;
            }
            return Ok(None);
        }
        _ => return Ok(None),
    }
    if linked(tx, s.id).await?.is_some() {
        return Ok(None);
    }
    let cart = sql::one(
        tx,
        "SELECT total, currency, CASE WHEN completed_at IS NULL THEN 0 ELSE 1 END AS done, \
         CASE WHEN totals_stale THEN 1 ELSE 0 END AS owed FROM carts \
         WHERE store_id = $1 AND id = $2",
        args![s.cart],
    )
    .await?
    .ok_or_else(|| err("not_found", "cart was not found"))?;
    let total = crate::store_credit::due(tx, s.cart, sql::money(tx, &cart, "total", sql::currency(&cart)?)?).await?;
    let held = sql::one(
        tx,
        "SELECT id FROM orders WHERE store_id = $1 AND cart_id = $2 \
         UNION ALL SELECT id FROM payments WHERE store_id = $1 AND cart_id = $2 \
         AND status IN ('processing', 'pending', 'completed')",
        args![s.cart],
    )
    .await?;
    let (paid, readable) = match settlement.amount {
        None => (s.amount, true),
        Some(Ok(m)) => (m, true),
        Some(Err(())) => (s.amount, false),
    };
    let live = s.open() || s.status == "failed";
    if live && held.is_none() && sql::get::<i32>(&cart, "done")? == 0 && sql::get::<i32>(&cart, "owed")? == 1 {
        return Err(err(TOTALS_OWED, "cart totals are being recalculated"));
    }
    let applied = live
        && readable
        && settlement.reference.is_some()
        && paid == s.amount
        && paid == total
        && held.is_none()
        && sql::get::<i32>(&cart, "done")? == 0
        && ports.cart.checkout_blockers(tx, ports, s.cart).await?.is_empty();
    let data = if settlement.provider_data.as_object().is_some_and(|d| !d.is_empty()) {
        &settlement.provider_data
    } else {
        &s.provider_data
    };
    let payment = Uuid::now_v7();
    let held_status = if settlement.captured { "completed" } else { "pending" };
    let stamp = if settlement.captured { "captured_at" } else { "authorized_at" };
    if applied {
        invalidate_checkout(tx, s.cart).await?;
    }
    // Money that cannot pay this cart is stored as void, the stored form of invalid, until it is returned.
    let review = !applied && (!readable || settlement.reference.is_none() || (settlement.captured && paid.currency != s.amount.currency));
    let (status, unapplied) = if applied { (held_status, "NULL") } else { ("void", "now()") };
    sql::exec(
        tx,
        &format!(
            "INSERT INTO payments (id, store_id, cart_id, payment_method_id, payment_session_id, amount, currency, status, \
             previous_status, provider_reference, provider_data, {stamp}, unapplied_at, needs_review, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, $10, $11, now(), {unapplied}, $12, now(), now())"
        ),
        args![
            payment,
            s.cart,
            s.method,
            s.id,
            paid,
            paid.currency.as_str(),
            status,
            (!applied).then(|| held_status.to_string()),
            &settlement.reference,
            data,
            review,
        ],
    )
    .await?;
    if settlement.captured {
        let reference = settlement.capture_reference.clone().or(settlement.reference.clone());
        lifecycle::record_charge(tx, payment, Uuid::now_v7(), &reference).await?;
    }
    let next = if applied { "completed" } else { "canceled" };
    sql::exec(
        tx,
        "UPDATE payment_sessions SET status = $3, failure_kind = NULL, failure_code = NULL, failure_message = NULL, \
         updated_at = now() WHERE store_id = $1 AND id = $2",
        args![s.id, next],
    )
    .await?;
    if applied {
        return Ok(Some(payment));
    }
    if review {
        lifecycle::report_review(tx, payment, "unapplied_payment").await?;
    } else {
        tx.enqueue(RETURN_UNAPPLIED, &json!({ "payment_id": payment }).to_string()).await.map_err(internal)?;
    }
    Ok(None)
}

/// A later settlement of a completed session. A capture after an authorization completes the payment.
async fn follow_up(tx: &mut Tx, ports: &Ports, s: &Session, settlement: &Settlement) -> Res<Option<Uuid>> {
    let Some(row) = sql::one(
        tx,
        "SELECT id, order_id, status, amount, currency, provider_reference FROM payments \
         WHERE store_id = $1 AND payment_session_id = $2 AND unapplied_at IS NULL AND status IN ('pending', 'completed')",
        args![s.id],
    )
    .await?
    else {
        return Ok(None);
    };
    let payment = sql::id(tx, &row, "id")?;
    let amount = sql::money(tx, &row, "amount", sql::currency(&row)?)?;
    let reference: Option<String> = sql::get(&row, "provider_reference")?;
    let same = settlement.amount.is_none_or(|m| m == Ok(amount))
        && settlement.reference.as_ref().is_none_or(|r| Some(r) == reference.as_ref());
    if settlement.status == "completed" && settlement.captured && same && sql::get::<String>(&row, "status")? == "pending" {
        sql::exec(
            tx,
            "UPDATE payments SET status = 'completed', previous_status = status, captured_at = now(), updated_at = now() \
             WHERE store_id = $1 AND id = $2 AND status = 'pending'",
            args![payment],
        )
        .await?;
        let capture = settlement.capture_reference.clone().or(reference);
        lifecycle::record_charge(tx, payment, Uuid::now_v7(), &capture).await?;
        if let Some(order) = sql::opt_id(tx, &row, "order_id")? {
            ports.order.refresh_payment_status(tx, order).await?;
        }
    }
    Ok(Some(payment))
}

fn provider_err(e: &PluginInvokeError) -> WorkflowError {
    match e.code {
        "refused" | "invalid" | "unsupported" => err("provider_refused", "provider refused the session"),
        _ => err("provider_unavailable", "payment provider is unavailable"),
    }
}

/// Return the session payment held on `cart`. The caller holds the cart lock.
pub(crate) async fn release(tx: &mut Tx, cart: Uuid) -> Res<bool> {
    let Some(row) = sql::one(
        tx,
        "SELECT id, payment_session_id FROM payments WHERE store_id = $1 AND cart_id = $2 \
         AND payment_session_id IS NOT NULL AND unapplied_at IS NULL AND status IN ('pending', 'completed')",
        args![cart],
    )
    .await?
    else {
        return Ok(false);
    };
    unapply(tx, sql::id(tx, &row, "id")?, sql::id(tx, &row, "payment_session_id")?).await?;
    Ok(true)
}

/// Completion refusals after which a session payment was returned.
pub(crate) const REFUSED: [&str; 5] = ["promotion_limit_reached", "coupon_code_unavailable", "validation_error", "insufficient_store_credit", "authentication_required"];

/// Settlement waits for the cart's owed totals.
pub(crate) const TOTALS_OWED: &str = "totals_owed";

/// Expire every open session of the store whose expiry has passed.
pub async fn expire_sessions(db: &Db, ctx: &TenantContext) -> Res<u64> {
    let tx = db.begin_read(ctx).await.map_err(internal)?;
    let rows = sql::all(
        &tx,
        "SELECT id FROM payment_sessions WHERE store_id = $1 AND cart_id IS NOT NULL AND deleted_at IS NULL \
         AND status IN ('pending', 'processing') AND expires_at <= now() ORDER BY cart_id, id",
        vec![],
    )
    .await?;
    let ids = rows.iter().map(|row| sql::id(&tx, row, "id")).collect::<Res<Vec<_>>>()?;
    tx.commit().await.map_err(internal)?;
    let mut expired = 0;
    for id in ids {
        let mut tx = db.begin(ctx).await.map_err(internal)?;
        let s = match locked(&tx, id).await {
            Ok(s) => s,
            Err(e) if e.code == "not_found" => continue,
            Err(e) => return Err(e),
        };
        if s.open() && s.lapsed {
            close(&mut tx, &s, "expired").await?;
            expired += 1;
        }
        tx.commit().await.map_err(internal)?;
    }
    Ok(expired)
}

/// Take a session payment off its purchase and queue its return.
async fn unapply(tx: &mut Tx, payment: Uuid, session: Uuid) -> Res<()> {
    sql::exec(
        tx,
        "UPDATE payments SET previous_status = status, status = 'void', unapplied_at = now(), updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        args![payment],
    )
    .await?;
    sql::exec(
        tx,
        "UPDATE payment_sessions SET status = 'canceled', updated_at = now() WHERE store_id = $1 AND id = $2",
        args![session],
    )
    .await?;
    tx.enqueue(RETURN_UNAPPLIED, &json!({ "payment_id": payment }).to_string()).await.map_err(internal)?;
    Ok(())
}

/// Unapply a draft's session payment when it is the only money the draft holds.
pub(crate) async fn unapply_draft(tx: &mut Tx, order: Uuid) -> Res<bool> {
    let rows = sql::all(
        tx,
        "SELECT id, payment_session_id, status FROM payments WHERE store_id = $1 AND order_id = $2 \
         AND status IN ('processing', 'pending', 'completed') AND store_credit_id IS NULL ORDER BY id FOR UPDATE",
        args![order],
    )
    .await?;
    let [row] = rows.as_slice() else { return Ok(false) };
    let Some(session) = sql::opt_id(tx, row, "payment_session_id")? else { return Ok(false) };
    if sql::get::<String>(row, "status")? == "processing" {
        return Ok(false);
    }
    let payment = sql::id(tx, row, "id")?;
    unapply(tx, payment, session).await?;
    Ok(true)
}

impl Payments {
    /// The provider of an offered method and what its manifest declares.
    pub async fn provider(&self, ctx: &TenantContext, method: Uuid) -> Res<Option<(String, ProviderInfo)>> {
        let tx = self.db.begin_read(ctx).await.map_err(internal)?;
        let row = sql::one(&tx, "SELECT provider FROM payment_methods WHERE store_id = $1 AND id = $2", args![method]).await?;
        tx.commit().await.map_err(internal)?;
        let Some(row) = row else { return Ok(None) };
        let provider: String = sql::get(&row, "provider")?;
        Ok(self.provider_info(&provider).await.map(|info| (provider, info)))
    }

    pub async fn provider_info(&self, provider: &str) -> Option<ProviderInfo> {
        self.plugins.provider_info("payment", provider_key(provider)).await
    }

    async fn read_session(&self, ctx: &TenantContext, id: Uuid) -> Res<SessionBody> {
        let tx = self.db.begin_read(ctx).await.map_err(internal)?;
        let out = body(&tx, load(&tx, id).await?).await?;
        tx.commit().await.map_err(internal)?;
        Ok(out)
    }

    /// Create an opened session at its provider. Safe to repeat.
    pub async fn start_session(&self, ctx: &TenantContext, opened: Opened) -> Res<SessionBody> {
        let tx = self.db.begin_read(ctx).await.map_err(internal)?;
        let s = load(&tx, opened.id).await?;
        if s.external_id.is_some() || !s.open() {
            let out = body(&tx, s).await?;
            tx.commit().await.map_err(internal)?;
            return Ok(out);
        }
        let cart = sql::one(
            &tx,
            "SELECT customer_id, email, market_id, channel_id, currency, item_total, discount_total, delivery_total, \
             additional_tax_total, total FROM carts WHERE store_id = $1 AND id = $2",
            args![s.cart],
        )
        .await?
        .ok_or_else(|| err("not_found", "cart was not found"))?;
        let currency = sql::currency(&cart)?;
        let of = |col: &str| sql::money(&tx, &cart, col, currency).map(money_json);
        let purchase = json!({
            "id": s.cart.to_string(),
            "kind": "cart",
            "customer_id": sql::opt_id(&tx, &cart, "customer_id")?.map(|id| id.to_string()),
            "email": sql::get::<Option<String>>(&cart, "email")?,
            "currency": currency.as_str(),
            "market_id": sql::id(&tx, &cart, "market_id")?.to_string(),
            "channel_id": sql::id(&tx, &cart, "channel_id")?.to_string(),
            "lines": [],
            "item_total": of("item_total")?,
            "discount_total": of("discount_total")?,
            "shipping_total": of("delivery_total")?,
            "tax_total": of("additional_tax_total")?,
            "total": of("total")?,
            "custom_fields": "{}",
            "metadata": "{}",
        });
        tx.commit().await.map_err(internal)?;

        let request = json!({
            "session_id": s.id.to_string(),
            "purchase": purchase,
            "amount": money_json(s.amount),
            "capture_immediately": s.capture_immediately,
            "save_for_unattended": false,
            "return_url": s.return_url,
            "client_data": "{}",
        });
        let answer = self.plugins.invoke_provider(ctx, s.call("create-session", request)).await;

        let mut tx = self.db.begin(ctx).await.map_err(internal)?;
        let s = locked(&tx, opened.id).await?;
        if s.external_id.is_some() {
            tx.commit().await.map_err(internal)?;
            return self.read_session(ctx, opened.id).await;
        }
        let state = match answer {
            Ok(state) => state,
            Err(e) => {
                let failure = provider_err(&e);
                if failure.code == "provider_refused" && s.open() {
                    fail(&tx, &s, "failed", &json!({ "kind": "processing_error", "reason_code": e.code, "message": e.message })).await?;
                }
                // An unreachable provider leaves the session for a retry with the same key.
                tx.commit().await.map_err(internal)?;
                return Err(failure);
            }
        };
        let Some(external) = clean(state["external_id"].as_str(), 255) else {
            fail(&tx, &s, "failed", &json!({ "kind": "processing_error", "message": "provider returned no session" })).await?;
            tx.commit().await.map_err(internal)?;
            return Err(err("provider_refused", "provider returned no session"));
        };
        let expires = state["expires_at"].as_i64().filter(|at| *at > 0 && *at < now_ms() + 365 * DEFAULT_LIFETIME_MS);
        sql::exec(
            &tx,
            "UPDATE payment_sessions SET external_id = $3, client_data = $4, provider_data = $5, \
             expires_at = COALESCE($6, expires_at), revision = revision + 1, updated_at = now() \
             WHERE store_id = $1 AND id = $2 AND external_id IS NULL",
            args![s.id, external, &object(&state["client_data"]), &object(&state["provider_data"]), expires],
        )
        .await?;
        if !s.open() {
            // The session was replaced while the provider created it.
            tx.enqueue(CANCEL_SESSION, &json!({ "session_id": s.id }).to_string()).await.map_err(internal)?;
        } else if let Some(status @ ("failed" | "canceled" | "expired")) = state["status"].as_str() {
            fail(&tx, &s, status, &Value::Null).await?;
        }
        tx.commit().await.map_err(internal)?;
        self.read_session(ctx, opened.id).await
    }

    /// Ask the provider how a claimed session ended and settle it.
    pub async fn finish_session(
        &self,
        ctx: &TenantContext,
        ports: &Ports,
        claimed: Completing,
        client_data: &Value,
    ) -> Res<SessionBody> {
        if !claimed.call {
            return self.read_session(ctx, claimed.id).await;
        }
        let tx = self.db.begin_read(ctx).await.map_err(internal)?;
        let s = of_cart(&tx, claimed.cart, claimed.id).await?;
        tx.commit().await.map_err(internal)?;
        if claimed.closed {
            return self.check_closed(ctx, ports, &s, client_data).await;
        }
        if !s.open() {
            return self.read_session(ctx, claimed.id).await;
        }
        // The stored external id identifies the session; browser data is only passed along.
        let payload = json!({ "session": s.wire(), "client_data": client_data.to_string() });
        let answer = self.plugins.invoke_provider(ctx, s.call("complete-session", payload)).await;

        match answer {
            Ok(body) => {
                self.settle_session(ctx, ports, &s, &Settlement::parse(&body)).await?;
            }
            Err(e) => {
                let tx = self.db.begin(ctx).await.map_err(internal)?;
                let s = locked(&tx, claimed.id).await?;
                let failure = provider_err(&e);
                if s.status == "completed" {
                    tx.commit().await.map_err(internal)?;
                    return self.read_session(ctx, claimed.id).await;
                }
                if failure.code == "provider_refused" && s.open() {
                    fail(&tx, &s, "failed", &json!({ "kind": "processing_error", "reason_code": e.code, "message": e.message })).await?;
                } else {
                    sql::exec(
                        &tx,
                        "UPDATE payment_sessions SET status = 'pending', updated_at = now() WHERE store_id = $1 AND id = $2 \
                         AND status = 'processing'",
                        args![s.id],
                    )
                    .await?;
                }
                tx.commit().await.map_err(internal)?;
                if failure.code != "provider_refused" {
                    return Err(failure);
                }
            }
        }
        self.read_session(ctx, claimed.id).await
    }

    /// Record any money a closed session took at its provider.
    async fn check_closed(&self, ctx: &TenantContext, ports: &Ports, s: &Session, client_data: &Value) -> Res<SessionBody> {
        let payload = json!({ "session": s.wire(), "client_data": client_data.to_string() });
        let body = match self.plugins.invoke_provider(ctx, s.call("complete-session", payload)).await {
            Ok(body) => body,
            Err(e) => {
                let failure = provider_err(&e);
                return Err(if failure.code == "provider_refused" { not_open() } else { failure });
            }
        };
        let settlement = Settlement::parse(&body);
        if settlement.status != "completed" {
            return Err(not_open());
        }
        self.settle_session(ctx, ports, s, &settlement).await?;
        self.read_session(ctx, s.id).await
    }

    /// Recalculate totals a cart owes before a session settles on it.
    pub(crate) async fn settle_totals(&self, ctx: &TenantContext, ports: &Ports, cart: Uuid) -> Res<()> {
        ports.cart.settle_totals(&self.db, ports, ctx, cart).await.map_err(|e| {
            tracing::warn!(code = e.code, "session settlement waits for cart totals");
            err("provider_unavailable", "cart totals could not be calculated now")
        })
    }

    async fn settle_session(&self, ctx: &TenantContext, ports: &Ports, s: &Session, settlement: &Settlement) -> Res<()> {
        for _ in 0..3 {
            if settlement.status == "completed" {
                self.settle_totals(ctx, ports, s.cart).await?;
            }
            let mut tx = self.db.begin(ctx).await.map_err(internal)?;
            let s = locked(&tx, s.id).await?;
            match settle(&mut tx, ports, &s, settlement).await {
                Err(e) if e.code == TOTALS_OWED => continue,
                done => done?,
            };
            return tx.commit().await.map_err(internal);
        }
        Err(err("provider_unavailable", "cart totals could not be calculated now"))
    }

    /// Return the session payment of a cart that definitely cannot check out.
    /// Returns whether the payment was released. A cart with an order or a completion under way keeps it.
    pub async fn release_blocked(&self, ctx: &TenantContext, ports: &Ports, cart: Uuid, payment: Option<Uuid>) -> Res<bool> {
        let mut tx = self.db.begin(ctx).await.map_err(internal)?;
        lock_owner(&tx, cart).await?;
        let busy = sql::one(
            &tx,
            "SELECT id FROM orders WHERE store_id = $1 AND cart_id = $2 \
             UNION ALL SELECT id FROM carts WHERE store_id = $1 AND id = $2 AND completed_at IS NOT NULL",
            args![cart],
        )
        .await?;
        if busy.is_some() {
            return Ok(false);
        }
        let Some(row) = sql::one(
            &tx,
            "SELECT id, payment_session_id FROM payments WHERE store_id = $1 AND cart_id = $2 \
             AND payment_session_id IS NOT NULL AND unapplied_at IS NULL AND status IN ('pending', 'completed')",
            args![cart],
        )
        .await?
        else {
            return Ok(false);
        };
        let held = sql::id(&tx, &row, "id")?;
        if payment.is_some_and(|wanted| wanted != held) || ports.cart.checkout_blockers(&tx, ports, cart).await?.is_empty() {
            return Ok(false);
        }
        let session = sql::id(&tx, &row, "payment_session_id")?;
        unapply(&mut tx, held, session).await?;
        tx.commit().await.map_err(internal)?;
        Ok(true)
    }

    /// Cancel a closed session at its provider. Safe to repeat.
    pub async fn cancel_session(&self, ctx: &TenantContext, id: Uuid) -> Res<()> {
        let tx = self.db.begin_read(ctx).await.map_err(internal)?;
        let s = match load(&tx, id).await {
            Ok(s) => s,
            Err(e) if e.code == "not_found" => return Ok(()),
            Err(e) => return Err(e),
        };
        tx.commit().await.map_err(internal)?;
        if s.open() || s.status == "completed" || s.external_id.is_none() {
            return Ok(());
        }
        match self.plugins.invoke_provider(ctx, s.call("cancel-session", s.wire())).await {
            Ok(_) => Ok(()),
            Err(e) if matches!(e.code, "refused" | "invalid" | "unsupported") => Ok(()),
            Err(e) => Err(provider_err(&e)),
        }
    }

    /// Give back money a session took that could not pay its cart. Safe to repeat.
    pub async fn return_unapplied(&self, ctx: &TenantContext, payment: Uuid) -> Res<()> {
        let tx = self.db.begin(ctx).await.map_err(internal)?;
        let owner = sql::one(&tx, "SELECT cart_id FROM payments WHERE store_id = $1 AND id = $2", args![payment]).await?;
        let cart = match owner {
            Some(row) => sql::opt_id(&tx, &row, "cart_id")?,
            None => None,
        };
        if let Some(cart) = cart {
            lock_owner(&tx, cart).await?;
        }
        let Some(row) = sql::one(
            &tx,
            "SELECT p.payment_method_id, p.amount, p.currency, p.previous_status, p.provider_reference, \
             p.provider_data::text AS provider_data, m.provider, m.provider_config::text AS provider_config \
             FROM payments p JOIN payment_methods m ON m.store_id = p.store_id AND m.id = p.payment_method_id \
             WHERE p.store_id = $1 AND p.id = $2 AND p.unapplied_at IS NOT NULL AND p.status = 'void' \
             AND p.voided_at IS NULL AND NOT p.needs_review",
            args![payment],
        )
        .await?
        else {
            return Ok(());
        };
        let amount = sql::money(&tx, &row, "amount", sql::currency(&row)?)?;
        let captured = sql::get::<Option<String>>(&row, "previous_status")?.as_deref() == Some("completed");
        let operation = if captured { "refund" } else { "void" };
        let provider: String = sql::get(&row, "provider")?;
        let call = ProviderCall {
            contract: "payment".into(),
            provider: provider_key(&provider).into(),
            owner_id: Some(sql::id(&tx, &row, "payment_method_id")?.to_string()),
            config: sql::json(&row, "provider_config")?,
            operation: operation.into(),
            idempotency_key: format!("ecom-{payment}-{operation}-{payment}"),
            payload: json!({
                "payment_id": payment.to_string(),
                "reference": sql::get::<Option<String>>(&row, "provider_reference")?.unwrap_or_default(),
                "operation_id": payment.to_string(),
                "amount": captured.then(|| money_json(amount)),
                "provider_data": sql::json(&row, "provider_data")?.to_string(),
            }),
        };
        if captured {
            // Recorded before the call, so a refund event that arrives first finds it.
            sql::exec(
                &tx,
                "INSERT INTO refunds (id, store_id, payment_id, amount, currency, status, submitted_at, attempts, created_at, updated_at) \
                 VALUES ($2, $1, $2, $3, $4, 'requested', now(), 1, now(), now()) ON CONFLICT DO NOTHING",
                args![payment, amount, amount.currency.as_str()],
            )
            .await?;
        }
        tx.commit().await.map_err(internal)?;

        let result = match self.plugins.invoke_provider(ctx, call).await {
            Ok(body) => ProviderResult::parse(&body),
            Err(e) if matches!(e.code, "refused" | "invalid" | "unsupported") => ProviderResult::failed(e.code, &e.message),
            // The same idempotency key makes a retry of an unknown outcome safe.
            Err(e) => return Err(provider_err(&e)),
        };
        let mut tx = self.db.begin(ctx).await.map_err(internal)?;
        if let Some(cart) = cart {
            lock_owner(&tx, cart).await?;
        }
        if captured {
            let refund = sql::one(&tx, "SELECT status FROM refunds WHERE store_id = $1 AND id = $2", args![payment]).await?;
            let recorded = refund.map(|row| sql::get::<String>(&row, "status")).transpose()?;
            // An event already settled this refund while the provider answered.
            if recorded.as_deref().is_some_and(|status| status != "requested") {
                return tx.commit().await.map_err(internal);
            }
        }
        if matches!(result.outcome, Outcome::Succeeded | Outcome::Requested) {
            let done = sql::exec(
                &tx,
                "UPDATE payments SET voided_at = now(), needs_review = FALSE, updated_at = now() WHERE store_id = $1 AND id = $2 AND voided_at IS NULL",
                args![payment],
            )
            .await?;
            if done == 1 && captured {
                let status = if result.outcome == Outcome::Succeeded { "completed" } else { "requested" };
                sql::exec(
                    &tx,
                    "UPDATE refunds SET status = $3, outcome_unknown = FALSE, provider_reference = $4, updated_at = now() \
                     WHERE store_id = $1 AND id = $2 AND status = 'requested'",
                    args![payment, status, result.operation_reference.clone().or(result.reference.clone())],
                )
                .await?;
            }
        } else {
            let flagged = sql::exec(
                &tx,
                "UPDATE payments SET needs_review = TRUE, failure_kind = $3, failure_code = $4, failure_message = $5, \
                 updated_at = now() WHERE store_id = $1 AND id = $2 AND voided_at IS NULL AND NOT needs_review",
                args![payment, &result.failure_kind, &result.failure_code, &result.failure_message],
            )
            .await?;
            if captured {
                let (status, unknown) = match result.outcome {
                    Outcome::Unknown => ("requested", true),
                    _ => ("failed", false),
                };
                sql::exec(
                    &tx,
                    "UPDATE refunds SET status = $3, outcome_unknown = $4, failure_message = $5, updated_at = now() \
                     WHERE store_id = $1 AND id = $2 AND status = 'requested' AND provider_reference IS NULL",
                    args![payment, status, unknown, &result.failure_message],
                )
                .await?;
            }
            if flagged == 1 {
                lifecycle::report_review(&mut tx, payment, "unapplied_payment").await?;
            }
        }
        tx.commit().await.map_err(internal)
    }
}
