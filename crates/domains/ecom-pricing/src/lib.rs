//! Base prices in the store currency and promotions.

mod catalog;
pub mod lists;
mod exemptions;
mod discounts;
mod promotions;
mod sql;
mod stored_value;
mod tax;
mod totals;

use std::collections::{HashMap, HashSet};

use ecom_kernel::ports::dto::{
    BasePrice, PriceQuote, PriceRequest, PromotionDiscount, PromotionPurchase, PurchaseRef,
    TaxDestination, TaxQuote, TaxRateInfo, TaxRequest, WorkflowError,
};
use ecom_kernel::ports::{Ports, PricingPort};
use ecom_kernel::{TenantContext, Tx};
use ecom_types::{CurrencyCode, Money};
use rust_decimal::Decimal;
use sea_orm::QueryResult;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use ecom_kernel::ports::dto::{
    Adjustments, AttachedCode, CopyMaps, FeeLine, HeldGiftCard, MoneyAmount, PostSaleTax, RefundCredit,
    StoreCreditDraw, StoredValuePurchase,
};
pub use promotions::*;
pub use sql::{Page, Paging};
use sql::{Query, Result, all, args, begin_write, exec, get, id, one};
pub use exemptions::*;
pub use stored_value::*;
pub use tax::*;
pub use totals::*;

pub fn name() -> &'static str {
    "ecom-pricing"
}

/// The pricing port. Only [`Pricing::new`] can quote tax.
#[derive(Clone, Default)]
pub struct Pricing {
    host: Option<(ecom_kernel::Db, std::sync::Arc<ecom_kernel::Plugins>)>,
}

impl Pricing {
    pub fn new(db: ecom_kernel::Db, plugins: std::sync::Arc<ecom_kernel::Plugins>) -> Self {
        Self {
            host: Some((db, plugins)),
        }
    }

    fn host(&self) -> Result<(&ecom_kernel::Db, &ecom_kernel::Plugins)> {
        let (db, plugins) = self
            .host
            .as_ref()
            .ok_or_else(|| WorkflowError::unimplemented("PricingPort"))?;
        Ok((db, plugins))
    }
}

/// A money body as the admin catalog accepts it; the currency defaults to the store's.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MoneyInput {
    pub amount: String,
    pub currency: Option<String>,
}

/// A money amount at the currency's decimals, ignoring redundant trailing zeros.
fn parse_money(
    raw: &str,
    currency: CurrencyCode,
) -> std::result::Result<Money, ecom_types::MoneyError> {
    let amount = ecom_types::parse_canonical_amount(raw.trim())?.normalize();
    Money::parse(&amount.to_string(), currency)
}

fn parse_amount(raw: &str, currency: CurrencyCode) -> Result<Money> {
    let money = parse_money(raw, currency)
        .map_err(|e| WorkflowError::new("invalid_price", e.to_string()))?;
    if money.amount.is_sign_negative() && !money.amount.is_zero() {
        return Err(WorkflowError::new(
            "invalid_price",
            "price amount must be zero or greater",
        ));
    }
    Ok(money)
}

async fn quotes_for_currency(
    pricing: &Pricing,
    tx: &Tx,
    req: &PriceRequest,
) -> Result<Vec<PriceQuote>> {
    let rows = pricing.base_prices(tx, &req.variant_ids).await?;
    catalog::quotes(tx, req, &rows).await
}

fn quotes_from_answers(
    variant_ids: &[Uuid],
    currency: &str,
    answer: &serde_json::Value,
) -> Result<Vec<PriceQuote>> {
    let rows = answer
        .as_array()
        .ok_or_else(|| WorkflowError::new("plugin_unavailable", "pricing provider returned no prices"))?;
    let mut out = Vec::new();
    for (variant_id, row) in variant_ids.iter().zip(rows) {
        let Some(price) = row.get("priced").or_else(|| row.get("amount").map(|_| row)) else {
            continue;
        };
        let amount = price["amount"]["amount"]
            .as_str()
            .or_else(|| price["amount"].as_str())
            .ok_or_else(|| WorkflowError::new("plugin_unavailable", "pricing provider returned no amount"))?;
        let quoted = price["amount"]["currency"].as_str().unwrap_or(currency);
        if quoted != currency {
            continue;
        }
        out.push(PriceQuote {
            variant_id: *variant_id,
            amount: amount.to_string(),
            currency: quoted.to_string(),
        });
    }
    Ok(out)
}

fn currency_code(raw: &str) -> Result<CurrencyCode> {
    CurrencyCode::parse(raw).map_err(|e| sql::db_err(e))
}

async fn store_currency(tx: &Tx) -> Result<CurrencyCode> {
    let row = one(
        tx,
        "SELECT currency FROM markets WHERE store_id = $1 AND is_default AND deleted_at IS NULL",
        vec![],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("not_found", "default market was not found"))?;
    currency_code(&get::<String>(&row, "currency")?)
}

fn check_currency(given: Option<&str>, store: CurrencyCode) -> Result<()> {
    match given {
        Some(code) if code.trim().to_ascii_uppercase() != store.as_str() => {
            Err(WorkflowError::invalid(
                "currency",
                "base price currency must match the store currency",
            ))
        }
        _ => Ok(()),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Price {
    pub id: Uuid,
    pub variant_id: Uuid,
    pub currency: String,
    pub price: Money,
    pub compare_at_amount: Option<Money>,
    pub created_at: String,
    pub updated_at: String,
}

fn price_columns(tx: &Tx) -> String {
    format!(
        "id, variant_id, currency, amount, compare_at_amount, {}, {}",
        sql::ts(tx, "created_at"),
        sql::ts(tx, "updated_at")
    )
}

fn read_price(tx: &Tx, row: &QueryResult) -> Result<Price> {
    let currency: String = get(row, "currency")?;
    let code = currency_code(&currency)?;
    Ok(Price {
        id: id(row, "id")?,
        variant_id: id(row, "variant_id")?,
        price: sql::money(tx, row, "amount", code)?.ok_or_else(|| sql::db_err("amount is null"))?,
        compare_at_amount: sql::money(tx, row, "compare_at_amount", code)?,
        currency,
        created_at: get(row, "created_at")?,
        updated_at: get(row, "updated_at")?,
    })
}

/// Live base prices of live variants, optionally of one variant.
pub async fn list_prices(
    tx: &Tx,
    ports: &Ports,
    variant: Option<Uuid>,
    paging: Paging,
) -> Result<Page<Price>> {
    let limit = paging.limit as usize;
    let mut cursor = paging.cursor;
    let mut data = Vec::new();
    // Prices of variants deleted before deletion cleared them are skipped here.
    loop {
        let mut q = Query::new(format!(
            "SELECT {} FROM prices WHERE store_id = $1 AND price_list_id IS NULL AND deleted_at IS NULL",
            price_columns(tx)
        ));
        if let Some(variant) = variant {
            let n = q.bind(variant);
            q.sql.push_str(&format!(" AND variant_id = {n}"));
        }
        let batch = sql::page(
            tx,
            q,
            Paging {
                cursor,
                limit: paging.limit + 1,
            },
            |row| {
                let price = read_price(tx, row)?;
                Ok((price.id, price))
            },
        )
        .await?;
        let ids: Vec<Uuid> = batch.data.iter().map(|p| p.variant_id).collect();
        let live = ports.catalog_domain.variants(tx, &ids).await?;
        data.extend(
            batch
                .data
                .into_iter()
                .filter(|p| live.contains_key(&p.variant_id)),
        );
        if data.len() > limit {
            data.truncate(limit);
            let next_cursor = data.last().map(|p| p.id);
            return Ok(Page { data, next_cursor });
        }
        match batch.next_cursor {
            Some(next) => cursor = Some(next),
            None => {
                return Ok(Page {
                    data,
                    next_cursor: None,
                });
            }
        }
    }
}

fn one_quantity() -> i32 {
    1
}

#[derive(Clone, Debug, Deserialize)]
pub struct PriceRow {
    pub variant_id: Uuid,
    #[serde(default)]
    pub price: Option<MoneyInput>,
    pub compare_at_amount: Option<MoneyInput>,
    #[serde(default)]
    pub price_list_id: Option<Uuid>,
    #[serde(default = "one_quantity")]
    pub min_quantity: i32,
}

const UPSERT_PRICE: &str = "ON CONFLICT (store_id, variant_id, currency) WHERE price_list_id IS NULL AND deleted_at IS NULL \
     DO UPDATE SET amount = excluded.amount, updated_at = excluded.updated_at";

async fn upsert_prices(tx: &Tx, rows: &[(Uuid, Money, Option<Money>)]) -> Result<()> {
    for chunk in rows.chunks(200) {
        let mut q = Query::new(
            "INSERT INTO prices (id, store_id, variant_id, currency, amount, compare_at_amount, min_quantity, created_at, updated_at) VALUES ",
        );
        let values: Vec<String> = chunk
            .iter()
            .map(|&(variant, price, compare_at)| {
                let compare_at = compare_at.filter(|c| c.amount != price.amount);
                format!(
                    "({}, $1, {}, {}, {}, {}, 1, now(), now())",
                    q.bind(Uuid::now_v7()),
                    q.bind(variant),
                    q.bind(price.currency.as_str()),
                    q.bind(price),
                    q.bind(compare_at),
                )
            })
            .collect();
        q.sql.push_str(&values.join(", "));
        q.sql.push_str(&format!(
            " {UPSERT_PRICE}, compare_at_amount = excluded.compare_at_amount"
        ));
        exec(tx, &q.sql, q.args).await?;
    }
    Ok(())
}

/// Write base prices or list prices for live variants and return how many were written.
pub async fn bulk_upsert(tx: &mut Tx, ports: &Ports, rows: &[PriceRow]) -> Result<usize> {
    if rows.is_empty() || rows.len() > 1000 {
        return Err(WorkflowError::invalid(
            "prices",
            "must hold 1 to 1000 prices",
        ));
    }
    begin_write(tx).await?;
    let store = store_currency(tx).await?;
    let mut seen = HashSet::new();
    let mut base = Vec::new();
    let mut listed = Vec::new();
    let mut lists = Vec::new();
    for row in rows {
        let min_quantity = row.min_quantity;
        if min_quantity < 1 {
            return Err(WorkflowError::invalid("min_quantity", "must be at least 1"));
        }
        if row.price_list_id.is_none() && min_quantity != 1 {
            return Err(WorkflowError::invalid(
                "min_quantity",
                "a base price keeps min_quantity 1",
            ));
        }
        if !seen.insert((row.variant_id, row.price_list_id, min_quantity)) {
            return Err(WorkflowError::invalid("prices", "repeats a price"));
        }
        if row.price_list_id.is_none()
            && rows
                .iter()
                .filter(|other| other.price_list_id.is_none() && other.variant_id == row.variant_id)
                .count()
                > 1
        {
            return Err(WorkflowError::invalid("prices", "repeats a variant"));
        }
        let clear = match &row.price {
            None => true,
            Some(input) if input.amount.trim().is_empty() => true,
            Some(_) => false,
        };
        if clear && row.price_list_id.is_none() {
            return Err(WorkflowError::new("invalid_price", "price amount is required"));
        }
        let parsed = if clear {
            None
        } else {
            let input = row.price.as_ref().expect("amount present");
            check_currency(input.currency.as_deref(), store)?;
            Some(parse_amount(&input.amount, store)?)
        };
        let compare_at = match &row.compare_at_amount {
            Some(input) if !clear => {
                check_currency(input.currency.as_deref(), store)?;
                Some(parse_amount(&input.amount, store).map_err(|mut e| {
                    e.field = Some("compare_at_amount");
                    e
                })?)
            }
            _ => None,
        };
        match row.price_list_id {
            Some(list) => {
                lists::require_live(tx, list).await?;
                lists.push(list);
                listed.push((list, row.variant_id, min_quantity, parsed, compare_at));
            }
            None => base.push((
                row.variant_id,
                parsed.expect("base price amount"),
                compare_at,
            )),
        }
    }
    let mut ids: Vec<Uuid> = rows.iter().map(|row| row.variant_id).collect();
    ids.sort();
    ids.dedup();
    let known = ports.catalog_domain.variants(tx, &ids).await?;
    if ids.iter().any(|variant| !known.contains_key(variant)) {
        return Err(WorkflowError::invalid("variant_id", "is not a variant"));
    }
    lists.sort();
    lists.dedup();
    lock_lists(tx, &lists).await?;
    if !base.is_empty() {
        base.sort_by_key(|(variant, ..)| *variant);
        upsert_prices(tx, &base).await?;
        for (variant, price, _) in &base {
            recheck_variant_ladders(tx, *variant, price.currency.as_str()).await?;
        }
    }
    let mut ladders = HashSet::new();
    for (list, variant, min_quantity, price, compare_at) in listed {
        match price {
            Some(price) => {
                upsert_list_price(tx, list, variant, min_quantity, price, compare_at).await?;
                ladders.insert((list, variant, price.currency.as_str().to_string()));
            }
            None => {
                clear_list_price(tx, list, variant, store.as_str(), min_quantity).await?;
                ladders.insert((list, variant, store.as_str().to_string()));
            }
        }
    }
    for (list, variant, currency) in ladders {
        check_ladder(tx, list, variant, &currency).await?;
    }
    Ok(rows.len())
}

async fn lock_lists(tx: &Tx, lists: &[Uuid]) -> Result<()> {
    for list in lists {
        one(
            tx,
            &format!(
                "SELECT id FROM price_lists WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL{}",
                sql::for_update(tx)
            ),
            args![*list],
        )
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "price list was not found"))?;
    }
    Ok(())
}

async fn upsert_list_price(
    tx: &Tx,
    list: Uuid,
    variant: Uuid,
    min_quantity: i32,
    price: Money,
    compare_at: Option<Money>,
) -> Result<()> {
    let compare_at = compare_at.filter(|c| c.amount != price.amount);
    exec(
        tx,
        "INSERT INTO prices (id, store_id, variant_id, price_list_id, currency, amount, compare_at_amount, min_quantity, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, $7, $8, now(), now()) \
         ON CONFLICT (store_id, price_list_id, variant_id, currency, min_quantity) \
         WHERE price_list_id IS NOT NULL AND deleted_at IS NULL \
         DO UPDATE SET amount = excluded.amount, compare_at_amount = excluded.compare_at_amount, updated_at = excluded.updated_at",
        args![
            Uuid::now_v7(),
            variant,
            list,
            price.currency.as_str(),
            price,
            compare_at,
            min_quantity
        ],
    )
    .await?;
    Ok(())
}

async fn clear_list_price(
    tx: &Tx,
    list: Uuid,
    variant: Uuid,
    currency: &str,
    min_quantity: i32,
) -> Result<()> {
    exec(
        tx,
        "UPDATE prices SET deleted_at = now(), updated_at = now() \
         WHERE store_id = $1 AND price_list_id = $2 AND variant_id = $3 \
           AND currency = $4 AND min_quantity = $5 AND deleted_at IS NULL",
        args![list, variant, currency, min_quantity],
    )
    .await?;
    Ok(())
}

async fn recheck_variant_ladders(tx: &Tx, variant: Uuid, currency: &str) -> Result<()> {
    let rows = all(
        tx,
        "SELECT DISTINCT price_list_id FROM prices \
         WHERE store_id = $1 AND variant_id = $2 AND currency = $3 \
           AND price_list_id IS NOT NULL AND deleted_at IS NULL",
        args![variant, currency],
    )
    .await?;
    for row in rows {
        check_ladder(tx, id(&row, "price_list_id")?, variant, currency).await?;
    }
    Ok(())
}

async fn check_ladder(tx: &Tx, list: Uuid, variant: Uuid, currency: &str) -> Result<()> {
    let rows = all(
        tx,
        "SELECT min_quantity, amount FROM prices \
         WHERE store_id = $1 AND price_list_id = $2 AND variant_id = $3 AND currency = $4 \
           AND deleted_at IS NULL AND amount IS NOT NULL \
         ORDER BY min_quantity",
        args![list, variant, currency],
    )
    .await?;
    if rows.len() > 10 {
        return Err(WorkflowError::new(
            "too_many_breaks",
            "a price ladder holds at most 10 breaks",
        ));
    }
    let code = currency_code(currency)?;
    let mut previous: Option<Decimal> = None;
    let mut first_qty = None;
    let mut first_amount = None;
    for row in &rows {
        let qty = row
            .try_get::<i32>("", "min_quantity")
            .or_else(|_| row.try_get::<i64>("", "min_quantity").map(|n| n as i32))
            .map_err(sql::db_err)?;
        let amount = sql::money(tx, row, "amount", code)?
            .ok_or_else(|| sql::db_err("amount is null"))?
            .amount;
        if let Some(prev) = previous
            && amount > prev
        {
            return Err(WorkflowError::new(
                "rising_ladder",
                "a higher quantity cannot cost more",
            ));
        }
        if first_qty.is_none() {
            first_qty = Some(qty);
            first_amount = Some(amount);
        }
        previous = Some(amount);
    }
    if first_qty.is_some_and(|qty| qty > 1)
        && let Some(amount) = first_amount
    {
        let base = one(
            tx,
            "SELECT amount FROM prices WHERE store_id = $1 AND variant_id = $2 AND currency = $3 \
             AND price_list_id IS NULL AND deleted_at IS NULL",
            args![variant, currency],
        )
        .await?;
        if let Some(base) = base
            && let Some(base_amount) = sql::money(tx, &base, "amount", code)?
            && amount > base_amount.amount
        {
            return Err(WorkflowError::new(
                "rising_ladder",
                "a ladder starting above 1 cannot start above the base price",
            ));
        }
    }
    Ok(())
}

#[async_trait::async_trait]
impl PricingPort for Pricing {
    async fn prices(&self, tenant: &TenantContext, req: &PriceRequest) -> Result<Vec<PriceQuote>> {
        if let Some((_, plugins)) = &self.host
            && !plugins.providers("pricing").await.is_empty()
        {
            let items: Vec<serde_json::Value> = req
                .variant_ids
                .iter()
                .enumerate()
                .map(|(index, id)| {
                    serde_json::json!({
                        "variant_id": id.to_string(),
                        "quantity": req.quantity_at(index),
                    })
                })
                .collect();
            let answer = plugins
                .invoke_provider(
                    tenant,
                    ecom_kernel::ProviderCall {
                        contract: "pricing".into(),
                        provider: "ecom.pricing:internal".into(),
                        operation: "prices".into(),
                        payload: serde_json::json!({
                            "context": {
                                "currency": req.currency,
                                "customer_id": req.customer_id.map(|id| id.to_string()),
                                "company_id": req.company_id.map(|id| id.to_string()),
                                "at": 0,
                            },
                            "items": items,
                        }),
                        ..Default::default()
                    },
                )
                .await
                .map_err(|err| WorkflowError::new(err.code, err.message))?;
            return quotes_from_answers(&req.variant_ids, &req.currency, &answer);
        }
        self.resolve_internal_prices(tenant, req).await
    }

    async fn resolve_internal_prices(
        &self,
        tenant: &TenantContext,
        req: &PriceRequest,
    ) -> Result<Vec<PriceQuote>> {
        let (db, _) = self.host()?;
        if let Some(tx) = ecom_kernel::current_held_tx() {
            return quotes_for_currency(self, tx, req).await;
        }
        let tx = db.begin_read(tenant).await.map_err(sql::db_err)?;
        let quotes = quotes_for_currency(self, &tx, req).await?;
        tx.commit().await.map_err(sql::db_err)?;
        Ok(quotes)
    }

    async fn base_prices(
        &self,
        tx: &Tx,
        variants: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<BasePrice>>> {
        let mut out: HashMap<Uuid, Vec<BasePrice>> =
            variants.iter().map(|id| (*id, Vec::new())).collect();
        for chunk in variants.chunks(500) {
            let mut q =
                Query::new("SELECT variant_id, currency, amount FROM prices WHERE store_id = $1");
            let list = q.ids(chunk);
            q.sql.push_str(&format!(
                " AND variant_id IN ({list}) AND price_list_id IS NULL AND deleted_at IS NULL"
            ));
            for row in all(tx, &q.sql, q.args).await? {
                let currency: String = get(&row, "currency")?;
                let money = sql::money(tx, &row, "amount", currency_code(&currency)?)?
                    .ok_or_else(|| sql::db_err("amount is null"))?;
                out.entry(id(&row, "variant_id")?)
                    .or_default()
                    .push(BasePrice {
                        currency,
                        amount: sql::amount(money),
                    });
            }
        }
        Ok(out)
    }

    async fn resolved_prices(&self, tx: &Tx, req: &PriceRequest) -> Result<Vec<PriceQuote>> {
        quotes_for_currency(self, tx, req).await
    }

    async fn quantity_allowed(
        &self,
        tx: &Tx,
        req: &PriceRequest,
        variant_id: Uuid,
        quantity: i32,
    ) -> Result<()> {
        let catalogs = catalog::resolve_catalogs(tx, req.customer_id, req.company_id).await?;
        if let Some(product_id) = catalog::variant_product(tx, variant_id).await? {
            if catalog::product_blocked(tx, &catalogs, product_id).await? {
                return Err(catalog::blocked_error());
            }
        }
        if catalog::quantity_ok(tx, &catalogs, variant_id, quantity).await? {
            Ok(())
        } else {
            Err(catalog::quantity_error())
        }
    }

    async fn catalog_blocks_product(
        &self,
        tx: &Tx,
        req: &PriceRequest,
        product_id: Uuid,
    ) -> Result<bool> {
        let catalogs = catalog::resolve_catalogs(tx, req.customer_id, req.company_id).await?;
        catalog::product_blocked(tx, &catalogs, product_id).await
    }

    async fn replace_base_prices(
        &self,
        tx: &mut Tx,
        variant: Uuid,
        prices: &[BasePrice],
    ) -> Result<()> {
        if prices.is_empty() {
            exec(
                tx,
                "UPDATE prices SET deleted_at = now(), updated_at = now() \
                 WHERE store_id = $1 AND variant_id = $2 AND price_list_id IS NULL AND deleted_at IS NULL",
                args![variant],
            )
            .await?;
            return Ok(());
        }
        let store = store_currency(tx).await?;
        let mut parsed = Vec::with_capacity(prices.len());
        for price in prices {
            check_currency(Some(&price.currency), store)?;
            parsed.push(parse_amount(&price.amount, store)?);
        }
        exec(
            tx,
            "UPDATE prices SET deleted_at = now(), updated_at = now() \
             WHERE store_id = $1 AND variant_id = $2 AND currency <> $3 \
             AND price_list_id IS NULL AND deleted_at IS NULL",
            args![variant, store.as_str()],
        )
        .await?;
        for price in parsed {
            // The product editor sends only the amount, so the stored compare-at stays.
            exec(
                tx,
                &format!(
                    "INSERT INTO prices (id, store_id, variant_id, currency, amount, min_quantity, created_at, updated_at) \
                     VALUES ($2, $1, $3, $4, $5, 1, now(), now()) \
                     {UPSERT_PRICE}, compare_at_amount = NULLIF(prices.compare_at_amount, excluded.amount)"
                ),
                args![Uuid::now_v7(), variant, store.as_str(), price],
            )
            .await?;
        }
        Ok(())
    }

    async fn tax_rates_for(
        &self,
        tenant: &TenantContext,
        dest: &TaxDestination,
        categories: &[Uuid],
    ) -> Result<Vec<TaxRateInfo>> {
        tax::tax_rates_for(self, tenant, dest, categories).await
    }

    async fn taxes(&self, tenant: &TenantContext, request: &TaxRequest) -> Result<Vec<TaxQuote>> {
        tax::taxes(self, tenant, request).await
    }

    async fn store_taxes(
        &self,
        tx: &mut Tx,
        owner: PurchaseRef,
        currency: &str,
        quotes: &[TaxQuote],
    ) -> Result<()> {
        tax::store_taxes(tx, owner, currency, quotes).await
    }

    async fn tax_category_named(&self, tx: &Tx, name: &str) -> Result<Option<Uuid>> {
        tax::tax_category_named(tx, name).await
    }

    async fn tax_category_names(&self, tx: &Tx) -> Result<HashMap<Uuid, String>> {
        tax::tax_category_names(tx).await
    }

    async fn require_tax_category(&self, tx: &Tx, id: Uuid) -> Result<()> {
        tax::require_tax_category(tx, id).await
    }

    async fn promotions(
        &self,
        tx: &mut Tx,
        purchase: &PromotionPurchase,
    ) -> Result<Vec<PromotionDiscount>> {
        discounts::promotions(tx, purchase).await
    }

    async fn apply_code(&self, tx: &mut Tx, owner: PurchaseRef, code: &str) -> Result<Uuid> {
        discounts::apply_code(tx, owner, code).await
    }

    async fn remove_code(&self, tx: &mut Tx, owner: PurchaseRef, code: &str) -> Result<()> {
        discounts::remove_code(tx, owner, code).await
    }

    async fn copy_purchase(
        &self,
        tx: &mut Tx,
        from: PurchaseRef,
        to: PurchaseRef,
        maps: &CopyMaps,
    ) -> Result<()> {
        discounts::copy_purchase(tx, from, to, maps).await?;
        stored_value::move_hold(tx, from, to).await
    }

    async fn store_discounts(
        &self,
        tx: &mut Tx,
        owner: PurchaseRef,
        currency: &str,
        discounts: &[PromotionDiscount],
    ) -> Result<()> {
        totals::store_discounts(tx, owner, currency, discounts).await
    }

    async fn fees(&self, tx: &mut Tx, purchase: &PromotionPurchase) -> Result<Vec<FeeLine>> {
        totals::fees(tx, purchase).await
    }

    async fn adjustments(&self, tx: &Tx, owner: PurchaseRef) -> Result<Adjustments> {
        totals::adjustments(tx, owner).await
    }

    async fn codes(&self, tx: &Tx, owner: PurchaseRef) -> Result<Vec<AttachedCode>> {
        totals::codes(tx, owner).await
    }

    async fn eligible(
        &self,
        tx: &Tx,
        purchase: &PromotionPurchase,
        promotion: Uuid,
    ) -> Result<bool> {
        discounts::is_eligible(tx, purchase, promotion).await
    }

    async fn clear_adjustments(&self, tx: &mut Tx, owner: PurchaseRef) -> Result<()> {
        totals::clear(tx, owner).await
    }

    async fn consume(&self, tx: &mut Tx, order: Uuid, promotions: &[Uuid]) -> Result<()> {
        discounts::consume(tx, order, promotions).await?;
        stored_value::redeem_hold(tx, order).await
    }

    async fn release_purchase(&self, tx: &mut Tx, owner: PurchaseRef) -> Result<()> {
        discounts::release_purchase(tx, owner).await
    }

    async fn apply_gift_card(&self, tx: &mut Tx, purchase: &StoredValuePurchase, code: &str, shopper: Option<Uuid>) -> Result<Option<StoreCreditDraw>> {
        stored_value::apply_gift_card(tx, purchase, code, shopper).await
    }

    async fn remove_gift_card(&self, tx: &mut Tx, cart: Uuid, code: Option<&str>) -> Result<bool> {
        stored_value::remove_gift_card(tx, cart, code).await
    }

    async fn gift_card_holder(&self, tx: &Tx, code: &str) -> Result<Option<Uuid>> {
        stored_value::gift_card_holder(tx, code).await
    }
    async fn held_gift_card(&self, tx: &Tx, owner: PurchaseRef) -> Result<Option<HeldGiftCard>> {
        stored_value::held_gift_card(tx, owner).await
    }

    async fn resize_gift_card(&self, tx: &mut Tx, purchase: &StoredValuePurchase) -> Result<Option<Vec<StoreCreditDraw>>> {
        stored_value::resize_gift_card(tx, purchase).await
    }

    async fn plan_store_credit(&self, tx: &mut Tx, purchase: &StoredValuePurchase) -> Result<Vec<StoreCreditDraw>> {
        stored_value::plan_store_credit(tx, purchase).await
    }

    async fn check_store_credit(&self, tx: &mut Tx, draws: &[StoreCreditDraw]) -> Result<()> {
        stored_value::check_store_credit(tx, draws).await
    }

    async fn return_gift_card(&self, tx: &mut Tx, draft: Uuid, cart: Uuid) -> Result<()> {
        stored_value::move_hold(tx, PurchaseRef::Order(draft), PurchaseRef::Cart(cart)).await
    }

    async fn store_credit_capture(&self, tx: &mut Tx, draw: &StoreCreditDraw, payment: Uuid) -> Result<String> {
        stored_value::capture(tx, draw, payment).await
    }

    async fn store_credit_void(&self, tx: &mut Tx, credit: Uuid, payment: Uuid) -> Result<()> {
        stored_value::void(tx, credit, payment).await
    }

    async fn store_credit_credit(&self, tx: &mut Tx, draw: &StoreCreditDraw, payment: Uuid, refund: Uuid) -> Result<()> {
        stored_value::refund(tx, draw, payment, refund).await
    }

    async fn issue_refund_credit(&self, tx: &mut Tx, req: &RefundCredit) -> Result<Uuid> {
        stored_value::issue_refund_credit(tx, req).await
    }

    async fn refund_credit_issued(&self, tx: &Tx, order: Uuid) -> Result<MoneyAmount> {
        stored_value::refund_credit_issued(tx, order).await
    }

    async fn write_post_sale_tax(&self, tx: &mut Tx, order: Uuid, record: Uuid, lines: &[PostSaleTax]) -> Result<()> {
        tax::write_post_sale_tax(tx, order, record, lines).await
    }

    async fn clear_post_sale_tax(&self, tx: &mut Tx, record: Uuid) -> Result<()> {
        tax::clear_post_sale_tax(tx, record).await
    }

    async fn remove_customer_records(&self, tx: &mut Tx, customer: Uuid) -> Result<()> {
        stored_value::remove_customer(tx, customer).await
    }

    async fn move_adjustments(
        &self,
        tx: &mut Tx,
        from: Uuid,
        to: Uuid,
        lines: &ecom_kernel::ports::dto::SplitLines,
        share: &str,
    ) -> Result<()> {
        let _ = (tx, from, to, lines, share);
        Err(WorkflowError::unimplemented("PricingPort"))
    }
}
