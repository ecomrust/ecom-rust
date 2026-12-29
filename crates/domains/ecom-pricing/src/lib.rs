//! Base prices in the store currency and promotions.

mod discounts;
mod promotions;
mod sql;

use std::collections::{HashMap, HashSet};

use ecom_kernel::ports::dto::{
    BasePrice, PriceQuote, PriceRequest, PromotionDiscount, PromotionPurchase, PurchaseRef,
    WorkflowError,
};
use ecom_kernel::ports::{Ports, PricingPort};
use ecom_kernel::{TenantContext, Tx};
use ecom_types::{CurrencyCode, Money};
use sea_orm::QueryResult;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use promotions::*;
pub use sql::{Page, Paging};
use sql::{Query, Result, all, args, begin_write, exec, get, id, one};

pub fn name() -> &'static str {
    "ecom-pricing"
}

#[derive(Clone, Copy, Default)]
pub struct Pricing;

/// A money body as the admin catalog accepts it; the currency defaults to the store's.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MoneyInput {
    pub amount: String,
    pub currency: Option<String>,
}

fn parse_amount(raw: &str, currency: CurrencyCode) -> Result<Money> {
    let money = Money::parse(raw.trim(), currency)
        .map_err(|e| WorkflowError::new("invalid_price", e.to_string()))?;
    if money.amount.is_sign_negative() && !money.amount.is_zero() {
        return Err(WorkflowError::new(
            "invalid_price",
            "price amount must be zero or greater",
        ));
    }
    Ok(money)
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

/// Live base prices, optionally of one variant.
pub async fn list_prices(tx: &Tx, variant: Option<Uuid>, paging: Paging) -> Result<Page<Price>> {
    let mut q = Query::new(format!(
        "SELECT {} FROM prices WHERE store_id = $1 AND price_list_id IS NULL AND deleted_at IS NULL",
        price_columns(tx)
    ));
    if let Some(variant) = variant {
        let n = q.bind(variant);
        q.sql.push_str(&format!(" AND variant_id = {n}"));
    }
    sql::page(tx, q, paging, |row| {
        let price = read_price(tx, row)?;
        Ok((price.id, price))
    })
    .await
}

#[derive(Clone, Debug, Deserialize)]
pub struct PriceRow {
    pub variant_id: Uuid,
    pub price: MoneyInput,
    pub compare_at_amount: Option<MoneyInput>,
}

async fn upsert_price(
    tx: &Tx,
    variant: Uuid,
    price: Money,
    compare_at: Option<Money>,
) -> Result<()> {
    let compare_at = compare_at.filter(|c| c.amount != price.amount);
    exec(
        tx,
        "INSERT INTO prices (id, store_id, variant_id, currency, amount, compare_at_amount, min_quantity, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, 1, now(), now()) \
         ON CONFLICT (store_id, variant_id, currency) WHERE price_list_id IS NULL AND deleted_at IS NULL \
         DO UPDATE SET amount = excluded.amount, compare_at_amount = excluded.compare_at_amount, updated_at = excluded.updated_at",
        args![Uuid::now_v7(), variant, price.currency.as_str(), price, compare_at],
    )
    .await?;
    Ok(())
}

/// Write base prices for live variants and return how many were written.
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
    let mut parsed = Vec::with_capacity(rows.len());
    for row in rows {
        if !seen.insert(row.variant_id) {
            return Err(WorkflowError::invalid("prices", "repeats a variant"));
        }
        check_currency(row.price.currency.as_deref(), store)?;
        let price = parse_amount(&row.price.amount, store)?;
        let compare_at = match &row.compare_at_amount {
            Some(input) => {
                check_currency(input.currency.as_deref(), store)?;
                Some(parse_amount(&input.amount, store).map_err(|mut e| {
                    e.field = Some("compare_at_amount");
                    e
                })?)
            }
            None => None,
        };
        parsed.push((row.variant_id, price, compare_at));
    }
    parsed.sort_by_key(|(variant, ..)| *variant);
    let ids: Vec<Uuid> = parsed.iter().map(|(variant, ..)| *variant).collect();
    let known = ports.catalog_domain.variants(tx, &ids).await?;
    if ids.iter().any(|variant| !known.contains_key(variant)) {
        return Err(WorkflowError::invalid("variant_id", "is not a variant"));
    }
    for (variant, price, compare_at) in parsed {
        upsert_price(tx, variant, price, compare_at).await?;
    }
    Ok(rows.len())
}

#[async_trait::async_trait]
impl PricingPort for Pricing {
    async fn prices(&self, tenant: &TenantContext, _req: &PriceRequest) -> Result<Vec<PriceQuote>> {
        let _ = tenant;
        Err(WorkflowError::new(
            "port_unimplemented",
            "browse price quotes land with checkout",
        ))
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

    async fn replace_base_prices(
        &self,
        tx: &mut Tx,
        variant: Uuid,
        prices: &[BasePrice],
    ) -> Result<()> {
        let store = store_currency(tx).await?;
        let mut parsed = Vec::with_capacity(prices.len());
        for price in prices {
            check_currency(Some(&price.currency), store)?;
            parsed.push(parse_amount(&price.amount, store)?);
        }
        let keep = if parsed.is_empty() {
            ""
        } else {
            store.as_str()
        };
        exec(
            tx,
            "UPDATE prices SET deleted_at = now(), updated_at = now() \
             WHERE store_id = $1 AND variant_id = $2 AND currency <> $3 \
             AND price_list_id IS NULL AND deleted_at IS NULL",
            args![variant, keep],
        )
        .await?;
        for price in parsed {
            // The product editor sends only the amount, so an existing compare-at stays.
            let compare_at = match one(
                tx,
                "SELECT compare_at_amount FROM prices WHERE store_id = $1 AND variant_id = $2 \
                 AND currency = $3 AND price_list_id IS NULL AND deleted_at IS NULL",
                args![variant, store.as_str()],
            )
            .await?
            {
                Some(row) => sql::money(tx, &row, "compare_at_amount", store)?,
                None => None,
            };
            upsert_price(tx, variant, price, compare_at).await?;
        }
        Ok(())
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

    async fn copy_purchase(&self, tx: &mut Tx, from: PurchaseRef, to: PurchaseRef) -> Result<()> {
        discounts::copy_purchase(tx, from, to).await
    }

    async fn consume(&self, tx: &mut Tx, order: Uuid, promotions: &[Uuid]) -> Result<()> {
        discounts::consume(tx, order, promotions).await
    }

    async fn release_purchase(&self, tx: &mut Tx, owner: PurchaseRef) -> Result<()> {
        discounts::release_purchase(tx, owner).await
    }
}
