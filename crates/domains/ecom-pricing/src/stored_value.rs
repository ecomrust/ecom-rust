//! Gift cards and store credit.

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use ecom_kernel::Tx;
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{HeldGiftCard, PurchaseRef, StoreCreditDraw, StoredValuePurchase, WorkflowError};
use ecom_types::{CurrencyCode, Money};
use rand::RngCore;
use rust_decimal::Decimal;
use sea_orm::QueryResult;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::promotions::{normalize_code, now, nullable, stamp, text};
use crate::sql::{
    Arg, Page, Paging, Query, Result, all, amount, args, begin_write, contains, count, db_err,
    exec, for_update, get, id, one, opt_id, ts,
};
use crate::{MoneyInput, currency_code, parse_money, store_currency};

/// A stored-value amount, as a decimal string or a money object.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum AmountInput {
    Plain(String),
    Money(MoneyInput),
}

fn positive(input: &AmountInput, currency: CurrencyCode) -> Result<Money> {
    let raw = match input {
        AmountInput::Plain(raw) => raw,
        AmountInput::Money(m) => {
            if let Some(given) = &m.currency
                && given.trim().to_ascii_uppercase() != currency.as_str()
            {
                return Err(WorkflowError::new("currency_mismatch", "currency must match the store currency"));
            }
            &m.amount
        }
    };
    parse_money(raw, currency)
        .ok()
        .filter(|m| m.amount > Decimal::ZERO)
        .ok_or_else(|| WorkflowError::invalid("amount", "must be a positive amount at the currency's decimals"))
}

fn stored(tx: &Tx, row: &QueryResult, col: &str, currency: CurrencyCode) -> Result<Money> {
    crate::sql::money(tx, row, col, currency)?.ok_or_else(|| db_err(format!("{col} is null")))
}

fn with(money: Money, amount: Decimal) -> Money {
    Money { amount: amount.normalize(), currency: money.currency }
}

fn err(code: &'static str, message: &str) -> WorkflowError {
    WorkflowError::new(code, message)
}

/// Events name the record only; gift card codes never leave in a payload.
async fn emit(tx: &mut Tx, resource: &str, action: &str, id: Uuid) -> Result<()> {
    tx.emit(&format!("{resource}.{action}"), &json!({ format!("{resource}_id"): id }).to_string())
        .await
        .map_err(db_err)?;
    Ok(())
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GiftCardInput {
    pub amount: Option<AmountInput>,
    #[serde(default, deserialize_with = "nullable")]
    pub code: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    pub expires_at: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    pub customer_id: Option<Option<Uuid>>,
}

#[derive(Clone, Debug)]
struct Card {
    id: Uuid,
    code: String,
    status: String,
    amount: Money,
    used: Money,
    customer: Option<Uuid>,
    expires_at: Option<String>,
    redeemed_at: Option<String>,
    holds: i64,
    spent: i64,
    created_at: String,
    updated_at: String,
}

impl Card {
    fn remaining(&self) -> Money {
        with(self.amount, self.amount.amount - self.used.amount)
    }

    fn expired(&self, now: &str) -> bool {
        self.status != "redeemed" && self.expires_at.as_deref().is_some_and(|end| end <= now)
    }

    fn unused(&self) -> bool {
        self.used.amount.is_zero() && self.holds == 0
    }

    /// Deleting a card releases an open hold, so only redeemed use keeps it.
    fn deletable(&self) -> bool {
        self.spent == 0 && (self.holds > 0 || self.used.amount.is_zero())
    }

    fn body(&self, now: &str) -> GiftCard {
        let expired = self.expired(now);
        let display = if expired && self.status != "canceled" { "expired".to_string() } else { self.status.clone() };
        GiftCard {
            id: self.id,
            code: self.code.clone(),
            status: self.status.clone(),
            display_status: display,
            currency: self.amount.currency.as_str().into(),
            amount: amount(self.amount),
            amount_used: amount(self.used),
            amount_remaining: amount(self.remaining()),
            customer_id: self.customer,
            expires_at: self.expires_at.clone(),
            expired,
            redeemed_at: self.redeemed_at.clone(),
            can_be_deleted: self.deletable(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            usage: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct GiftCard {
    pub id: Uuid,
    pub code: String,
    pub status: String,
    pub display_status: String,
    pub currency: String,
    pub amount: String,
    pub amount_used: String,
    pub amount_remaining: String,
    pub customer_id: Option<Uuid>,
    pub expires_at: Option<String>,
    pub expired: bool,
    pub redeemed_at: Option<String>,
    pub can_be_deleted: bool,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Vec<GiftCardUsage>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct GiftCardUsage {
    pub id: Uuid,
    pub cart_id: Option<Uuid>,
    pub order_id: Option<Uuid>,
    pub amount: String,
    pub status: String,
    pub created_at: String,
}

fn card_columns(tx: &Tx) -> String {
    format!(
        "id, code, status, currency, amount, amount_used, customer_id, {}, {}, {}, {}, \
         (SELECT COUNT(*) FROM gift_card_holds h WHERE h.store_id = gift_cards.store_id AND h.gift_card_id = gift_cards.id) AS holds, \
         (SELECT COUNT(*) FROM gift_card_holds h WHERE h.store_id = gift_cards.store_id AND h.gift_card_id = gift_cards.id \
          AND h.status = 'redeemed') AS spent",
        ts(tx, "expires_at"),
        ts(tx, "redeemed_at"),
        ts(tx, "created_at"),
        ts(tx, "updated_at"),
    )
}

fn read_card(tx: &Tx, r: &QueryResult) -> Result<Card> {
    let c = currency_code(&get::<String>(r, "currency")?)?;
    Ok(Card {
        id: id(r, "id")?,
        code: get(r, "code")?,
        status: get(r, "status")?,
        amount: stored(tx, r, "amount", c)?,
        used: stored(tx, r, "amount_used", c)?,
        customer: opt_id(r, "customer_id")?,
        expires_at: get(r, "expires_at")?,
        redeemed_at: get(r, "redeemed_at")?,
        holds: count(r, "holds")?,
        spent: count(r, "spent")?,
        created_at: get(r, "created_at")?,
        updated_at: get(r, "updated_at")?,
    })
}

async fn card(tx: &Tx, card: Uuid) -> Result<Card> {
    let row = one(tx, &format!("SELECT {} FROM gift_cards WHERE store_id = $1 AND id = $2", card_columns(tx)), args![card])
        .await?
        .ok_or_else(|| err("not_found", "gift card was not found"))?;
    read_card(tx, &row)
}

async fn lock_card(tx: &Tx, id: Uuid) -> Result<Card> {
    one(tx, &format!("SELECT id FROM gift_cards WHERE store_id = $1 AND id = $2{}", for_update(tx)), args![id]).await?;
    card(tx, id).await
}

fn expiry(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let at = match NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        Ok(day) if raw.len() == 10 => day.and_hms_opt(0, 0, 0).expect("midnight").and_utc(),
        _ => DateTime::parse_from_rfc3339(raw)
            .map_err(|_| WorkflowError::invalid("expires_at", "must be a date or an RFC 3339 timestamp"))?
            .with_timezone(&Utc),
    };
    let out = stamp(at);
    if out.len() != 24 || at.year() < 1 {
        return Err(WorkflowError::invalid("expires_at", "is out of range"));
    }
    Ok(out)
}

fn chosen_code(raw: Option<&str>) -> Result<Option<String>> {
    let Some(code) = raw.map(normalize_code).map(|c| text("code", &c, 64)).transpose()?.flatten() else {
        return Ok(None);
    };
    if !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(WorkflowError::invalid("code", "may hold only letters, digits, - and _"));
    }
    Ok(Some(code))
}

fn generated_code() -> String {
    let mut bytes = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn code_taken() -> WorkflowError {
    err("code_taken", "code is already used")
}

/// Whether a coupon already uses `code`; the shared code field would hide one of them.
async fn coupon_uses(tx: &Tx, code: &str) -> Result<bool> {
    Ok(one(tx, "SELECT id FROM promotions WHERE store_id = $1 AND code = $2", args![code]).await?.is_some())
}

pub(crate) async fn gift_card_uses(tx: &Tx, code: &str) -> Result<bool> {
    Ok(one(tx, "SELECT id FROM gift_cards WHERE store_id = $1 AND code = $2", args![code]).await?.is_some())
}

async fn lock_customer(tx: &mut Tx, ports: &Ports, customer: Uuid) -> Result<()> {
    match ports.customer.lock(tx, customer).await {
        Ok(_) => Ok(()),
        Err(e) if e.code == "not_found" => Err(WorkflowError::invalid("customer_id", "is not a customer")),
        Err(e) => Err(e),
    }
}

pub async fn list_gift_cards(tx: &Tx, search: &str, customer: Option<Uuid>, paging: Paging) -> Result<Page<GiftCard>> {
    let mut q = Query::new(format!("SELECT {} FROM gift_cards WHERE store_id = $1", card_columns(tx)));
    if let Some(pattern) = contains(search)? {
        let n = q.bind(pattern);
        q.sql.push_str(&format!(" AND lower(code) LIKE lower({n}) ESCAPE '!'"));
    }
    if let Some(customer) = customer {
        let n = q.bind(customer);
        q.sql.push_str(&format!(" AND customer_id = {n}"));
    }
    let now = now();
    crate::sql::page(tx, q, paging, |r| {
        let c = read_card(tx, r)?;
        Ok((c.id, c.body(&now)))
    })
    .await
}

pub async fn get_gift_card(tx: &Tx, card_id: Uuid) -> Result<GiftCard> {
    let c = card(tx, card_id).await?;
    let rows = all(
        tx,
        &format!(
            "SELECT id, cart_id, order_id, amount, status, {} FROM gift_card_holds WHERE store_id = $1 AND gift_card_id = $2 ORDER BY id DESC",
            ts(tx, "created_at")
        ),
        args![card_id],
    )
    .await?;
    let mut body = c.body(&now());
    body.usage = Some(
        rows.iter()
            .map(|r| {
                Ok(GiftCardUsage {
                    id: id(r, "id")?,
                    cart_id: opt_id(r, "cart_id")?,
                    order_id: opt_id(r, "order_id")?,
                    amount: amount(stored(tx, r, "amount", c.amount.currency)?),
                    status: get(r, "status")?,
                    created_at: get(r, "created_at")?,
                })
            })
            .collect::<Result<_>>()?,
    );
    Ok(body)
}

pub async fn create_gift_card(tx: &mut Tx, ports: &Ports, input: GiftCardInput) -> Result<GiftCard> {
    begin_write(tx).await?;
    let currency = store_currency(tx).await?;
    let value = positive(input.amount.as_ref().ok_or_else(|| WorkflowError::invalid("amount", "is required"))?, currency)?;
    let code = chosen_code(input.code.flatten().as_deref())?;
    let expires = input.expires_at.flatten().filter(|v| !v.trim().is_empty()).map(|v| expiry(&v)).transpose()?;
    let customer = input.customer_id.flatten();
    if let Some(customer) = customer {
        lock_customer(tx, ports, customer).await?;
    }
    let new = Uuid::now_v7();
    for _ in 0..5 {
        let candidate = code.clone().unwrap_or_else(generated_code);
        let inserted = if coupon_uses(tx, &candidate).await? {
            0
        } else {
            exec(
                tx,
                "INSERT INTO gift_cards (id, store_id, code, currency, amount, customer_id, expires_at, created_at, updated_at) \
                 VALUES ($2, $1, $3, $4, $5, $6, $7, now(), now()) ON CONFLICT (store_id, code) DO NOTHING",
                args![new, candidate, currency.as_str(), value, customer, Arg::Time(expires.clone())],
            )
            .await?
        };
        if inserted == 1 {
            emit(tx, "gift_card", "created", new).await?;
            return get_gift_card(tx, new).await;
        }
        if code.is_some() {
            break;
        }
    }
    Err(code_taken())
}

pub async fn update_gift_card(tx: &mut Tx, ports: &Ports, card_id: Uuid, input: GiftCardInput) -> Result<GiftCard> {
    begin_write(tx).await?;
    // Customers are locked before gift cards, as deleting a customer does.
    if let Some(Some(customer)) = input.customer_id {
        lock_customer(tx, ports, customer).await?;
    }
    let c = lock_card(tx, card_id).await?;
    if c.status == "canceled" {
        return Err(err("gift_card_canceled", "gift card is canceled"));
    }
    if !c.unused() {
        return Err(err("cannot_change_once_used", "gift card has been used"));
    }
    let value = match &input.amount {
        Some(v) => positive(v, c.amount.currency)?,
        None => c.amount,
    };
    let code = match &input.code {
        Some(raw) => chosen_code(raw.as_deref())?.unwrap_or_else(|| c.code.clone()),
        None => c.code.clone(),
    };
    let expires = match input.expires_at {
        Some(raw) => raw.filter(|v| !v.trim().is_empty()).map(|v| expiry(&v)).transpose()?,
        None => c.expires_at.clone(),
    };
    let customer = input.customer_id.unwrap_or(c.customer);
    if code != c.code && (coupon_uses(tx, &code).await? || gift_card_uses(tx, &code).await?) {
        return Err(code_taken());
    }
    exec(
        tx,
        "UPDATE gift_cards SET amount = $3, code = $4, expires_at = $5, customer_id = $6, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![card_id, value, code, Arg::Time(expires), customer],
    )
    .await
    .map_err(|e| {
        if e.message.contains("gift_cards_store_code") || e.message.contains("gift_cards.code") { code_taken() } else { e }
    })?;
    emit(tx, "gift_card", "updated", card_id).await?;
    get_gift_card(tx, card_id).await
}

pub async fn cancel_gift_card(tx: &mut Tx, ports: &Ports, card_id: Uuid) -> Result<GiftCard> {
    begin_write(tx).await?;
    let found = card(tx, card_id).await?;
    if found.status == "canceled" {
        return get_gift_card(tx, card_id).await;
    }
    if !found.deletable() {
        return Err(err("cannot_change_once_used", "gift card has been used"));
    }
    let c = lock_released(tx, ports, card_id).await?;
    if c.status == "canceled" {
        return get_gift_card(tx, card_id).await;
    }
    if !c.unused() {
        return Err(err("cannot_change_once_used", "gift card has been used"));
    }
    exec(tx, "UPDATE gift_cards SET status = 'canceled', updated_at = now() WHERE store_id = $1 AND id = $2", args![card_id]).await?;
    emit(tx, "gift_card", "canceled", card_id).await?;
    get_gift_card(tx, card_id).await
}

/// The cart whose open hold, on the cart or its draft, holds `card_id`.
async fn holder(tx: &Tx, card_id: Uuid) -> Result<Option<Uuid>> {
    let row = one(
        tx,
        "SELECT COALESCE(h.cart_id, o.cart_id) AS holder FROM gift_card_holds h \
         LEFT JOIN orders o ON o.store_id = h.store_id AND o.id = h.order_id \
         WHERE h.store_id = $1 AND h.gift_card_id = $2 AND h.status = 'held'",
        args![card_id],
    )
    .await?;
    match row {
        Some(r) => opt_id(&r, "holder"),
        None => Ok(None),
    }
}

pub(crate) async fn gift_card_holder(tx: &Tx, code: &str) -> Result<Option<Uuid>> {
    let code = normalize_code(code);
    if code.is_empty() || code.contains('\0') {
        return Ok(None);
    }
    match one(tx, "SELECT id FROM gift_cards WHERE store_id = $1 AND code = $2", args![code]).await? {
        Some(row) => holder(tx, id(&row, "id")?).await,
        None => Ok(None),
    }
}

fn moved() -> WorkflowError {
    err("concurrent_update", "the gift card was applied to another cart meanwhile")
}

/// Release an open hold, locking its cart before the card, and lock the card.
async fn lock_released(tx: &mut Tx, ports: &Ports, card_id: Uuid) -> Result<Card> {
    if let Some(cart) = holder(tx, card_id).await? {
        ports.cart.release_gift_card(tx, cart, card_id).await?;
    }
    let c = lock_card(tx, card_id).await?;
    if holder(tx, card_id).await?.is_some() {
        return Err(moved());
    }
    Ok(c)
}

pub async fn destroy_gift_card(tx: &mut Tx, ports: &Ports, card_id: Uuid) -> Result<()> {
    begin_write(tx).await?;
    let found = card(tx, card_id).await?;
    if !found.deletable() {
        return Err(err("cannot_destroy_used_gift_card", "gift card has been used"));
    }
    let c = lock_released(tx, ports, card_id).await?;
    if !c.unused() {
        return Err(err("cannot_destroy_used_gift_card", "gift card has been used"));
    }
    exec(tx, "DELETE FROM gift_cards WHERE store_id = $1 AND id = $2", args![card_id]).await?;
    emit(tx, "gift_card", "deleted", card_id).await
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreCreditInput {
    pub amount: AmountInput,
    pub memo: Option<String>,
}

#[derive(Clone, Debug)]
struct Credit {
    id: Uuid,
    customer: Option<Uuid>,
    amount: Money,
    used: Money,
    authorized: Money,
    memo: Option<String>,
    origin: Option<String>,
    origin_id: Option<Uuid>,
    deleted: bool,
    spent: bool,
    created_at: String,
    updated_at: String,
}

impl Credit {
    fn remaining(&self) -> Money {
        with(self.amount, self.amount.amount - self.used.amount - self.authorized.amount)
    }

    fn from_gift_card(&self) -> bool {
        self.origin.as_deref() == Some("gift_card")
    }

    fn editable(&self) -> bool {
        !self.spent && self.used.amount.is_zero() && self.authorized.amount.is_zero()
    }

    fn body(&self) -> StoreCredit {
        StoreCredit {
            id: self.id,
            customer_id: self.customer,
            currency: self.amount.currency.as_str().into(),
            amount: amount(self.amount),
            amount_used: amount(self.used),
            amount_remaining: amount(self.remaining()),
            memo: self.memo.clone(),
            editable: self.editable(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct StoreCredit {
    pub id: Uuid,
    pub customer_id: Option<Uuid>,
    pub currency: String,
    pub amount: String,
    pub amount_used: String,
    pub amount_remaining: String,
    pub memo: Option<String>,
    pub editable: bool,
    pub created_at: String,
    pub updated_at: String,
}

fn credit_columns(tx: &Tx) -> String {
    // A capture that was not voided marks the credit as used, even after a refund.
    format!(
        "id, customer_id, currency, amount, amount_used, amount_authorized, memo, originator_type, originator_id, \
         CASE WHEN deleted_at IS NULL THEN 0 ELSE 1 END AS deleted, \
         (SELECT COUNT(*) FROM store_credit_events e WHERE e.store_id = store_credits.store_id AND e.store_credit_id = store_credits.id \
          AND e.action = 'capture' AND NOT EXISTS (SELECT 1 FROM store_credit_events v WHERE v.store_id = e.store_id \
          AND v.authorization_code = e.authorization_code AND v.action = 'void')) AS spent, {}, {}",
        ts(tx, "created_at"),
        ts(tx, "updated_at"),
    )
}

fn read_credit(tx: &Tx, r: &QueryResult) -> Result<Credit> {
    let c = currency_code(&get::<String>(r, "currency")?)?;
    Ok(Credit {
        id: id(r, "id")?,
        customer: opt_id(r, "customer_id")?,
        amount: stored(tx, r, "amount", c)?,
        used: stored(tx, r, "amount_used", c)?,
        authorized: stored(tx, r, "amount_authorized", c)?,
        memo: get(r, "memo")?,
        origin: get(r, "originator_type")?,
        origin_id: opt_id(r, "originator_id")?,
        deleted: count(r, "deleted")? != 0,
        spent: count(r, "spent")? > 0,
        created_at: get(r, "created_at")?,
        updated_at: get(r, "updated_at")?,
    })
}

async fn credit(tx: &Tx, credit: Uuid) -> Result<Credit> {
    let row = one(tx, &format!("SELECT {} FROM store_credits WHERE store_id = $1 AND id = $2", credit_columns(tx)), args![credit])
        .await?
        .ok_or_else(|| err("not_found", "store credit was not found"))?;
    read_credit(tx, &row)
}

async fn lock_credit(tx: &Tx, id: Uuid) -> Result<Credit> {
    one(tx, &format!("SELECT id FROM store_credits WHERE store_id = $1 AND id = $2{}", for_update(tx)), args![id]).await?;
    credit(tx, id).await
}

const ISSUED: &str = "deleted_at IS NULL AND COALESCE(originator_type, '') <> 'gift_card'";

pub async fn list_store_credits(tx: &Tx, customer: Option<Uuid>, paging: Paging) -> Result<Page<StoreCredit>> {
    let mut q = Query::new(format!("SELECT {} FROM store_credits WHERE store_id = $1 AND {ISSUED}", credit_columns(tx)));
    if let Some(customer) = customer {
        let n = q.bind(customer);
        q.sql.push_str(&format!(" AND customer_id = {n}"));
    }
    crate::sql::page(tx, q, paging, |r| {
        let c = read_credit(tx, r)?;
        Ok((c.id, c.body()))
    })
    .await
}

async fn issued(tx: &Tx, customer: Uuid, currency: CurrencyCode) -> Result<Vec<Credit>> {
    all(
        tx,
        &format!("SELECT {} FROM store_credits WHERE store_id = $1 AND customer_id = $2 AND currency = $3 AND {ISSUED} ORDER BY id", credit_columns(tx)),
        args![customer, currency.as_str()],
    )
    .await?
    .iter()
    .map(|r| read_credit(tx, r))
    .collect()
}

async fn available(tx: &Tx, customer: Uuid, currency: CurrencyCode) -> Result<Money> {
    crate::discounts::sum(currency, issued(tx, customer, currency).await?.iter().map(Credit::remaining))
}

struct Event<'a> {
    action: &'a str,
    amount: Money,
    code: &'a str,
    payment: Option<Uuid>,
    refund: Option<Uuid>,
}

async fn record(tx: &Tx, c: &Credit, e: Event<'_>) -> Result<()> {
    let total = match c.customer {
        Some(customer) if !c.from_gift_card() => available(tx, customer, c.amount.currency).await?,
        _ => Money::zero(c.amount.currency),
    };
    exec(
        tx,
        "INSERT INTO store_credit_events (id, store_id, store_credit_id, action, currency, amount, authorization_code, \
         payment_id, refund_id, customer_total, created_at, updated_at) VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, $10, now(), now())",
        args![Uuid::now_v7(), c.id, e.action, e.amount.currency.as_str(), e.amount, e.code, e.payment, e.refund, total],
    )
    .await?;
    Ok(())
}

/// Issue store credit that settles a return. Repeating the same return returns the same credit.
pub async fn issue_refund_credit(tx: &mut Tx, req: &ecom_kernel::ports::dto::RefundCredit) -> Result<Uuid> {
    begin_write(tx).await?;
    let currency = currency_code(&req.currency)?;
    let value = parse_money(&req.amount, currency)
        .ok()
        .filter(|m| m.amount > Decimal::ZERO)
        .ok_or_else(|| WorkflowError::invalid("amount", "must be a positive amount at the currency's decimals"))?;
    let new = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO store_credits (id, store_id, customer_id, currency, amount, memo, originator_type, originator_id, refunded_order_id, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, 'return', $7, $8, now(), now())",
        args![new, req.customer, value.currency.as_str(), value, Option::<String>::None, req.record, req.order],
    )
    .await?;
    let c = credit(tx, new).await?;
    record(tx, &c, Event { action: "allocation", amount: value, code: &new.to_string(), payment: None, refund: None }).await?;
    emit(tx, "store_credit", "created", new).await?;
    Ok(new)
}

/// Store credit already issued against this order's returns.
pub async fn refund_credit_issued(tx: &Tx, order: Uuid) -> Result<ecom_kernel::ports::dto::MoneyAmount> {
    let row = one(
        tx,
        "SELECT currency FROM orders WHERE store_id = $1 AND id = $2",
        args![order],
    )
    .await?
    .ok_or_else(|| err("not_found", "order was not found"))?;
    let currency = currency_code(&text_col(&row, "currency")?)?;
    let rows = all(
        tx,
        "SELECT amount FROM store_credits WHERE store_id = $1 AND refunded_order_id = $2 AND deleted_at IS NULL",
        args![order],
    )
    .await?;
    let mut total = Money::zero(currency);
    for row in rows {
        total = total.checked_add(stored(tx, &row, "amount", currency)?).map_err(|e| db_err(e.to_string()))?;
    }
    Ok(ecom_kernel::ports::dto::MoneyAmount {
        amount: crate::sql::amount(total),
        currency: currency.as_str().to_string(),
    })
}

fn text_col(row: &QueryResult, col: &str) -> Result<String> {
    row.try_get("", col).map_err(db_err)
}

async fn insert_credit(tx: &Tx, customer: Option<Uuid>, value: Money, memo: Option<String>, gift_card: Option<Uuid>) -> Result<Credit> {
    let new = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO store_credits (id, store_id, customer_id, currency, amount, memo, originator_type, originator_id, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, $7, $8, now(), now())",
        args![new, customer, value.currency.as_str(), value, memo, gift_card.map(|_| "gift_card".to_string()), gift_card],
    )
    .await?;
    let c = credit(tx, new).await?;
    record(tx, &c, Event { action: "allocation", amount: value, code: &new.to_string(), payment: None, refund: None }).await?;
    Ok(c)
}

pub async fn create_store_credit(tx: &mut Tx, ports: &Ports, customer: Uuid, input: StoreCreditInput) -> Result<StoreCredit> {
    begin_write(tx).await?;
    let value = positive(&input.amount, store_currency(tx).await?)?;
    let memo = input.memo.as_deref().map(|m| text("memo", m, 500)).transpose()?.flatten();
    ports.customer.lock(tx, customer).await?;
    let c = insert_credit(tx, Some(customer), value, memo, None).await?;
    emit(tx, "store_credit", "created", c.id).await?;
    Ok(c.body())
}

pub async fn destroy_store_credit(tx: &mut Tx, ports: &Ports, customer: Uuid, credit_id: Uuid) -> Result<()> {
    begin_write(tx).await?;
    let found = credit(tx, credit_id).await?;
    if found.deleted || found.from_gift_card() || found.customer != Some(customer) {
        return Err(err("not_found", "store credit was not found"));
    }
    if !found.editable() {
        return Err(err("store_credit_in_use", "store credit has been used"));
    }
    ports.payment.invalidate_store_credit_draws(tx, ports, credit_id).await?;
    let c = lock_credit(tx, credit_id).await?;
    if c.deleted {
        return Err(err("not_found", "store credit was not found"));
    }
    if !c.editable() {
        return Err(err("store_credit_in_use", "store credit has been used"));
    }
    exec(tx, "UPDATE store_credits SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2", args![credit_id]).await?;
    emit(tx, "store_credit", "deleted", credit_id).await
}

/// Remove a deleted customer's store credit. Their gift cards are canceled and detached.
pub(crate) async fn remove_customer(tx: &mut Tx, customer: Uuid) -> Result<()> {
    begin_write(tx).await?;
    let cards = all(
        tx,
        &format!("SELECT id FROM gift_cards WHERE store_id = $1 AND customer_id = $2 ORDER BY id{}", for_update(tx)),
        args![customer],
    )
    .await?;
    for row in &cards {
        let card_id = id(row, "id")?;
        exec(
            tx,
            "UPDATE gift_cards SET customer_id = NULL, status = CASE WHEN status = 'redeemed' THEN status ELSE 'canceled' END, \
             updated_at = now() WHERE store_id = $1 AND id = $2",
            args![card_id],
        )
        .await?;
    }
    let credits = all(
        tx,
        &format!("SELECT id FROM store_credits WHERE store_id = $1 AND customer_id = $2 ORDER BY id{}", for_update(tx)),
        args![customer],
    )
    .await?;
    for row in &credits {
        let credit_id = id(row, "id")?;
        exec(tx, "DELETE FROM store_credit_events WHERE store_id = $1 AND store_credit_id = $2", args![credit_id]).await?;
        exec(tx, "DELETE FROM store_credits WHERE store_id = $1 AND id = $2", args![credit_id]).await?;
    }
    Ok(())
}

struct Hold {
    id: Uuid,
    card: Uuid,
    credit: Uuid,
    amount: Money,
    status: String,
}

async fn hold(tx: &Tx, owner: PurchaseRef) -> Result<Option<Hold>> {
    let (col, owner) = crate::discounts::owner(owner);
    let row = one(
        tx,
        &format!("SELECT id, gift_card_id, store_credit_id, currency, amount, status FROM gift_card_holds WHERE store_id = $1 AND {col} = $2"),
        args![owner],
    )
    .await?;
    row.map(|r| {
        Ok(Hold {
            id: id(&r, "id")?,
            card: id(&r, "gift_card_id")?,
            credit: id(&r, "store_credit_id")?,
            amount: stored(tx, &r, "amount", currency_code(&get::<String>(&r, "currency")?)?)?,
            status: get(&r, "status")?,
        })
    })
    .transpose()
}

fn draw(credit: Uuid, value: Money) -> StoreCreditDraw {
    StoreCreditDraw { store_credit: credit, amount: amount(value), currency: value.currency.as_str().into() }
}

fn drawn(d: &StoreCreditDraw) -> Result<Money> {
    crate::discounts::read_money(&d.amount, currency_code(&d.currency)?)
}

fn total_of(p: &StoredValuePurchase) -> Result<Money> {
    crate::discounts::read_money(&p.total, currency_code(&p.currency)?)
}

fn lesser(a: Money, b: Money) -> Money {
    with(a, a.amount.min(b.amount))
}

async fn set_used(tx: &Tx, c: &Card, used: Decimal) -> Result<()> {
    exec(tx, "UPDATE gift_cards SET amount_used = $3, updated_at = now() WHERE store_id = $1 AND id = $2", args![c.id, with(c.amount, used)]).await?;
    Ok(())
}

pub(crate) async fn apply_gift_card(tx: &mut Tx, p: &StoredValuePurchase, code: &str, shopper: Option<Uuid>) -> Result<Option<StoreCreditDraw>> {
    let code = normalize_code(code);
    if code.is_empty() || code.contains('\0') {
        return Ok(None);
    }
    begin_write(tx).await?;
    let Some(row) = one(tx, "SELECT id FROM gift_cards WHERE store_id = $1 AND code = $2", args![code.clone()]).await? else {
        return Ok(None);
    };
    let c = lock_card(tx, id(&row, "id")?).await?;
    if c.code != code {
        return Ok(None);
    }
    if let Some(held) = hold(tx, PurchaseRef::Cart(p.cart)).await? {
        if held.card == c.id {
            return Ok(Some(draw(held.credit, held.amount)));
        }
        return Err(err("gift_card_already_applied", "another gift card is applied"));
    }
    if let Some(owner) = c.customer {
        match shopper {
            None => return Err(err("gift_card_customer_not_logged_in", "sign in to use this gift card")),
            Some(s) if s != owner || p.customer != Some(owner) => {
                return Err(err("gift_card_mismatched_customer", "gift card belongs to another customer"));
            }
            Some(_) => {}
        }
    }
    let total = total_of(p)?;
    if total.currency != c.amount.currency {
        return Err(err("gift_card_mismatched_currency", "gift card currency differs"));
    }
    match c.status.as_str() {
        "canceled" => return Err(err("gift_card_canceled", "gift card is canceled")),
        "redeemed" => return Err(err("gift_card_already_redeemed", "gift card is redeemed")),
        _ if c.expired(&now()) => return Err(err("gift_card_expired", "gift card has expired")),
        _ => {}
    }
    if one(tx, "SELECT id FROM gift_card_holds WHERE store_id = $1 AND gift_card_id = $2 AND status = 'held'", args![c.id]).await?.is_some() {
        // The caller releases another cart's hold before this lock.
        return Err(moved());
    }
    let left = c.remaining();
    if left.amount <= Decimal::ZERO {
        return Err(err("gift_card_no_amount_remaining", "gift card has no balance"));
    }
    if total.amount <= Decimal::ZERO {
        return Err(err("nothing_owed", "nothing is owed"));
    }
    let value = lesser(left, total);
    let drawn = insert_credit(tx, p.customer, value, None, Some(c.id)).await?;
    set_used(tx, &c, c.used.amount + value.amount).await?;
    exec(
        tx,
        "INSERT INTO gift_card_holds (id, store_id, cart_id, gift_card_id, store_credit_id, currency, amount, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, $7, now(), now())",
        args![Uuid::now_v7(), p.cart, c.id, drawn.id, value.currency.as_str(), value],
    )
    .await?;
    Ok(Some(draw(drawn.id, value)))
}

async fn release_hold(tx: &Tx, c: &Card, h: &Hold) -> Result<()> {
    lock_credit(tx, h.credit).await?;
    set_used(tx, c, c.used.amount - h.amount.amount).await?;
    exec(tx, "DELETE FROM gift_card_holds WHERE store_id = $1 AND id = $2", args![h.id]).await?;
    exec(tx, "UPDATE store_credits SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2", args![h.credit]).await?;
    Ok(())
}

pub(crate) async fn remove_gift_card(tx: &mut Tx, cart: Uuid, code: Option<&str>) -> Result<bool> {
    begin_write(tx).await?;
    let Some(h) = hold(tx, PurchaseRef::Cart(cart)).await? else { return Ok(false) };
    let c = lock_card(tx, h.card).await?;
    if code.is_some_and(|code| normalize_code(code) != c.code) {
        return Ok(false);
    }
    release_hold(tx, &c, &h).await?;
    Ok(true)
}

pub(crate) async fn held_gift_card(tx: &Tx, owner: PurchaseRef) -> Result<Option<HeldGiftCard>> {
    let filter = match owner {
        PurchaseRef::Cart(_) => "(h.cart_id = $2 OR h.order_id IN (SELECT o.id FROM orders o WHERE o.store_id = $1 AND o.cart_id = $2))",
        PurchaseRef::Order(_) => "h.order_id = $2",
    };
    let row = one(
        tx,
        &format!(
            "SELECT g.id, g.code, g.customer_id, h.store_credit_id FROM gift_card_holds h \
             JOIN gift_cards g ON g.store_id = h.store_id AND g.id = h.gift_card_id WHERE h.store_id = $1 AND {filter}"
        ),
        args![crate::discounts::owner(owner).1],
    )
    .await?;
    row.map(|r| {
        Ok(HeldGiftCard { id: id(&r, "id")?, code: get(&r, "code")?, store_credit: id(&r, "store_credit_id")?, customer: opt_id(&r, "customer_id")? })
    })
    .transpose()
}

pub(crate) async fn resize_gift_card(tx: &mut Tx, p: &StoredValuePurchase) -> Result<Option<Vec<StoreCreditDraw>>> {
    begin_write(tx).await?;
    let Some(h) = hold(tx, PurchaseRef::Cart(p.cart)).await? else { return Ok(None) };
    let c = lock_card(tx, h.card).await?;
    let total = total_of(p)?;
    let unusable = total.amount <= Decimal::ZERO
        || total.currency != c.amount.currency
        || c.status == "canceled"
        || c.expired(&now())
        || c.customer.is_some_and(|owner| p.customer != Some(owner));
    if unusable {
        release_hold(tx, &c, &h).await?;
        return Ok(Some(Vec::new()));
    }
    let value = lesser(with(c.amount, c.remaining().amount + h.amount.amount), total);
    if value.amount != h.amount.amount {
        lock_credit(tx, h.credit).await?;
        set_used(tx, &c, c.used.amount - h.amount.amount + value.amount).await?;
        exec(tx, "UPDATE store_credits SET amount = $3, updated_at = now() WHERE store_id = $1 AND id = $2", args![h.credit, value]).await?;
        exec(
            tx,
            "UPDATE store_credit_events SET amount = $3, updated_at = now() WHERE store_id = $1 AND store_credit_id = $2 AND action = 'allocation'",
            args![h.credit, value],
        )
        .await?;
        exec(tx, "UPDATE gift_card_holds SET amount = $3, updated_at = now() WHERE store_id = $1 AND id = $2", args![h.id, value]).await?;
    }
    Ok(Some(vec![draw(h.credit, value)]))
}

pub(crate) async fn plan_store_credit(tx: &mut Tx, p: &StoredValuePurchase) -> Result<Vec<StoreCreditDraw>> {
    let Some(customer) = p.customer else { return Ok(Vec::new()) };
    let total = total_of(p)?;
    let mut budget = total.amount;
    let mut out = Vec::new();
    for c in issued(tx, customer, total.currency).await? {
        let take = c.remaining().amount.min(budget);
        if take > Decimal::ZERO {
            out.push(draw(c.id, with(total, take)));
            budget -= take;
        }
    }
    Ok(out)
}

fn insufficient() -> WorkflowError {
    err("insufficient_store_credit", "store credit no longer covers this payment")
}

/// Lock a credit, and the gift card behind it first.
async fn lock_source(tx: &Tx, credit_id: Uuid) -> Result<(Credit, Option<Card>)> {
    let found = credit(tx, credit_id).await.map_err(|e| if e.code == "not_found" { insufficient() } else { e })?;
    let card = match found.origin_id {
        Some(card) if found.from_gift_card() => Some(lock_card(tx, card).await?),
        _ => None,
    };
    Ok((lock_credit(tx, credit_id).await?, card))
}

fn covers(c: &Credit, value: Money) -> Result<()> {
    if c.deleted || c.amount.currency != value.currency || c.remaining().amount < value.amount {
        return Err(insufficient());
    }
    Ok(())
}

pub(crate) async fn check_store_credit(tx: &mut Tx, draws: &[StoreCreditDraw]) -> Result<()> {
    begin_write(tx).await?;
    let mut sorted: Vec<&StoreCreditDraw> = draws.iter().collect();
    sorted.sort_by_key(|d| d.store_credit);
    for d in sorted {
        let (c, card) = lock_source(tx, d.store_credit).await?;
        covers(&c, drawn(d)?)?;
        if let Some(card) = card
            && (card.status == "canceled" || card.expired(&now()))
        {
            return Err(insufficient());
        }
    }
    Ok(())
}

pub(crate) async fn move_hold(tx: &Tx, from: PurchaseRef, to: PurchaseRef) -> Result<()> {
    let (src, src_id) = crate::discounts::owner(from);
    let (dst, dst_id) = crate::discounts::owner(to);
    exec(
        tx,
        &format!("UPDATE gift_card_holds SET {src} = NULL, {dst} = $3, updated_at = now() WHERE store_id = $1 AND {src} = $2 AND status = 'held'"),
        args![src_id, dst_id],
    )
    .await?;
    Ok(())
}

/// Set a card's status from what has been redeemed on it.
async fn restate(tx: &mut Tx, card_id: Uuid) -> Result<()> {
    let c = card(tx, card_id).await?;
    if c.status == "canceled" {
        return Ok(());
    }
    let rows = all(
        tx,
        "SELECT s.amount_used FROM gift_card_holds h JOIN store_credits s ON s.store_id = h.store_id AND s.id = h.store_credit_id \
         WHERE h.store_id = $1 AND h.gift_card_id = $2 AND h.status = 'redeemed'",
        args![card_id],
    )
    .await?;
    let mut redeemed = Decimal::ZERO;
    for r in &rows {
        redeemed += stored(tx, r, "amount_used", c.amount.currency)?.amount;
    }
    let status = if redeemed.is_zero() {
        "active"
    } else if redeemed >= c.amount.amount {
        "redeemed"
    } else {
        "partially_redeemed"
    };
    if status != c.status {
        let stamp = if status == "active" { "NULL" } else { "now()" };
        exec(tx, &format!("UPDATE gift_cards SET status = $3, redeemed_at = {stamp}, updated_at = now() WHERE store_id = $1 AND id = $2"), args![card_id, status]).await?;
        emit(tx, "gift_card", if status == "active" { "updated" } else { status }, card_id).await?;
    }
    Ok(())
}

pub(crate) async fn redeem_hold(tx: &mut Tx, order: Uuid) -> Result<()> {
    let Some(h) = hold(tx, PurchaseRef::Order(order)).await? else { return Ok(()) };
    if h.status == "redeemed" {
        return Ok(());
    }
    lock_card(tx, h.card).await?;
    exec(tx, "UPDATE gift_card_holds SET status = 'redeemed', updated_at = now() WHERE store_id = $1 AND id = $2", args![h.id]).await?;
    restate(tx, h.card).await
}

async fn set_spent(tx: &Tx, c: &Credit, used: Decimal) -> Result<()> {
    exec(tx, "UPDATE store_credits SET amount_used = $3, updated_at = now() WHERE store_id = $1 AND id = $2", args![c.id, with(c.amount, used)]).await?;
    Ok(())
}

async fn event_of(tx: &Tx, c: &Credit, payment: Uuid, action: &str) -> Result<Option<Money>> {
    let row = one(
        tx,
        "SELECT amount FROM store_credit_events WHERE store_id = $1 AND authorization_code = $2 AND action = $3",
        args![payment.to_string(), action],
    )
    .await?;
    row.map(|r| stored(tx, &r, "amount", c.amount.currency)).transpose()
}

pub(crate) async fn capture(tx: &mut Tx, d: &StoreCreditDraw, payment: Uuid) -> Result<String> {
    begin_write(tx).await?;
    let (c, card) = lock_source(tx, d.store_credit).await?;
    let code = payment.to_string();
    if event_of(tx, &c, payment, "capture").await?.is_some() {
        return Ok(code);
    }
    let value = drawn(d)?;
    covers(&c, value)?;
    if card.is_some_and(|card| card.status == "canceled" || card.expired(&now())) {
        return Err(insufficient());
    }
    set_spent(tx, &c, c.used.amount + value.amount).await?;
    record(tx, &c, Event { action: "capture", amount: value, code: &code, payment: Some(payment), refund: None }).await?;
    Ok(code)
}

pub(crate) async fn void(tx: &mut Tx, credit_id: Uuid, payment: Uuid) -> Result<()> {
    begin_write(tx).await?;
    let (c, _) = lock_source(tx, credit_id).await?;
    let Some(value) = event_of(tx, &c, payment, "capture").await? else { return Ok(()) };
    if event_of(tx, &c, payment, "void").await?.is_some() {
        return Ok(());
    }
    set_spent(tx, &c, c.used.amount - value.amount).await?;
    record(tx, &c, Event { action: "void", amount: value, code: &payment.to_string(), payment: Some(payment), refund: None }).await
}

pub(crate) async fn refund(tx: &mut Tx, d: &StoreCreditDraw, payment: Uuid, refund: Uuid) -> Result<()> {
    begin_write(tx).await?;
    let (c, card) = lock_source(tx, d.store_credit).await?;
    if one(tx, "SELECT id FROM store_credit_events WHERE store_id = $1 AND refund_id = $2", args![refund]).await?.is_some() {
        return Ok(());
    }
    let value = drawn(d)?;
    let captured = event_of(tx, &c, payment, "capture").await?.ok_or_else(insufficient)?;
    let code = payment.to_string();
    // The card or credit already holds this much of the capture. A refund marked
    // completed is settled; amount already put back and no longer covered by
    // another completed refund belongs to the retry and must not be credited again.
    let put_back = (captured.amount - c.used.amount).max(Decimal::ZERO);
    let mut settled = Decimal::ZERO;
    for r in all(
        tx,
        "SELECT amount FROM refunds WHERE store_id = $1 AND payment_id = $2 AND status = 'completed' AND id <> $3",
        args![payment, refund],
    )
    .await?
    {
        settled += stored(tx, &r, "amount", c.amount.currency)?.amount;
    }
    let uncovered = (put_back - settled).max(Decimal::ZERO);
    let restore = (value.amount - uncovered).max(Decimal::ZERO);
    if restore > c.used.amount {
        return Err(err("refund_amount_exceeds_balance", "refund exceeds the spent store credit"));
    }
    if restore > Decimal::ZERO {
        set_spent(tx, &c, c.used.amount - restore).await?;
        if let Some(card) = card {
            set_used(tx, &card, card.used.amount - restore).await?;
            restate(tx, card.id).await?;
        }
    }
    record(tx, &c, Event { action: "credit", amount: value, code: &code, payment: Some(payment), refund: Some(refund) }).await?;
    Ok(())
}
