//! Capture, void, and refund. Each claims in a transaction and calls the provider after commit.

use ecom_db::Dialect;
use ecom_kernel::ports::dto::{PaymentOutcome, RefundOutcome, RefundPlan, WorkflowError};
use ecom_kernel::ports::{EXECUTE_REFUNDS, Ports};
use ecom_kernel::{ProviderCall, TenantContext, Tx};
use ecom_types::{CurrencyCode, Money};
use rust_decimal::Decimal;
use sea_orm::QueryResult;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::operations::{Outcome, ProviderResult};
use crate::sql::{self, Res, args};
use crate::{Payments, internal, provider_key};

fn err(code: &'static str, message: &str) -> WorkflowError {
    WorkflowError::new(code, message)
}

fn not_found() -> WorkflowError {
    err("not_found", "payment was not found")
}

fn is_offline(provider: &str) -> bool {
    provider_key(provider) == "offline"
}

/// A positive amount at the currency's number of decimals.
fn parse_amount(raw: &str, currency: CurrencyCode) -> Res<Money> {
    let invalid = || WorkflowError::invalid("amount", "amount is invalid");
    let value = ecom_types::parse_canonical_amount(raw.trim()).map_err(|_| invalid())?.normalize();
    let money = Money::parse(&value.to_string(), currency).map_err(|_| invalid())?;
    if money.amount <= Decimal::ZERO {
        return Err(invalid());
    }
    Ok(money)
}

fn with(money: Money, amount: Decimal) -> Money {
    Money { amount, currency: money.currency }
}

struct Order {
    status: String,
    total: Money,
}

/// Lock the order before its payments, the order cancel and checkout use.
async fn lock_order(tx: &Tx, order: Uuid) -> Res<Order> {
    if tx.dialect() == Dialect::Sqlite {
        sql::exec(tx, "UPDATE orders SET updated_at = updated_at WHERE store_id = $1 AND id = $2", args![order]).await?;
    }
    let row = sql::one(
        tx,
        "SELECT status, total, currency FROM orders WHERE store_id = $1 AND id = $2 FOR UPDATE",
        args![order],
    )
    .await?
    .ok_or_else(|| err("not_found", "order was not found"))?;
    sql::all(tx, "SELECT id FROM payments WHERE store_id = $1 AND order_id = $2 ORDER BY id FOR UPDATE", args![order]).await?;
    release_unsent(tx, order).await?;
    Ok(Order {
        status: sql::get(&row, "status")?,
        total: sql::money(tx, &row, "total", sql::currency(&row)?)?,
    })
}

/// A capture or void claim that was committed but never sent to its provider.
fn unsent(tx: &Tx) -> String {
    let cutoff = match tx.dialect() {
        Dialect::Postgres => "now() - interval '1 minute'",
        Dialect::Sqlite => "datetime('now', '-1 minute')",
    };
    format!(
        "(p.status = 'processing' AND p.operation IN ('capture', 'void') AND p.operation_sent_at IS NULL \
         AND NOT p.outcome_unknown AND p.operation_started_at <= {cutoff})"
    )
}

/// Undo unsent claims abandoned by a stopped process. The caller holds the order lock.
pub(crate) async fn release_unsent(tx: &Tx, order: Uuid) -> Res<()> {
    let rows = sql::all(
        tx,
        &format!("SELECT p.id FROM payments p WHERE p.store_id = $1 AND p.order_id = $2 AND {}", unsent(tx)),
        args![order],
    )
    .await?;
    for row in rows {
        let p = load(tx, sql::id(tx, &row, "id")?).await?;
        let previous = p.previous_status.clone().unwrap_or_else(|| "pending".into());
        // Clearing the operation id fences off a runner that resumes later.
        sql::exec(
            tx,
            "UPDATE payments SET status = $3, operation = $4, operation_id = NULL, operation_started_at = NULL, \
             updated_at = now() WHERE store_id = $1 AND id = $2 AND operation_sent_at IS NULL",
            args![p.id, previous.as_str(), restored_operation(&previous, p.operation.as_deref())],
        )
        .await?;
        if let (Some("capture"), Some(id)) = (p.operation.as_deref(), p.operation_id) {
            settle_capture(tx, id, "failed", None, Some("capture was interrupted".into())).await?;
        }
    }
    Ok(())
}

/// A payment returned to `failed` still holds the authorization its capture failed on.
fn restored_operation(previous: &str, operation: Option<&str>) -> Option<String> {
    if previous == "failed" { Some("capture".into()) } else { operation.map(str::to_string) }
}

struct Payment {
    id: Uuid,
    order: Uuid,
    method: Uuid,
    amount: Money,
    status: String,
    operation: Option<String>,
    operation_id: Option<Uuid>,
    previous_status: Option<String>,
    unknown: bool,
    reference: Option<String>,
    provider_data: Value,
    provider: String,
    config: Value,
    unapplied: bool,
    unsent: bool,
    sent: bool,
    needs_review: bool,
}

fn payment_sql(tx: &Tx) -> String {
    format!(
        "SELECT CASE WHEN {} THEN 1 ELSE 0 END AS unsent, {PAYMENT_SQL}",
        unsent(tx)
    )
}

const PAYMENT_SQL: &str = "p.id, p.order_id, p.payment_method_id, p.amount, p.currency, p.status, p.operation, \
     p.operation_id, p.previous_status, p.outcome_unknown, p.provider_reference, p.provider_data::text AS provider_data, \
     CASE WHEN p.unapplied_at IS NULL THEN 0 ELSE 1 END AS unapplied, \
     CASE WHEN p.operation_sent_at IS NULL THEN 0 ELSE 1 END AS sent, p.needs_review, m.provider, m.provider_config::text AS provider_config \
     FROM payments p JOIN payment_methods m ON m.store_id = p.store_id AND m.id = p.payment_method_id \
     WHERE p.store_id = $1 AND p.order_id IS NOT NULL";

fn payment_of(tx: &Tx, row: &QueryResult) -> Res<Payment> {
    Ok(Payment {
        id: sql::id(tx, row, "id")?,
        order: sql::id(tx, row, "order_id")?,
        method: sql::id(tx, row, "payment_method_id")?,
        amount: sql::money(tx, row, "amount", sql::currency(row)?)?,
        status: sql::get(row, "status")?,
        operation: sql::get(row, "operation")?,
        operation_id: sql::opt_id(tx, row, "operation_id")?,
        previous_status: sql::get(row, "previous_status")?,
        unknown: sql::flag(row, "outcome_unknown")?,
        reference: sql::get(row, "provider_reference")?,
        provider_data: sql::json(row, "provider_data")?,
        provider: sql::get(row, "provider")?,
        config: sql::json(row, "provider_config")?,
        unapplied: sql::get::<i32>(row, "unapplied")? != 0,
        unsent: sql::get::<i32>(row, "unsent")? != 0,
        sent: sql::get::<i32>(row, "sent")? != 0,
        needs_review: sql::flag(row, "needs_review")?,
    })
}

async fn load(tx: &Tx, id: Uuid) -> Res<Payment> {
    let row = sql::one(tx, &format!("{} AND p.id = $2", payment_sql(tx)), args![id]).await?.ok_or_else(not_found)?;
    payment_of(tx, &row)
}

async fn of_order(tx: &Tx, order: Uuid) -> Res<Vec<Payment>> {
    let rows = sql::all(tx, &format!("{} AND p.order_id = $2 ORDER BY p.created_at, p.id", payment_sql(tx)), args![order]).await?;
    rows.iter().map(|row| payment_of(tx, row)).collect()
}

/// Lock the payment's order and reread the payment under that lock.
async fn locked(tx: &Tx, id: Uuid) -> Res<(Order, Payment)> {
    let order = lock_order(tx, load(tx, id).await?.order).await?;
    Ok((order, load(tx, id).await?))
}

/// Lock the order and require that the payment belongs to it.
pub async fn require_on(tx: &Tx, order: Uuid, payment: Uuid) -> Res<()> {
    lock_order(tx, order).await?;
    if load(tx, payment).await?.order != order {
        return Err(not_found());
    }
    Ok(())
}

/// Non-failed refunds of each payment on the order.
async fn refunded(tx: &Tx, order: Uuid) -> Res<Vec<(Uuid, Decimal)>> {
    let rows = sql::all(
        tx,
        "SELECT r.payment_id, r.amount, r.currency FROM refunds r JOIN payments p \
         ON p.store_id = r.store_id AND p.id = r.payment_id \
         WHERE r.store_id = $1 AND p.order_id = $2 AND r.status <> 'failed'",
        args![order],
    )
    .await?;
    rows.iter()
        .map(|row| Ok((sql::id(tx, row, "payment_id")?, sql::money(tx, row, "amount", sql::currency(row)?)?.amount)))
        .collect()
}

fn taken(refunds: &[(Uuid, Decimal)], payment: Uuid) -> Decimal {
    refunds.iter().filter(|(id, _)| *id == payment).map(|(_, amount)| *amount).sum()
}

impl Payment {
    fn offline(&self) -> bool {
        is_offline(&self.provider)
    }

    fn reachable(&self) -> bool {
        self.offline() || self.reference.is_some()
    }

    fn capturable(&self, order: &str) -> bool {
        order == "placed"
            && self.reachable()
            && match self.status.as_str() {
                "pending" => true,
                "checkout" => self.offline(),
                "failed" => self.operation.as_deref() == Some("capture"),
                _ => false,
            }
    }

    fn voidable(&self, order: &str, refunded: Decimal) -> bool {
        order != "draft"
            && match self.status.as_str() {
                "checkout" => true,
                "pending" => self.reachable(),
                "failed" => self.operation.as_deref() == Some("capture") && self.reachable(),
                "completed" => self.offline() && refunded.is_zero(),
                _ => false,
            }
    }

    fn refundable(&self, order: &str, refunded: Decimal) -> Money {
        let left = if order != "draft" && self.status == "completed" && self.reachable() {
            (self.amount.amount - refunded).max(Decimal::ZERO)
        } else {
            Decimal::ZERO
        };
        with(self.amount, left)
    }

    fn outcome(&self) -> PaymentOutcome {
        PaymentOutcome { status: self.status.clone(), outcome_unknown: self.unknown }
    }
}

/// What staff may do with a payment.
#[derive(Clone, Debug)]
pub struct Actions {
    pub payment_id: Uuid,
    /// The status the actions apply to; an abandoned unsent claim reads as restored.
    pub status: String,
    pub needs_review: bool,
    pub can_capture: bool,
    pub can_void: bool,
    pub refundable_amount: String,
}

pub async fn actions(tx: &Tx, order: Uuid, order_status: &str) -> Res<Vec<Actions>> {
    let refunds = refunded(tx, order).await?;
    Ok(of_order(tx, order)
        .await?
        .into_iter()
        .map(|mut p| {
            if p.unsent {
                // The next claim releases this abandoned one.
                let previous = p.previous_status.clone().unwrap_or_else(|| "pending".into());
                p.operation = restored_operation(&previous, p.operation.as_deref());
                p.status = previous;
            }
            let used = taken(&refunds, p.id);
            Actions {
                payment_id: p.id,
                status: p.status.clone(),
                needs_review: p.needs_review,
                can_capture: p.capturable(order_status),
                can_void: p.voidable(order_status, used),
                refundable_amount: sql::amount(p.refundable(order_status, used)),
            }
        })
        .collect())
}

/// A capture or void claimed in the caller's transaction. Run it with `Payments::run` after commit.
pub struct Operation {
    payment: Uuid,
    /// `None` when nothing is left to send.
    claimed: Option<(&'static str, Uuid)>,
}

async fn claim(tx: &Tx, payment: &Payment, operation: &'static str, id: Uuid) -> Res<Operation> {
    sql::exec(
        tx,
        "UPDATE payments SET status = 'processing', operation = $3, operation_id = $4, operation_started_at = now(), \
         operation_sent_at = NULL, previous_status = status, attempt = attempt + 1, outcome_unknown = FALSE, \
         failure_kind = NULL, failure_code = NULL, failure_message = NULL, updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        args![payment.id, operation, id],
    )
    .await?;
    Ok(Operation { payment: payment.id, claimed: Some((operation, id)) })
}

fn in_progress() -> WorkflowError {
    err("payment_in_progress", "payment is still processing")
}

/// Claim a full capture of the payment.
pub async fn claim_capture(tx: &mut Tx, payment: Uuid, amount: Option<&str>) -> Res<Operation> {
    let (order, p) = locked(tx, payment).await?;
    if let Some(raw) = amount {
        let wanted = parse_amount(raw, p.amount.currency)?;
        if wanted.amount > p.amount.amount {
            return Err(err("capture_exceeds_payment_amount", "capture exceeds the payment amount"));
        }
        if wanted.amount < p.amount.amount {
            return Err(err("partial_capture_unsupported", "only the full payment amount can be captured"));
        }
    }
    match p.status.as_str() {
        "completed" => return Ok(Operation { payment, claimed: None }),
        "processing" => return Err(in_progress()),
        _ if !p.capturable(&order.status) => {
            return Err(err("payment_not_capturable", "payment cannot be captured"));
        }
        _ => {}
    }
    let held: Decimal = of_order(tx, p.order)
        .await?
        .iter()
        .filter(|o| o.id != p.id && !o.unapplied && matches!(o.status.as_str(), "completed" | "processing"))
        .map(|o| o.amount.amount)
        .sum();
    if !p.unapplied && held + p.amount.amount > order.total.amount {
        return Err(err("capture_exceeds_amount_owed", "capture exceeds the amount owed"));
    }
    let id = Uuid::now_v7();
    sql::exec(
        tx,
        "INSERT INTO payment_captures (id, store_id, payment_id, amount, currency, status, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, 'requested', now(), now())",
        args![id, p.id, p.amount, p.amount.currency.as_str()],
    )
    .await?;
    claim(tx, &p, "capture", id).await
}

/// Claim a void of the payment.
pub async fn claim_void(tx: &mut Tx, ports: &Ports, payment: Uuid) -> Res<Operation> {
    let (order, p) = locked(tx, payment).await?;
    let used = taken(&refunded(tx, p.order).await?, p.id);
    match p.status.as_str() {
        "void" => return Ok(Operation { payment, claimed: None }),
        "processing" => return Err(in_progress()),
        _ if !p.voidable(&order.status, used) => {
            return Err(err("payment_not_voidable", "payment cannot be voided"));
        }
        "checkout" => {
            sql::exec(
                tx,
                "UPDATE payments SET status = 'void', previous_status = status, voided_at = now(), updated_at = now() \
                 WHERE store_id = $1 AND id = $2",
                args![p.id],
            )
            .await?;
            ports.order.refresh_payment_status(tx, p.order).await?;
            return Ok(Operation { payment, claimed: None });
        }
        _ => {}
    }
    claim(tx, &p, "void", Uuid::now_v7()).await
}

/// Amount still refundable on the order after reserved refunds and issued return credit.
pub async fn refund_room(tx: &Tx, order_id: Uuid) -> Res<Money> {
    let order = lock_order(tx, order_id).await?;
    let payments = of_order(tx, order_id).await?;
    let refunds = refunded(tx, order_id).await?;
    let issued = issued_credit(tx, order_id, order.total.currency).await?;
    let mut room: Decimal = payments
        .iter()
        .filter(|p| !p.unapplied)
        .map(|p| p.refundable(&order.status, taken(&refunds, p.id)).amount)
        .sum::<Decimal>()
        - issued;
    if room < Decimal::ZERO {
        room = Decimal::ZERO;
    }
    Ok(with(order.total, room))
}

async fn issued_credit(tx: &Tx, order: Uuid, currency: CurrencyCode) -> Res<Decimal> {
    let issued_rows = sql::all(
        tx,
        "SELECT amount FROM store_credits WHERE store_id = $1 AND refunded_order_id = $2 AND deleted_at IS NULL",
        args![order],
    )
    .await?;
    let mut issued = Decimal::ZERO;
    for row in issued_rows {
        issued += sql::money(tx, &row, "amount", currency)?.amount;
    }
    Ok(issued)
}

/// Reserve refunds for `plan` inside the caller's transaction.
pub async fn reserve_refunds(tx: &mut Tx, plan: &RefundPlan) -> Res<Vec<Uuid>> {
    let order = lock_order(tx, plan.order).await?;
    let currency = order.total.currency;
    let amount = parse_amount(&plan.amount, currency)?;
    let tax = match plan.tax.as_deref() {
        Some(raw) if !ecom_types::parse_canonical_amount(raw.trim()).is_ok_and(|t| t.is_zero()) => {
            parse_amount(raw, currency).map_err(|_| WorkflowError::invalid("tax_amount", "tax amount is invalid"))?
        }
        _ => Money::zero(currency),
    };
    if tax.amount > amount.amount {
        return Err(WorkflowError::invalid("tax_amount", "tax amount exceeds the refund"));
    }
    let payments = of_order(tx, plan.order).await?;
    let refunds = refunded(tx, plan.order).await?;
    let candidates: Vec<&Payment> = match plan.payment {
        Some(id) => {
            let p = payments.iter().find(|p| p.id == id).ok_or_else(not_found)?;
            if p.status == "processing" {
                return Err(err("capture_in_flight", "payment is still processing"));
            }
            if p.status != "completed" || order.status == "draft" || !p.reachable() {
                return Err(err("payment_not_refundable", "payment cannot be refunded"));
            }
            vec![p]
        }
        None => payments.iter().filter(|p| !p.unapplied).collect(),
    };
    let issued = issued_credit(tx, plan.order, currency).await?;
    let mut left = amount.amount;
    let mut draws = Vec::new();
    let mut room: Decimal = candidates
        .iter()
        .map(|p| p.refundable(&order.status, taken(&refunds, p.id)).amount)
        .sum::<Decimal>()
        - issued;
    if room < Decimal::ZERO {
        room = Decimal::ZERO;
    }
    if amount.amount > room {
        return Err(err("refund_amount_exceeds_balance", "refund exceeds the remaining balance"));
    }
    for p in candidates {
        if p.amount.currency != currency {
            return Err(err("currency_mismatch", "payment currency differs from the order"));
        }
        let take = p.refundable(&order.status, taken(&refunds, p.id)).amount.min(left);
        if take > Decimal::ZERO {
            draws.push((p.id, take));
            left -= take;
        }
    }
    if left > Decimal::ZERO {
        return Err(err("refund_amount_exceeds_balance", "refund exceeds the remaining balance"));
    }
    let weights: Vec<Decimal> = draws.iter().map(|(_, take)| *take).collect();
    let taxes = tax.allocate(&weights).map_err(|e| WorkflowError::invalid("tax_amount", e.to_string()))?;
    let refunder = tx.ctx().actor().strip_prefix("user:").and_then(|id| id.parse::<Uuid>().ok());
    let attempt = json!({ "refund_attempt": Uuid::now_v7() });
    let mut ids = Vec::with_capacity(draws.len());
    for ((payment, take), tax) in draws.into_iter().zip(taxes) {
        let id = Uuid::now_v7();
        sql::exec(
            tx,
            "INSERT INTO refunds (id, store_id, payment_id, order_id, amount, tax_amount, currency, status, \
             refund_reason_id, originator_type, return_id, refunder_type, refunder_id, metadata, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, $6, $7, 'requested', $8, $9, $10, $11, $12, $13, now(), now())",
            args![
                id,
                payment,
                plan.order,
                with(amount, take),
                tax,
                currency.as_str(),
                plan.reason,
                plan.return_id.map(|_| "return".to_string()),
                plan.return_id,
                refunder.map(|_| "user".to_string()),
                refunder,
                &attempt,
            ],
        )
        .await?;
        ids.push(id);
    }
    // Runs the refunds even if the caller stops after committing.
    queue_refunds(tx, &ids, 1).await?;
    Ok(ids)
}

/// Queue refund execution `minutes` from now, so the caller can run them first.
async fn queue_refunds(tx: &mut Tx, ids: &[Uuid], minutes: i32) -> Res<()> {
    let job = tx.enqueue(EXECUTE_REFUNDS, &json!({ "refund_ids": ids }).to_string()).await.map_err(internal)?;
    let later = match tx.dialect() {
        Dialect::Postgres => format!("now() + interval '{minutes} minutes'"),
        Dialect::Sqlite => format!("datetime('now', '+{minutes} minutes')"),
    };
    sql::exec(tx, &format!("UPDATE outbox_events SET available_at = {later} WHERE store_id = $1 AND id = $2"), args![job]).await?;
    Ok(())
}

/// Attempts after which a refund the provider never took is failed.
const REFUND_ATTEMPTS: i32 = 5;

#[derive(Clone, Debug)]
pub struct RefundBody {
    pub id: Uuid,
    pub payment_id: Uuid,
    pub order_id: Option<Uuid>,
    pub amount: String,
    pub tax_amount: String,
    pub currency: String,
    pub status: String,
    pub outcome_unknown: bool,
    pub failure_message: Option<String>,
    pub created_at: String,
}

/// The order's refunds, newest first.
pub async fn refunds(tx: &Tx, order: Uuid) -> Res<Vec<RefundBody>> {
    let created = ecom_db::dialect::rfc3339_expr(tx.dialect(), "created_at");
    let rows = sql::all(
        tx,
        &format!(
            "SELECT id, payment_id, order_id, amount, tax_amount, currency, status, outcome_unknown, failure_message, \
             {created} AS created FROM refunds WHERE store_id = $1 AND order_id = $2 ORDER BY created_at DESC, id DESC"
        ),
        args![order],
    )
    .await?;
    rows.iter()
        .map(|row| {
            let currency = sql::currency(row)?;
            Ok(RefundBody {
                id: sql::id(tx, row, "id")?,
                payment_id: sql::id(tx, row, "payment_id")?,
                order_id: sql::opt_id(tx, row, "order_id")?,
                amount: sql::amount(sql::money(tx, row, "amount", currency)?),
                tax_amount: sql::amount(sql::money(tx, row, "tax_amount", currency)?),
                currency: currency.to_string(),
                status: sql::get(row, "status")?,
                outcome_unknown: sql::flag(row, "outcome_unknown")?,
                failure_message: sql::get(row, "failure_message")?,
                created_at: sql::get(row, "created")?,
            })
        })
        .collect()
}

/// Record the capture a successful charge made.
pub(crate) async fn record_charge(tx: &Tx, payment: Uuid, id: Uuid, reference: &Option<String>) -> Res<()> {
    sql::exec(
        tx,
        "INSERT INTO payment_captures (id, store_id, payment_id, amount, currency, status, provider_reference, created_at, updated_at) \
         SELECT $3, store_id, id, amount, currency, 'completed', $4, now(), now() FROM payments WHERE store_id = $1 AND id = $2",
        args![payment, id, reference],
    )
    .await?;
    Ok(())
}

/// A provider answer, or `None` when the provider could not be reached.
type Answer = Option<ProviderResult>;

impl Payments {
    async fn modify(
        &self,
        ctx: &TenantContext,
        p: &Payment,
        operation: &str,
        id: Uuid,
        amount: Option<Money>,
    ) -> Answer {
        let call = ProviderCall {
            contract: "payment".into(),
            provider: provider_key(&p.provider).into(),
            owner_id: Some(p.method.to_string()),
            config: p.config.clone(),
            operation: operation.into(),
            idempotency_key: format!("ecom-{}-{operation}-{id}", p.id),
            payload: json!({
                "payment_id": p.id.to_string(),
                // Legacy offline payments carry no reference.
                "reference": p.reference.clone().unwrap_or_default(),
                "operation_id": id.to_string(),
                "amount": amount.map(|m| json!({ "amount": sql::amount(m), "currency": m.currency.as_str() })),
                "provider_data": p.provider_data.to_string(),
            }),
        };
        match self.plugins.invoke_provider(ctx, call).await {
            Ok(body) => Some(ProviderResult::parse(&body)),
            Err(e) => match e.code {
                "plugin_unavailable" | "unavailable" | "rate_limited" => None,
                "refused" | "invalid" | "unsupported" => Some(ProviderResult::failed(e.code, &e.message)),
                _ => Some(ProviderResult::unknown()),
            },
        }
    }

    /// Send a committed capture or void claim to its provider and record the result.
    pub async fn run(&self, ctx: &TenantContext, ports: &Ports, op: Operation) -> Res<PaymentOutcome> {
        let tx = self.db.begin(ctx).await.map_err(internal)?;
        let Some((operation, id)) = op.claimed else {
            let p = load(&tx, op.payment).await?;
            tx.commit().await.map_err(internal)?;
            return Ok(p.outcome());
        };
        let (_, p) = locked(&tx, op.payment).await?;
        let sent = sql::exec(
            &tx,
            "UPDATE payments SET operation_sent_at = now() WHERE store_id = $1 AND id = $2 AND operation_id = $3 \
             AND status = 'processing' AND operation_sent_at IS NULL",
            args![p.id, id],
        )
        .await?;
        tx.commit().await.map_err(internal)?;
        if sent == 0 {
            return Err(err("concurrent_update", "the payment claim was released"));
        }

        let amount = (operation == "capture").then_some(p.amount);
        let answer = self.modify(ctx, &p, operation, id, amount).await;

        let mut tx = self.db.begin(ctx).await.map_err(internal)?;
        let (_, p) = locked(&tx, op.payment).await?;
        if p.operation_id != Some(id) || p.status != "processing" {
            tx.commit().await.map_err(internal)?;
            return Ok(p.outcome());
        }
        let previous = p.previous_status.clone().unwrap_or_else(|| "pending".into());
        let Some(result) = answer else {
            sql::exec(
                &tx,
                "UPDATE payments SET status = $3, operation = $4, updated_at = now() WHERE store_id = $1 AND id = $2",
                args![p.id, previous.as_str(), restored_operation(&previous, Some(operation))],
            )
            .await?;
            if operation == "capture" {
                settle_capture(&tx, id, "failed", None, Some("provider is unavailable".into())).await?;
            }
            tx.commit().await.map_err(internal)?;
            return Err(err("provider_unavailable", "payment provider is unavailable"));
        };
        let (status, stamp) = match (result.outcome, operation) {
            (Outcome::Succeeded, "capture") => ("completed", "captured_at = now(), "),
            (Outcome::Succeeded, _) => ("void", "voided_at = now(), "),
            (Outcome::Failed, "capture") => ("failed", ""),
            (Outcome::Failed, _) => (previous.as_str(), ""),
            // An unconfirmed modification stays processing with its operation set.
            (Outcome::Requested | Outcome::Unknown, _) => ("processing", ""),
        };
        let settled = matches!(result.outcome, Outcome::Succeeded | Outcome::Failed);
        let fresh = result.provider_data.as_object().is_some_and(|d| !d.is_empty());
        let data = if fresh { &result.provider_data } else { &p.provider_data };
        let next_operation = if status == previous { restored_operation(&previous, Some(operation)) } else { Some(operation.to_string()) };
        sql::exec(
            &tx,
            &format!(
                "UPDATE payments SET status = $3, outcome_unknown = $4, needs_review = $4, provider_reference = COALESCE($5, provider_reference), \
                 provider_data = $6, failure_kind = $7, failure_code = $8, failure_message = $9, operation = $11, {stamp}updated_at = now() \
                 WHERE store_id = $1 AND id = $2 AND operation_id = $10"
            ),
            args![
                p.id,
                status,
                result.outcome == Outcome::Unknown,
                result.reference.clone(),
                data,
                &result.failure_kind,
                &result.failure_code,
                &result.failure_message,
                id,
                next_operation,
            ],
        )
        .await?;
        if operation == "capture" {
            let reference = result.operation_reference.clone().or(result.reference.clone());
            if settled {
                settle_capture(&tx, id, status, reference, result.failure_message.clone()).await?;
            } else {
                // A later webhook finds the capture by this reference.
                sql::exec(
                    &tx,
                    "UPDATE payment_captures SET provider_reference = $3, updated_at = now() \
                     WHERE store_id = $1 AND id = $2 AND status = 'requested'",
                    args![id, result.pending_reference()],
                )
                .await?;
            }
        }
        ports.order.refresh_payment_status(&mut tx, p.order).await?;
        tx.commit().await.map_err(internal)?;
        match result.outcome {
            Outcome::Failed => Err(err("payment_failed", "the provider refused the payment change")),
            Outcome::Unknown => Err(err("provider_outcome_unknown", "payment outcome is unknown")),
            _ => Ok(PaymentOutcome { status: status.into(), outcome_unknown: false }),
        }
    }

    pub(crate) async fn capture_payment(
        &self,
        ctx: &TenantContext,
        ports: &Ports,
        payment: Uuid,
        amount: Option<&str>,
    ) -> Res<PaymentOutcome> {
        let mut tx = self.db.begin(ctx).await.map_err(internal)?;
        let op = claim_capture(&mut tx, payment, amount).await?;
        tx.commit().await.map_err(internal)?;
        self.run(ctx, ports, op).await
    }

    pub(crate) async fn void_payment(&self, ctx: &TenantContext, ports: &Ports, payment: Uuid) -> Res<PaymentOutcome> {
        let mut tx = self.db.begin(ctx).await.map_err(internal)?;
        let op = claim_void(&mut tx, ports, payment).await?;
        tx.commit().await.map_err(internal)?;
        self.run(ctx, ports, op).await
    }

    async fn execute_refund(&self, ctx: &TenantContext, ports: &Ports, id: Uuid) -> Res<(Money, String, bool)> {
        let read = "SELECT payment_id, amount, currency, status, outcome_unknown, attempts, provider_reference, \
                    CASE WHEN submitted_at IS NULL THEN 0 ELSE 1 END AS submitted FROM refunds WHERE store_id = $1 AND id = $2";
        let missing = || err("not_found", "refund was not found");
        let mut tx = self.db.begin(ctx).await.map_err(internal)?;
        let row = sql::one(&tx, read, args![id]).await?.ok_or_else(missing)?;
        let (_, p) = locked(&tx, sql::id(&tx, &row, "payment_id")?).await?;
        let amount = sql::money(&tx, &row, "amount", sql::currency(&row)?)?;
        if p.provider == crate::store_credit::PROVIDER {
            let settled = sql::exec(
                &tx,
                "UPDATE refunds SET status = 'completed', submitted_at = now(), attempts = attempts + 1, provider_reference = $3, \
                 updated_at = now() WHERE store_id = $1 AND id = $2 AND status = 'requested'",
                args![id, id.to_string()],
            )
            .await?;
            if settled == 1 {
                let source = sql::one(&tx, "SELECT store_credit_id FROM payments WHERE store_id = $1 AND id = $2", args![p.id])
                    .await?
                    .ok_or_else(not_found)?;
                let draw = crate::store_credit::draw_of(sql::id(&tx, &source, "store_credit_id")?, amount);
                ports.pricing.store_credit_credit(&mut tx, &draw, p.id, id).await?;
                ports.order.refresh_payment_status(&mut tx, p.order).await?;
                ports.fulfillment.refund_settled(&mut tx, id).await?;
            }
            let status = sql::get(&sql::one(&tx, read, args![id]).await?.ok_or_else(missing)?, "status")?;
            tx.commit().await.map_err(internal)?;
            return Ok((amount, status, false));
        }
        // Each retry waits as many minutes as attempts were made, whichever queued job runs first.
        let due = match tx.dialect() {
            Dialect::Postgres => "updated_at <= now() - attempts * interval '1 minute' + interval '5 seconds'",
            Dialect::Sqlite => "updated_at <= datetime('now', '-' || attempts || ' minutes', '+5 seconds')",
        };
        let sent = sql::exec(
            &tx,
            &format!(
                "UPDATE refunds SET submitted_at = now(), attempts = attempts + 1, updated_at = now() WHERE store_id = $1 AND id = $2 \
                 AND status = 'requested' AND submitted_at IS NULL AND (attempts = 0 OR {due})"
            ),
            args![id],
        )
        .await?;
        let mut row = sql::one(&tx, read, args![id]).await?.ok_or_else(missing)?;
        tx.commit().await.map_err(internal)?;
        if sent == 0 {
            // Another runner may be waiting on the provider; give it a moment to finish.
            for _ in 0..40 {
                let in_flight = sql::get::<String>(&row, "status")? == "requested"
                    && sql::get::<i32>(&row, "submitted")? != 0
                    && !sql::flag(&row, "outcome_unknown")?
                    && sql::get::<Option<String>>(&row, "provider_reference")?.is_none();
                if !in_flight {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                let tx = self.db.begin_read(ctx).await.map_err(internal)?;
                row = sql::one(&tx, read, args![id]).await?.ok_or_else(missing)?;
                tx.commit().await.map_err(internal)?;
            }
            return Ok((amount, sql::get(&row, "status")?, sql::flag(&row, "outcome_unknown")?));
        }
        let attempts: i32 = sql::get(&row, "attempts")?;

        let result = match self.modify(ctx, &p, "refund", id, Some(amount)).await {
            Some(result) => result,
            None if attempts < REFUND_ATTEMPTS => {
                // The provider did not act, so the same refund is sent again later.
                let mut tx = self.db.begin(ctx).await.map_err(internal)?;
                lock_order(&tx, p.order).await?;
                let released = sql::exec(
                    &tx,
                    "UPDATE refunds SET submitted_at = NULL, updated_at = now() WHERE store_id = $1 AND id = $2 \
                     AND status = 'requested' AND attempts = $3",
                    args![id, Some(attempts)],
                )
                .await?;
                if released == 1 {
                    queue_refunds(&mut tx, &[id], attempts).await?;
                }
                tx.commit().await.map_err(internal)?;
                return Ok((amount, "requested".into(), false));
            }
            None => ProviderResult::failed("provider_unavailable", "provider is unavailable"),
        };
        let status = match result.outcome {
            Outcome::Succeeded => "completed",
            Outcome::Failed => "failed",
            Outcome::Requested | Outcome::Unknown => "requested",
        };
        let unknown = result.outcome == Outcome::Unknown;
        let mut tx = self.db.begin(ctx).await.map_err(internal)?;
        lock_order(&tx, p.order).await?;
        sql::exec(
            &tx,
            "UPDATE refunds SET status = $3, outcome_unknown = $4, provider_reference = $5, failure_message = $6, \
             updated_at = now() WHERE store_id = $1 AND id = $2 AND status = 'requested'",
            args![
                id,
                status,
                unknown,
                result.pending_reference(),
                &result.failure_message,
            ],
        )
        .await?;
        ports.order.refresh_payment_status(&mut tx, p.order).await?;
        if status == "completed" || status == "failed" {
            ports.fulfillment.refund_settled(&mut tx, id).await?;
        }
        tx.commit().await.map_err(internal)?;
        Ok((amount, status.into(), unknown))
    }

    pub(crate) async fn run_refunds(&self, ctx: &TenantContext, ports: &Ports, refunds: &[Uuid]) -> Res<RefundOutcome> {
        let mut out = RefundOutcome::default();
        let (mut completed, mut requested, mut currency) = (Decimal::ZERO, Decimal::ZERO, None);
        for id in refunds {
            let (amount, status, unknown) = self.execute_refund(ctx, ports, *id).await?;
            currency = Some(amount.currency);
            out.unknown |= unknown;
            match status.as_str() {
                "completed" => completed += amount.amount,
                "requested" => requested += amount.amount,
                _ => out.failed.push(*id),
            }
        }
        if let Some(currency) = currency {
            out.completed = sql::amount(Money { amount: completed, currency });
            out.requested = sql::amount(Money { amount: requested, currency });
        }
        Ok(out)
    }

    pub(crate) async fn settle(&self, ctx: &TenantContext, ports: &Ports, order: Uuid) -> Res<()> {
        let tx = self.db.begin(ctx).await.map_err(internal)?;
        let found = match lock_order(&tx, order).await {
            Ok(found) => found,
            Err(e) if e.code == "not_found" => return Ok(()),
            Err(e) => return Err(e),
        };
        let payments = if found.status == "canceled" { of_order(&tx, order).await? } else { Vec::new() };
        tx.commit().await.map_err(internal)?;
        let mut failure = None;
        for p in payments {
            let held = match p.status.as_str() {
                "checkout" | "pending" => true,
                "failed" => p.operation.as_deref() == Some("capture"),
                "processing" if !p.unknown => {
                    failure.get_or_insert(in_progress());
                    false
                }
                _ => false,
            };
            if held && let Err(e) = self.void_payment(ctx, ports, p.id).await {
                failure.get_or_insert(e);
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

/// Tell operators that a payment needs staff review.
pub(crate) async fn report_review(tx: &mut Tx, payment: Uuid, reason: &str) -> Res<()> {
    tracing::warn!(store_id = %tx.store_id(), payment_id = %payment, reason, "payment needs review");
    tx.emit("payment.review_required", &json!({ "payment_id": payment, "reason": reason }).to_string())
        .await
        .map_err(internal)?;
    Ok(())
}

async fn flag_all(tx: &mut Tx, filter: &str, args: Vec<sql::Arg>, set: &str, reason: &str) -> Res<()> {
    let rows = sql::all(tx, &format!("SELECT p.id FROM payments p WHERE p.store_id = $1 AND {filter} ORDER BY p.id"), args).await?;
    for row in rows {
        let id = sql::id(tx, &row, "id")?;
        let flagged = sql::exec(
            tx,
            &format!("UPDATE payments SET {set}needs_review = TRUE, updated_at = now() WHERE store_id = $1 AND id = $2 AND NOT needs_review"),
            args![id],
        )
        .await?;
        if flagged == 1 {
            report_review(tx, id, reason).await?;
        }
    }
    Ok(())
}

/// Release abandoned unsent claims and flag operations whose outcome stayed unknown.
pub async fn flag_stale_operations(db: &ecom_kernel::Db, ctx: &TenantContext, ports: &Ports) -> Res<()> {
    let tx = db.begin_read(ctx).await.map_err(internal)?;
    let (cutoff, unreturned) = match tx.dialect() {
        Dialect::Postgres => ("now() - interval '10 minutes'", "now() - interval '30 minutes'"),
        Dialect::Sqlite => ("datetime('now', '-10 minutes')", "datetime('now', '-30 minutes')"),
    };
    let stale = format!(
        "p.status = 'processing' AND NOT p.needs_review AND COALESCE(p.operation_started_at, p.updated_at) <= {cutoff}"
    );
    let rows = sql::all(
        &tx,
        &format!(
            "SELECT DISTINCT p.order_id FROM payments p WHERE p.store_id = $1 AND p.order_id IS NOT NULL \
             AND ({} OR ({stale})) ORDER BY p.order_id",
            unsent(&tx)
        ),
        vec![],
    )
    .await?;
    let orders = rows.iter().map(|row| sql::id(&tx, row, "order_id")).collect::<Res<Vec<_>>>()?;
    tx.commit().await.map_err(internal)?;
    for order in orders {
        let mut tx = db.begin(ctx).await.map_err(internal)?;
        // Locking releases the order's abandoned unsent claims.
        match lock_order(&tx, order).await {
            Ok(_) => {}
            Err(e) if e.code == "not_found" => continue,
            Err(e) => return Err(e),
        }
        flag_all(&mut tx, &format!("p.order_id = $2 AND {stale}"), args![order], "outcome_unknown = TRUE, ", "stale_operation").await?;
        ports.order.refresh_payment_status(&mut tx, order).await?;
        tx.commit().await.map_err(internal)?;
    }
    let mut tx = db.begin(ctx).await.map_err(internal)?;
    sql::all(
        &tx,
        &format!("SELECT p.id FROM payments p WHERE p.store_id = $1 AND p.cart_id IS NOT NULL AND {stale} ORDER BY p.id FOR UPDATE"),
        vec![],
    )
    .await?;
    flag_all(&mut tx, &format!("p.cart_id IS NOT NULL AND {stale}"), vec![], "outcome_unknown = TRUE, ", "stale_operation").await?;
    // The return job has given up by now.
    let left = format!(
        "p.unapplied_at <= {unreturned} AND p.status = 'void' AND p.voided_at IS NULL AND NOT p.needs_review"
    );
    sql::all(&tx, &format!("SELECT p.id FROM payments p WHERE p.store_id = $1 AND {left} ORDER BY p.id FOR UPDATE"), vec![]).await?;
    flag_all(&mut tx, &left, vec![], "", "unreturned_payment").await?;
    sql::exec(
        &tx,
        &format!(
            "UPDATE refunds SET outcome_unknown = TRUE, updated_at = now() WHERE store_id = $1 AND status = 'requested' \
             AND NOT outcome_unknown AND provider_reference IS NULL AND submitted_at <= {cutoff}"
        ),
        vec![],
    )
    .await?;
    tx.commit().await.map_err(internal)
}

/// Apply a provider's later word on a capture, void, or refund of `method`. Returns whether it matched.
pub(crate) async fn modify_by_event(tx: &mut Tx, ports: &Ports, method: Uuid, event: &Value) -> Res<bool> {
    let action = event["action"].as_str().unwrap_or_default().replace('-', "_");
    let Some(reference) = crate::operations::clean(event["reference"].as_str(), 255) else { return Ok(false) };
    let fallback = crate::operations::clean(event["payment_reference"].as_str(), 255);
    let (kind, succeeded) = match action.rsplit_once('_') {
        Some((kind @ ("capture" | "void" | "refund"), "succeeded")) => (kind, true),
        Some((kind @ ("capture" | "void" | "refund"), "failed")) => (kind, false),
        _ => return Ok(false),
    };
    let child = match kind {
        "capture" => Some("payment_captures"),
        "refund" => Some("refunds"),
        _ => None,
    };
    let mut found = None;
    if let Some(table) = child {
        found = sql::one(
            tx,
            &format!(
                "SELECT c.id AS child, p.id FROM {table} c JOIN payments p ON p.store_id = c.store_id AND p.id = c.payment_id \
                 WHERE c.store_id = $1 AND p.payment_method_id = $2 AND c.provider_reference = $3"
            ),
            args![method, reference.as_str()],
        )
        .await?
        .map(|row| Ok::<_, WorkflowError>((sql::id(tx, &row, "id")?, Some(sql::id(tx, &row, "child")?))))
        .transpose()?;
    }
    if found.is_none() {
        let wanted = fallback.clone().unwrap_or_else(|| reference.clone());
        found = sql::one(
            tx,
            "SELECT id FROM payments WHERE store_id = $1 AND payment_method_id = $2 \
             AND provider_reference = $3 ORDER BY created_at DESC, id DESC LIMIT 1",
            args![method, wanted],
        )
        .await?
        .map(|row| Ok::<_, WorkflowError>((sql::id(tx, &row, "id")?, None)))
        .transpose()?;
    }
    let Some((id, matched)) = found else { return Ok(false) };
    let status = if succeeded { "completed" } else { "failed" };
    let owner = sql::one(tx, "SELECT cart_id FROM payments WHERE store_id = $1 AND id = $2", args![id]).await?.ok_or_else(not_found)?;
    if let Some(cart) = sql::opt_id(tx, &owner, "cart_id")? {
        crate::sessions::lock_owner(tx, cart).await?;
        let still = sql::one(
            tx,
            "SELECT id FROM payments WHERE store_id = $1 AND id = $2 AND cart_id = $3 AND unapplied_at IS NOT NULL",
            args![id, cart],
        )
        .await?;
        if still.is_some() {
            if kind != "refund" {
                return Ok(false);
            }
            let Some(refund) = refund_for(tx, id, matched).await? else { return Ok(false) };
            let changed = settle_refund(tx, refund, status, &reference).await?;
            if changed && !succeeded {
                flag_all(tx, "p.id = $2", args![id], "", "unapplied_refund_failed").await?;
            } else if changed {
                sql::exec(
                    tx,
                    "UPDATE payments SET voided_at = COALESCE(voided_at, now()), needs_review = FALSE, updated_at = now() \
                     WHERE store_id = $1 AND id = $2",
                    args![id],
                )
                .await?;
            }
            return Ok(true);
        }
        if load(tx, id).await.is_err() {
            return Ok(false);
        }
    }
    let (_, p) = locked(tx, id).await?;
    let data = crate::operations::object(&event["provider_data"]);
    let data = if data.as_object().is_some_and(|d| !d.is_empty()) { data } else { p.provider_data.clone() };
    let waiting = p.status == "processing" && p.operation.as_deref() == Some(kind) && p.sent;

    match kind {
        "refund" => {
            let Some(refund) = refund_for(tx, p.id, matched).await? else { return Ok(false) };
            settle_refund(tx, refund, status, &reference).await?;
        }
        "capture" if waiting => {
            let capture = p.operation_id.ok_or_else(not_found)?;
            let meant = match matched {
                Some(found) => found == capture,
                None => sql::one(
                    tx,
                    "SELECT id FROM payment_captures WHERE store_id = $1 AND id = $2 AND provider_reference IS NULL",
                    args![capture],
                )
                .await?
                .is_some(),
            };
            if !meant {
                return Ok(false);
            }
            let stamp = if succeeded { "captured_at = now(), " } else { "" };
            sql::exec(
                tx,
                &format!(
                    "UPDATE payments SET status = $3, outcome_unknown = FALSE, needs_review = FALSE, provider_data = $4, \
                     {stamp}updated_at = now() WHERE store_id = $1 AND id = $2"
                ),
                args![p.id, status, &data],
            )
            .await?;
            settle_capture(tx, capture, status, Some(reference), None).await?;
        }
        "capture" if !succeeded && p.status == "completed" && matched.is_some() => {
            sql::exec(
                tx,
                "UPDATE payments SET status = 'failed', previous_status = status, operation = 'capture', updated_at = now() \
                 WHERE store_id = $1 AND id = $2",
                args![p.id],
            )
            .await?;
            sql::exec(
                tx,
                "UPDATE payment_captures SET status = 'failed', updated_at = now() WHERE store_id = $1 AND id = $2 \
                 AND status = 'completed'",
                args![matched],
            )
            .await?;
        }
        "void" if waiting => {
            let previous = p.previous_status.clone().unwrap_or_else(|| "pending".into());
            let (next, stamp) = if succeeded { ("void", "voided_at = now(), ") } else { (previous.as_str(), "") };
            sql::exec(
                tx,
                &format!(
                    "UPDATE payments SET status = $3, operation = $4, outcome_unknown = FALSE, needs_review = FALSE, \
                     provider_data = $5, {stamp}updated_at = now() WHERE store_id = $1 AND id = $2"
                ),
                args![p.id, next, restored_operation(next, Some("void")), &data],
            )
            .await?;
        }
        _ => {}
    }
    ports.order.refresh_payment_status(tx, p.order).await?;
    Ok(true)
}

/// The refund an event names, or the lone sent refund that has no reference of its own.
async fn refund_for(tx: &Tx, payment: Uuid, matched: Option<Uuid>) -> Res<Option<Uuid>> {
    if matched.is_some() {
        return Ok(matched);
    }
    let rows = sql::all(
        tx,
        "SELECT id FROM refunds WHERE store_id = $1 AND payment_id = $2 AND status = 'requested' \
         AND submitted_at IS NOT NULL AND provider_reference IS NULL",
        args![payment],
    )
    .await?;
    let [row] = rows.as_slice() else { return Ok(None) };
    Ok(Some(sql::id(tx, row, "id")?))
}

async fn settle_refund(tx: &Tx, refund: Uuid, status: &str, reference: &str) -> Res<bool> {
    let changed = sql::exec(
        tx,
        "UPDATE refunds SET status = $3, outcome_unknown = FALSE, provider_reference = $4, updated_at = now() \
         WHERE store_id = $1 AND id = $2 AND (status = 'requested' OR (status = 'completed' AND $3 = 'failed'))",
        args![refund, status, reference],
    )
    .await?;
    Ok(changed == 1)
}

async fn settle_capture(tx: &Tx, id: Uuid, status: &str, reference: Option<String>, failure: Option<String>) -> Res<()> {
    // A failed attempt keeps no reference, so a retry may reuse the payment's.
    let reference = reference.filter(|_| status == "completed");
    sql::exec(
        tx,
        "UPDATE payment_captures SET status = $3, provider_reference = $4, failure_message = $5, updated_at = now() \
         WHERE store_id = $1 AND id = $2 AND status = 'requested'",
        args![id, status, reference, failure],
    )
    .await?;
    Ok(())
}
