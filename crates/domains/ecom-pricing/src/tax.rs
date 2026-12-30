//! Tax categories and rates, tax quotes through the tax provider, and stored tax lines.

use std::collections::{HashMap, HashSet};

use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{
    PurchaseRef, TaxDestination, TaxQuote, TaxRateInfo, TaxRequest, TaxTarget, WorkflowError,
};
use ecom_kernel::{ProviderCall, TenantContext, Tx};
use ecom_types::{CurrencyCode, Money, parse_canonical_amount};
use rust_decimal::Decimal;
use sea_orm::QueryResult;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::Pricing;
use crate::currency_code;
use crate::discounts::{money_err, owner, read_money};
use crate::promotions::{nullable, text};
use crate::sql::{
    Arg, Page, Paging, Query, Result, all, amount, args, begin_write, db_err, exec, flag,
    for_share, for_update, get, id, one, rate_text,
};

const PROVIDER: &str = "ecom.tax:internal";

#[derive(Clone, Debug, Serialize)]
pub struct TaxCategory {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub tax_code: Option<String>,
    pub is_default: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaxCategoryInput {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub description: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    pub tax_code: Option<Option<String>>,
    pub is_default: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TaxRate {
    pub id: Uuid,
    pub name: String,
    /// A decimal fraction, such as `0.0825`.
    pub rate: String,
    pub tax_category_id: Uuid,
    pub country_code: Option<String>,
    pub state_code: Option<String>,
    pub show_rate_in_label: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaxRateInput {
    pub name: Option<String>,
    pub rate: Option<String>,
    pub tax_category_id: Option<Uuid>,
    #[serde(default, deserialize_with = "nullable")]
    pub country_code: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    pub state_code: Option<Option<String>>,
    pub show_rate_in_label: Option<bool>,
}

fn missing(what: &str) -> WorkflowError {
    WorkflowError::new("not_found", format!("{what} was not found"))
}

pub(crate) fn required(field: &'static str, raw: Option<&str>, max: usize) -> Result<String> {
    text(field, raw.unwrap_or_default(), max)?
        .ok_or_else(|| WorkflowError::invalid(field, "is required"))
}

fn optional(field: &'static str, raw: Option<String>, max: usize) -> Result<Option<String>> {
    match raw {
        Some(raw) => text(field, &raw, max),
        None => Ok(None),
    }
}

fn country(raw: Option<String>) -> Result<Option<String>> {
    let Some(code) = optional("country_code", raw, 2)? else {
        return Ok(None);
    };
    if code.len() != 2 || !code.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(WorkflowError::invalid(
            "country_code",
            "must be a two-letter country code",
        ));
    }
    Ok(Some(code.to_ascii_uppercase()))
}

fn parse_rate(raw: &str) -> Result<Decimal> {
    let invalid = || {
        WorkflowError::invalid(
            "rate",
            "must be a fraction from 0 with at most five decimals",
        )
    };
    let rate = parse_canonical_amount(raw.trim())
        .map_err(|_| invalid())?
        .normalize();
    if rate < Decimal::ZERO || rate >= Decimal::ONE_THOUSAND || rate.scale() > 5 {
        return Err(invalid());
    }
    Ok(rate)
}

async fn name_free(tx: &Tx, table: &str, name: &str, except: Uuid) -> Result<()> {
    let taken = one(
        tx,
        &format!("SELECT id FROM {table} WHERE store_id = $1 AND lower(name) = lower($2) AND id <> $3 AND deleted_at IS NULL"),
        args![name, except],
    )
    .await?;
    match taken {
        Some(_) => Err(WorkflowError::new("name_taken", "name is already used")),
        None => Ok(()),
    }
}

/// The store's default tax category, created on first use.
pub async fn default_tax_category(tx: &Tx) -> Result<Uuid> {
    let find =
        "SELECT id FROM tax_categories WHERE store_id = $1 AND is_default AND deleted_at IS NULL";
    if let Some(row) = one(tx, find, vec![]).await? {
        return id(&row, "id");
    }
    exec(
        tx,
        "INSERT INTO tax_categories (id, store_id, name, is_default, created_at, updated_at) \
         VALUES ($2, $1, 'Default', $3, now(), now()) ON CONFLICT DO NOTHING",
        args![Uuid::now_v7(), true],
    )
    .await?;
    let row = one(tx, find, vec![])
        .await?
        .ok_or_else(|| db_err("default tax category is missing"))?;
    id(&row, "id")
}

/// Serialize tax configuration writes of one store on its default category.
async fn lock_taxes(tx: &Tx) -> Result<Uuid> {
    begin_write(tx).await?;
    default_tax_category(tx).await?;
    loop {
        // The default may move while this waits, so look again until a row is held.
        let row = one(
            tx,
            &format!("SELECT id FROM tax_categories WHERE store_id = $1 AND is_default AND deleted_at IS NULL{}", for_update(tx)),
            vec![],
        )
        .await?;
        if let Some(row) = row {
            return id(&row, "id");
        }
    }
}

fn category_columns(tx: &Tx) -> String {
    format!(
        "id, name, description, tax_code, is_default, {}, {}",
        crate::sql::ts(tx, "created_at"),
        crate::sql::ts(tx, "updated_at")
    )
}

fn read_category(row: &QueryResult) -> Result<TaxCategory> {
    Ok(TaxCategory {
        id: id(row, "id")?,
        name: get(row, "name")?,
        description: get(row, "description")?,
        tax_code: get(row, "tax_code")?,
        is_default: flag(row, "is_default")?,
        created_at: get(row, "created_at")?,
        updated_at: get(row, "updated_at")?,
    })
}

/// Live tax categories, creating the default one first. Needs a writable transaction.
pub async fn list_tax_categories(tx: &mut Tx, paging: Paging) -> Result<Page<TaxCategory>> {
    begin_write(tx).await?;
    default_tax_category(tx).await?;
    let q = Query::new(format!(
        "SELECT {} FROM tax_categories WHERE store_id = $1 AND deleted_at IS NULL",
        category_columns(tx)
    ));
    crate::sql::page(tx, q, paging, |row| {
        let c = read_category(row)?;
        Ok((c.id, c))
    })
    .await
}

pub async fn get_tax_category(tx: &Tx, category: Uuid) -> Result<TaxCategory> {
    let row = one(
        tx,
        &format!(
            "SELECT {} FROM tax_categories WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
            category_columns(tx)
        ),
        args![category],
    )
    .await?
    .ok_or_else(|| missing("tax category"))?;
    read_category(&row)
}

async fn save_category(
    tx: &Tx,
    current: TaxCategory,
    input: TaxCategoryInput,
    create: bool,
) -> Result<TaxCategory> {
    let mut c = current;
    if create || input.name.is_some() {
        c.name = required("name", input.name.as_deref(), 255)?;
    }
    if let Some(v) = input.description {
        c.description = optional("description", v, 2000)?;
    }
    if let Some(v) = input.tax_code {
        c.tax_code = optional("tax_code", v, 64)?;
    }
    if c.is_default && input.is_default == Some(false) {
        return Err(WorkflowError::new(
            "tax_category_default_required",
            "a store keeps one default tax category",
        ));
    }
    name_free(tx, "tax_categories", &c.name, c.id).await?;
    if input.is_default == Some(true) && !c.is_default {
        exec(
            tx,
            "UPDATE tax_categories SET is_default = $2, updated_at = now() WHERE store_id = $1 AND is_default AND deleted_at IS NULL",
            args![false],
        )
        .await?;
        c.is_default = true;
    }
    let sql = if create {
        "INSERT INTO tax_categories (id, store_id, name, description, tax_code, is_default, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, now(), now())"
    } else {
        "UPDATE tax_categories SET name = $3, description = $4, tax_code = $5, is_default = $6, updated_at = now() \
         WHERE store_id = $1 AND id = $2"
    };
    exec(
        tx,
        sql,
        args![c.id, c.name, c.description, c.tax_code, c.is_default],
    )
    .await?;
    get_tax_category(tx, c.id).await
}

pub async fn create_tax_category(tx: &mut Tx, input: TaxCategoryInput) -> Result<TaxCategory> {
    lock_taxes(tx).await?;
    let blank = TaxCategory {
        id: Uuid::now_v7(),
        name: String::new(),
        description: None,
        tax_code: None,
        is_default: false,
        created_at: String::new(),
        updated_at: String::new(),
    };
    save_category(tx, blank, input, true).await
}

pub async fn update_tax_category(
    tx: &mut Tx,
    category: Uuid,
    input: TaxCategoryInput,
) -> Result<TaxCategory> {
    lock_taxes(tx).await?;
    let current = get_tax_category(tx, category).await?;
    save_category(tx, current, input, false).await
}

pub async fn destroy_tax_category(tx: &mut Tx, ports: &Ports, category: Uuid) -> Result<()> {
    lock_taxes(tx).await?;
    if get_tax_category(tx, category).await?.is_default {
        return Err(WorkflowError::new(
            "cannot_delete_default_tax_category",
            "the default tax category cannot be deleted",
        ));
    }
    exec(tx, "UPDATE tax_categories SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2", args![category]).await?;
    exec(
        tx,
        "UPDATE tax_rates SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND tax_category_id = $2 AND deleted_at IS NULL",
        args![category],
    )
    .await?;
    ports.catalog_domain.clear_tax_category(tx, category).await
}

pub(crate) async fn tax_category_named(tx: &Tx, name: &str) -> Result<Option<Uuid>> {
    // A writer may name the default category before anyone listed tax categories.
    if !tx.is_read_only() {
        default_tax_category(tx).await?;
    }
    one(tx, "SELECT id FROM tax_categories WHERE store_id = $1 AND lower(name) = lower($2) AND deleted_at IS NULL ORDER BY id LIMIT 1", args![name])
        .await?
        .map(|row| id(&row, "id"))
        .transpose()
}

pub(crate) async fn tax_category_names(tx: &Tx) -> Result<HashMap<Uuid, String>> {
    // A writer may name the default category before anyone listed tax categories.
    if !tx.is_read_only() {
        default_tax_category(tx).await?;
    }
    all(tx, "SELECT id, name FROM tax_categories WHERE store_id = $1 AND deleted_at IS NULL", vec![])
        .await?
        .iter()
        .map(|row| Ok((id(row, "id")?, get(row, "name")?)))
        .collect()
}

pub(crate) async fn require_tax_category(tx: &Tx, category: Uuid) -> Result<()> {
    one(
        tx,
        &format!("SELECT id FROM tax_categories WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL{}", for_share(tx)),
        args![category],
    )
    .await?
    .map(|_| ())
    .ok_or_else(|| WorkflowError::invalid("tax_category_id", "is not a tax category"))
}

fn rate_columns(tx: &Tx) -> String {
    format!(
        "id, name, rate, tax_category_id, country_code, state_code, show_rate_in_label, {}, {}",
        crate::sql::ts(tx, "created_at"),
        crate::sql::ts(tx, "updated_at")
    )
}

fn read_rate(tx: &Tx, row: &QueryResult) -> Result<TaxRate> {
    Ok(TaxRate {
        id: id(row, "id")?,
        name: get(row, "name")?,
        rate: rate_text(crate::sql::rate(tx, row, "rate")?),
        tax_category_id: id(row, "tax_category_id")?,
        country_code: get(row, "country_code")?,
        state_code: get(row, "state_code")?,
        show_rate_in_label: flag(row, "show_rate_in_label")?,
        created_at: get(row, "created_at")?,
        updated_at: get(row, "updated_at")?,
    })
}

pub async fn list_tax_rates(
    tx: &Tx,
    category: Option<Uuid>,
    paging: Paging,
) -> Result<Page<TaxRate>> {
    let mut q = Query::new(format!(
        "SELECT {} FROM tax_rates WHERE store_id = $1 AND deleted_at IS NULL",
        rate_columns(tx)
    ));
    if let Some(category) = category {
        let n = q.bind(category);
        q.sql.push_str(&format!(" AND tax_category_id = {n}"));
    }
    crate::sql::page(tx, q, paging, |row| {
        let r = read_rate(tx, row)?;
        Ok((r.id, r))
    })
    .await
}

pub async fn get_tax_rate(tx: &Tx, rate: Uuid) -> Result<TaxRate> {
    let row = one(
        tx,
        &format!(
            "SELECT {} FROM tax_rates WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
            rate_columns(tx)
        ),
        args![rate],
    )
    .await?
    .ok_or_else(|| missing("tax rate"))?;
    read_rate(tx, &row)
}

async fn save_rate(tx: &Tx, mut r: TaxRate, input: TaxRateInput, create: bool) -> Result<TaxRate> {
    if create || input.name.is_some() {
        r.name = required("name", input.name.as_deref(), 255)?;
    }
    if create || input.rate.is_some() {
        r.rate = rate_text(parse_rate(input.rate.as_deref().unwrap_or_default())?);
    }
    if let Some(category) = input.tax_category_id {
        require_tax_category(tx, category).await?;
        r.tax_category_id = category;
    }
    if let Some(v) = input.country_code {
        r.country_code = country(v)?;
    }
    if let Some(v) = input.state_code {
        r.state_code = optional("state_code", v, 64)?.map(|s| s.to_uppercase());
    }
    if r.state_code.is_some() && r.country_code.is_none() {
        return Err(WorkflowError::invalid("state_code", "needs a country_code"));
    }
    if let Some(v) = input.show_rate_in_label {
        r.show_rate_in_label = v;
    }
    name_free(tx, "tax_rates", &r.name, r.id).await?;
    let sql = if create {
        "INSERT INTO tax_rates (id, store_id, name, rate, tax_category_id, country_code, state_code, show_rate_in_label, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, $7, $8, now(), now())"
    } else {
        "UPDATE tax_rates SET name = $3, rate = $4, tax_category_id = $5, country_code = $6, state_code = $7, \
         show_rate_in_label = $8, updated_at = now() WHERE store_id = $1 AND id = $2"
    };
    let rate = Arg::Rate(parse_rate(&r.rate)?);
    exec(
        tx,
        sql,
        args![
            r.id,
            r.name,
            rate,
            r.tax_category_id,
            r.country_code,
            r.state_code,
            r.show_rate_in_label
        ],
    )
    .await?;
    get_tax_rate(tx, r.id).await
}

pub async fn create_tax_rate(tx: &mut Tx, input: TaxRateInput) -> Result<TaxRate> {
    let default = lock_taxes(tx).await?;
    let blank = TaxRate {
        id: Uuid::now_v7(),
        name: String::new(),
        rate: String::new(),
        tax_category_id: default,
        country_code: None,
        state_code: None,
        show_rate_in_label: true,
        created_at: String::new(),
        updated_at: String::new(),
    };
    save_rate(tx, blank, input, true).await
}

pub async fn update_tax_rate(tx: &mut Tx, rate: Uuid, input: TaxRateInput) -> Result<TaxRate> {
    lock_taxes(tx).await?;
    let current = get_tax_rate(tx, rate).await?;
    save_rate(tx, current, input, false).await
}

pub async fn destroy_tax_rate(tx: &mut Tx, rate: Uuid) -> Result<()> {
    lock_taxes(tx).await?;
    let n = exec(
        tx,
        "UPDATE tax_rates SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![rate],
    )
    .await?;
    if n == 0 {
        return Err(missing("tax rate"));
    }
    Ok(())
}

async fn matching_rates(
    tx: &Tx,
    dest: &TaxDestination,
    categories: &[Uuid],
) -> Result<Vec<TaxRateInfo>> {
    let country = dest.country_code.trim().to_ascii_uppercase();
    let state = dest.state_code.as_deref().map(|s| s.trim().to_uppercase());
    let mut out = Vec::new();
    for chunk in categories.chunks(500) {
        let mut q = Query::new(
            "SELECT id, name, rate, tax_category_id, state_code, show_rate_in_label FROM tax_rates WHERE store_id = $1 AND deleted_at IS NULL",
        );
        let list = q.ids(chunk);
        let c = q.bind(country.as_str());
        q.sql.push_str(&format!(
            " AND tax_category_id IN ({list}) AND (country_code IS NULL OR country_code = {c})"
        ));
        match &state {
            Some(state) => {
                let s = q.bind(state.as_str());
                q.sql
                    .push_str(&format!(" AND (state_code IS NULL OR state_code = {s})"));
            }
            None => q.sql.push_str(" AND state_code IS NULL"),
        }
        q.sql.push_str(" ORDER BY id");
        for row in all(tx, &q.sql, q.args).await? {
            let rate = crate::sql::rate(tx, &row, "rate")?;
            let name: String = get(&row, "name")?;
            // The provider copies this name into the tax line's label.
            let name = if flag(&row, "show_rate_in_label")? {
                let percent = format!(" {}%", rate_text(rate * Decimal::ONE_HUNDRED));
                let kept: String = name.chars().take(255 - percent.len()).collect();
                kept + &percent
            } else {
                name
            };
            out.push(TaxRateInfo {
                id: id(&row, "id")?,
                name,
                rate: rate_text(rate),
                tax_category_id: Some(id(&row, "tax_category_id")?),
                included_in_price: false,
                country_code: country.clone(),
                state_code: get(&row, "state_code")?,
            });
        }
    }
    Ok(out)
}

pub(crate) async fn tax_rates_for(
    p: &Pricing,
    tenant: &TenantContext,
    dest: &TaxDestination,
    categories: &[Uuid],
) -> Result<Vec<TaxRateInfo>> {
    let (db, _) = p.host()?;
    let tx = db.begin_read(tenant).await.map_err(db_err)?;
    let rates = matching_rates(&tx, dest, categories).await?;
    tx.commit().await.map_err(db_err)?;
    Ok(rates)
}

fn target_parts(target: TaxTarget) -> (&'static str, Uuid) {
    match target {
        TaxTarget::Line(id) => ("line_item", id),
        TaxTarget::Fulfillment(id) => ("fulfillment", id),
        TaxTarget::Fee(id) => ("fee", id),
    }
}

fn wire(money: Money) -> Value {
    json!({ "amount": amount(money), "currency": money.currency.as_str() })
}

fn unavailable() -> WorkflowError {
    WorkflowError::new("provider_unavailable", "tax provider is unavailable")
}

fn refused() -> WorkflowError {
    WorkflowError::new("tax_calculation_refused", "tax could not be calculated")
}

pub(crate) async fn taxes(
    p: &Pricing,
    tenant: &TenantContext,
    request: &TaxRequest,
) -> Result<Vec<TaxQuote>> {
    let (db, plugins) = p.host()?;
    let currency = currency_code(&request.currency)?;
    if request.items.is_empty() {
        return Ok(Vec::new());
    }
    let tx = db.begin_read(tenant).await.map_err(db_err)?;
    let live: HashMap<Uuid, (bool, Option<String>)> = all(
        &tx,
        "SELECT id, is_default, tax_code FROM tax_categories WHERE store_id = $1 AND deleted_at IS NULL",
        vec![],
    )
    .await?
    .iter()
    .map(|r| Ok((id(r, "id")?, (flag(r, "is_default")?, get(r, "tax_code")?))))
    .collect::<Result<_>>()?;
    let Some(default) = live.iter().find(|(_, (d, _))| *d).map(|(id, _)| *id) else {
        tx.commit().await.map_err(db_err)?;
        return Ok(Vec::new());
    };
    let market = one(
        &tx,
        "SELECT tax_inclusive, default_country_code FROM markets WHERE store_id = $1 AND is_default AND deleted_at IS NULL",
        vec![],
    )
    .await?
    .ok_or_else(|| missing("default market"))?;
    let inclusive = flag(&market, "tax_inclusive")?;
    let dest = match &request.destination {
        // An address stored with a malformed country code uses the market's default.
        Some(dest) if matches!(country(Some(dest.country_code.clone())), Ok(Some(_))) => {
            dest.clone()
        }
        _ => TaxDestination {
            country_code: get(&market, "default_country_code")?,
            ..Default::default()
        },
    };
    let category_of = |c: Option<Uuid>| c.filter(|c| live.contains_key(c)).unwrap_or(default);
    let mut categories: Vec<Uuid> = request
        .items
        .iter()
        .map(|i| category_of(i.tax_category_id))
        .collect();
    categories.sort();
    categories.dedup();
    let rates = matching_rates(&tx, &dest, &categories).await?;
    tx.commit().await.map_err(db_err)?;
    // The internal provider taxes only configured rates, so a store without any needs no call.
    if rates.is_empty() {
        return Ok(Vec::new());
    }

    let address = json!({
        "line1": "",
        "city": dest.city,
        "region": dest.state_code,
        "postal_code": dest.postal_code,
        "country": dest.country_code,
    });
    let mut targets = HashMap::new();
    let mut items = Vec::new();
    let zero = Money::zero(currency);
    let (mut item_total, mut discount_total) = (zero, zero);
    for item in &request.items {
        let (kind, key) = target_parts(item.target);
        let base = read_money(&item.amount, currency)?;
        let discount = read_money(&item.discount, currency)?;
        item_total = item_total.checked_add(base).map_err(money_err)?;
        discount_total = discount_total.checked_add(discount).map_err(money_err)?;
        let category = category_of(item.tax_category_id);
        targets.insert(key.to_string(), item.target);
        items.push(json!({
            "id": key,
            "kind": kind,
            "product_id": item.product_id,
            "sku": item.sku,
            "quantity": item.quantity.max(0),
            "amount": wire(base),
            "discount": wire(discount),
            "tax_category_id": category,
            "tax_code": live[&category].1,
            "destination": address,
        }));
    }
    let (kind, owner_id) = match request.owner {
        PurchaseRef::Cart(id) => ("cart", id),
        PurchaseRef::Order(id) => ("order", id),
    };
    let payload = json!({
        "purchase": {
            "id": owner_id,
            "kind": kind,
            "currency": currency.as_str(),
            "shipping_address": address,
            "lines": [],
            "item_total": wire(item_total),
            "discount_total": wire(discount_total),
            "shipping_total": wire(zero),
            "tax_total": wire(zero),
            "total": wire(item_total),
            "custom_fields": "{}",
            "metadata": "{}",
        },
        "items": items,
        "tax_date": chrono::Utc::now().format("%Y-%m-%d").to_string(),
        "exemptions": [],
        "inclusive": inclusive,
        "context": { "exponent": currency.exponent() },
    });
    let answer = plugins
        .invoke_provider(
            tenant,
            ProviderCall {
                contract: "tax".into(),
                provider: PROVIDER.into(),
                owner_id: Some(owner_id.to_string()),
                config: json!({}),
                operation: "estimate".into(),
                idempotency_key: Uuid::now_v7().to_string(),
                payload,
            },
        )
        .await
        .map_err(|err| match err.code {
            "refused" | "invalid" => refused(),
            _ => unavailable(),
        })?;
    read_quotes(&answer, &targets, currency, inclusive)
}

fn quoted(value: &Value, currency: CurrencyCode) -> Result<Money> {
    if value["currency"] != currency.as_str() {
        return Err(refused());
    }
    let money = Money::parse(value["amount"].as_str().unwrap_or_default(), currency)
        .map_err(|_| refused())?;
    if money.amount < Decimal::ZERO {
        return Err(refused());
    }
    Ok(money)
}

fn read_quotes(
    answer: &Value,
    targets: &HashMap<String, TaxTarget>,
    currency: CurrencyCode,
    inclusive: bool,
) -> Result<Vec<TaxQuote>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in answer.as_array().ok_or_else(refused)? {
        let key = item["item_id"].as_str().ok_or_else(refused)?;
        let target = *targets.get(key).ok_or_else(refused)?;
        if !seen.insert(key) {
            return Err(refused());
        }
        let pre_tax = amount(quoted(&item["pre_tax_amount"], currency)?);
        for line in item["lines"].as_array().ok_or_else(refused)? {
            if line["item_id"] != key || line["included"] != inclusive {
                return Err(refused());
            }
            let string = |field: &str| line[field].as_str().map(str::to_string);
            let label = required("label", line["label"].as_str(), 255).map_err(|_| refused())?;
            out.push(TaxQuote {
                target,
                amount: amount(quoted(&line["amount"], currency)?),
                rate: rate_text(
                    parse_rate(line["rate"].as_str().unwrap_or_default()).map_err(|_| refused())?,
                ),
                label,
                included: inclusive,
                pre_tax_amount: pre_tax.clone(),
                taxability_reason: required(
                    "taxability_reason",
                    line["taxability_reason"].as_str(),
                    64,
                )
                .map_err(|_| refused())?,
                country_code: country(string("country")).map_err(|_| refused())?,
                state_code: optional("state_code", string("region"), 64).map_err(|_| refused())?,
                tax_rate_id: string("tax_rate_id").and_then(|id| id.parse().ok()),
                provider: PROVIDER.into(),
            });
        }
    }
    Ok(out)
}

pub(crate) async fn store_taxes(
    tx: &Tx,
    purchase: PurchaseRef,
    currency: &str,
    quotes: &[TaxQuote],
) -> Result<()> {
    begin_write(tx).await?;
    let code = currency_code(currency)?;
    let (col, owner_id) = owner(purchase);
    exec(
        tx,
        &format!(
            "DELETE FROM tax_lines WHERE store_id = $1 AND {col} = $2 AND post_sale_id IS NULL"
        ),
        args![owner_id],
    )
    .await?;
    let rows = quotes
        .iter()
        .map(|q| {
            let (kind, _) = target_parts(q.target);
            let (line, fulfillment, fee) = match q.target {
                TaxTarget::Line(id) => (Some(id), None, None),
                TaxTarget::Fulfillment(id) => (None, Some(id), None),
                TaxTarget::Fee(id) => (None, None, Some(id)),
            };
            Ok(args![
                Uuid::now_v7(),
                owner_id,
                kind,
                line,
                fulfillment,
                fee,
                q.tax_rate_id,
                code.as_str(),
                read_money(&q.amount, code)?,
                Arg::Rate(parse_rate(&q.rate)?),
                q.label.as_str(),
                q.included,
                q.taxability_reason.as_str(),
                &q.country_code,
                &q.state_code,
                q.provider.as_str(),
            ])
        })
        .collect::<Result<Vec<_>>>()?;
    crate::sql::insert_all(
        tx,
        "tax_lines",
        &format!(
            "id, {col}, target_type, line_item_id, fulfillment_id, fee_id, tax_rate_id, currency, amount, rate, \
             label, included, taxability_reason, country_code, state_code, provider"
        ),
        rows,
    )
    .await
}

/// Write tax credits for a return onto `tax_lines`.
pub async fn write_post_sale_tax(
    tx: &mut Tx,
    order: Uuid,
    record: Uuid,
    lines: &[ecom_kernel::ports::dto::PostSaleTax],
) -> Result<()> {
    begin_write(tx).await?;
    exec(
        tx,
        "DELETE FROM tax_lines WHERE store_id = $1 AND post_sale_id = $2",
        args![record],
    )
    .await?;
    for line in lines {
        let currency = currency_code(&line.currency)?;
        let money = read_money(&line.amount, currency)?;
        if money.amount.is_zero() {
            continue;
        }
        let mut values = args![
            Uuid::now_v7(),
            order,
            line.return_line_item_id,
            record,
            currency.as_str(),
            money,
        ];
        values.push(Arg::Rate(Decimal::ZERO));
        values.extend(args!["Return", line.included, true, PROVIDER]);
        exec(
            tx,
            "INSERT INTO tax_lines (id, store_id, order_id, target_type, return_line_item_id, post_sale_id, \
             currency, amount, rate, label, included, credit, taxability_reason, provider, created_at, updated_at) \
             VALUES ($2, $1, $3, 'return_line_item', $4, $5, $6, $7, $8, $9, $10, $11, 'standard_rated', $12, now(), now())",
            values,
        )
        .await?;
    }
    Ok(())
}

/// Drop tax credits written for a canceled return.
pub async fn clear_post_sale_tax(tx: &mut Tx, record: Uuid) -> Result<()> {
    begin_write(tx).await?;
    exec(
        tx,
        "DELETE FROM tax_lines WHERE store_id = $1 AND post_sale_id = $2",
        args![record],
    )
    .await?;
    Ok(())
}
