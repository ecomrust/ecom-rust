//! Gift cards and store credit.

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use ecom_kernel::Tx;
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::WorkflowError;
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
            can_be_deleted: self.unused(),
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
         (SELECT COUNT(*) FROM gift_card_holds h WHERE h.store_id = gift_cards.store_id AND h.gift_card_id = gift_cards.id) AS holds",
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

pub async fn cancel_gift_card(tx: &mut Tx, card_id: Uuid) -> Result<GiftCard> {
    begin_write(tx).await?;
    let c = lock_card(tx, card_id).await?;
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

pub async fn destroy_gift_card(tx: &mut Tx, card_id: Uuid) -> Result<()> {
    begin_write(tx).await?;
    let c = lock_card(tx, card_id).await?;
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
        "id, customer_id, currency, amount, amount_used, amount_authorized, memo, originator_type, \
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

pub async fn destroy_store_credit(tx: &mut Tx, customer: Uuid, credit_id: Uuid) -> Result<()> {
    begin_write(tx).await?;
    let found = credit(tx, credit_id).await?;
    if found.deleted || found.from_gift_card() || found.customer != Some(customer) {
        return Err(err("not_found", "store credit was not found"));
    }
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
