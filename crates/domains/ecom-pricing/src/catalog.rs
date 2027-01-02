//! Catalog assignment, assortment, list prices, and quantity rules.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::{PriceQuote, PriceRequest, WorkflowError};
use ecom_types::CurrencyCode;
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::sql::{self, Query, Result, all, args, get, id, one};

#[derive(Clone, Debug)]
pub(crate) struct ResolvedCatalog {
    pub id: Uuid,
    pub position: i32,
    pub minimum_order_quantity: Option<i32>,
    pub order_multiple: Option<i32>,
    pub products_count: i64,
}

pub(crate) async fn resolve_catalogs(
    tx: &Tx,
    customer_id: Option<Uuid>,
    company_id: Option<Uuid>,
) -> Result<Vec<ResolvedCatalog>> {
    Ok(resolve_catalog_groups(tx, customer_id, company_id)
        .await?
        .into_iter()
        .flatten()
        .collect())
}

pub(crate) async fn resolve_catalog_groups(
    tx: &Tx,
    customer_id: Option<Uuid>,
    company_id: Option<Uuid>,
) -> Result<Vec<Vec<ResolvedCatalog>>> {
    if let Some(company_id) = company_id {
        let groups = company_groups(tx, company_id).await?;
        if !groups.is_empty() {
            return Ok(groups);
        }
    }
    if let Some(customer_id) = customer_id {
        let catalogs = group_catalogs(tx, customer_id).await?;
        if catalogs.is_empty() {
            return Ok(Vec::new());
        }
        return Ok(vec![catalogs]);
    }
    Ok(Vec::new())
}

async fn company_groups(tx: &Tx, company_id: Uuid) -> Result<Vec<Vec<ResolvedCatalog>>> {
    let mut groups = Vec::new();
    let mut seen = HashSet::new();
    let mut current = Some(company_id);
    for _ in 0..5 {
        let Some(node) = current else { break };
        let catalogs = assigned_catalogs(tx, node).await?;
        let mut group = Vec::new();
        for catalog in catalogs {
            if seen.insert(catalog.id) {
                group.push(catalog);
            }
        }
        if !group.is_empty() {
            groups.push(group);
        }
        current = parent_company(tx, node).await?;
    }
    Ok(groups)
}

async fn parent_company(tx: &Tx, company_id: Uuid) -> Result<Option<Uuid>> {
    let row = one(
        tx,
        "SELECT parent_id FROM companies WHERE store_id = $1 AND id = $2",
        args![company_id],
    )
    .await?;
    match row {
        Some(row) => opt_id(&row, "parent_id"),
        None => Ok(None),
    }
}

async fn group_catalogs(tx: &Tx, customer_id: Uuid) -> Result<Vec<ResolvedCatalog>> {
    let rows = all(
        tx,
        "SELECT c.id, c.position, c.minimum_order_quantity, c.order_multiple \
         FROM catalogs c \
         JOIN catalog_assignments a ON a.store_id = c.store_id AND a.catalog_id = c.id \
         JOIN customer_group_members m ON m.store_id = a.store_id AND m.customer_group_id = a.customer_group_id \
         JOIN customer_groups g ON g.store_id = m.store_id AND g.id = m.customer_group_id \
         WHERE c.store_id = $1 AND m.customer_id = $2 AND a.audience_type = 'customer_group' \
           AND c.status = 'active' AND c.deleted_at IS NULL AND g.deleted_at IS NULL \
         ORDER BY c.position, c.id",
        args![customer_id],
    )
    .await?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for row in rows {
        let catalog = read_catalog(tx, &row).await?;
        if seen.insert(catalog.id) {
            out.push(catalog);
        }
    }
    Ok(out)
}

async fn assigned_catalogs(tx: &Tx, company_id: Uuid) -> Result<Vec<ResolvedCatalog>> {
    let rows = all(
        tx,
        "SELECT c.id, c.position, c.minimum_order_quantity, c.order_multiple \
         FROM catalogs c \
         JOIN catalog_assignments a ON a.store_id = c.store_id AND a.catalog_id = c.id \
         WHERE c.store_id = $1 AND a.company_id = $2 AND a.audience_type = 'company' \
           AND c.status = 'active' AND c.deleted_at IS NULL \
         ORDER BY c.position, c.id",
        args![company_id],
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        out.push(read_catalog(tx, &row).await?);
    }
    Ok(out)
}

async fn read_catalog(tx: &Tx, row: &sea_orm::QueryResult) -> Result<ResolvedCatalog> {
    let catalog_id = id(row, "id")?;
    let products_count = product_count(tx, catalog_id).await?;
    Ok(ResolvedCatalog {
        id: catalog_id,
        position: get::<i32>(row, "position").or_else(|_| get::<i64>(row, "position").map(|n| n as i32))?,
        minimum_order_quantity: opt_i32(row, "minimum_order_quantity")?,
        order_multiple: opt_i32(row, "order_multiple")?,
        products_count,
    })
}

async fn product_count(tx: &Tx, catalog_id: Uuid) -> Result<i64> {
    let row = one(
        tx,
        "SELECT CAST(count(*) AS BIGINT) AS n FROM catalog_products WHERE store_id = $1 AND catalog_id = $2",
        args![catalog_id],
    )
    .await?
    .ok_or_else(|| sql::db_err("catalog product count missing"))?;
    sql::count(&row, "n")
}

pub(crate) async fn product_blocked(
    tx: &Tx,
    catalogs: &[ResolvedCatalog],
    product_id: Uuid,
) -> Result<bool> {
    if catalogs.is_empty() || catalogs.iter().any(|catalog| catalog.products_count == 0) {
        return Ok(false);
    }
    for catalog in catalogs {
        let row = one(
            tx,
            "SELECT id FROM catalog_products WHERE store_id = $1 AND catalog_id = $2 AND product_id = $3",
            args![catalog.id, product_id],
        )
        .await?;
        if row.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) async fn variant_product(tx: &Tx, variant_id: Uuid) -> Result<Option<Uuid>> {
    let row = one(
        tx,
        "SELECT product_id FROM variants WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![variant_id],
    )
    .await?;
    match row {
        Some(row) => Ok(Some(id(&row, "product_id")?)),
        None => Ok(None),
    }
}

pub(crate) async fn quantity_ok(
    tx: &Tx,
    catalogs: &[ResolvedCatalog],
    variant_id: Uuid,
    quantity: i32,
) -> Result<bool> {
    if catalogs.is_empty() {
        return Ok(true);
    }
    let mut minimum = None;
    let mut multiple = None;
    for catalog in catalogs {
        let row = one(
            tx,
            "SELECT minimum_order_quantity, order_multiple FROM catalog_quantity_rules \
             WHERE store_id = $1 AND catalog_id = $2 AND variant_id = $3",
            args![catalog.id, variant_id],
        )
        .await?;
        let (rule_min, rule_mul) = match row {
            Some(row) => (
                opt_i32(&row, "minimum_order_quantity")?,
                opt_i32(&row, "order_multiple")?,
            ),
            None => (None, None),
        };
        if minimum.is_none() {
            minimum = rule_min.or(catalog.minimum_order_quantity);
        }
        if multiple.is_none() {
            multiple = rule_mul.or(catalog.order_multiple);
        }
        if minimum.is_some() && multiple.is_some() {
            break;
        }
    }
    Ok(rule_satisfied(minimum, multiple, quantity))
}

fn rule_satisfied(minimum: Option<i32>, multiple: Option<i32>, quantity: i32) -> bool {
    let min = minimum.unwrap_or(1);
    let mul = multiple.unwrap_or(1).max(1);
    let offset = if minimum.is_some() { min % mul } else { 0 };
    quantity >= min && (quantity - offset) % mul == 0
}

pub(crate) async fn quotes(
    tx: &Tx,
    req: &PriceRequest,
    base: &HashMap<Uuid, Vec<ecom_kernel::ports::dto::BasePrice>>,
) -> Result<Vec<PriceQuote>> {
    let groups = resolve_catalog_groups(tx, req.customer_id, req.company_id).await?;
    let catalogs: Vec<ResolvedCatalog> = groups.iter().flatten().cloned().collect();
    let mut out = Vec::new();
    for (index, variant_id) in req.variant_ids.iter().enumerate() {
        let quantity = req.quantity_at(index);
        if let Some(product_id) = variant_product(tx, *variant_id).await? {
            if product_blocked(tx, &catalogs, product_id).await? {
                continue;
            }
        }
        if let Some(amount) = list_price(tx, &groups, *variant_id, &req.currency, quantity).await? {
            out.push(PriceQuote {
                variant_id: *variant_id,
                amount,
                currency: req.currency.clone(),
            });
            continue;
        }
        if let Some(price) = base
            .get(variant_id)
            .and_then(|rows| rows.iter().find(|row| row.currency == req.currency))
        {
            out.push(PriceQuote {
                variant_id: *variant_id,
                amount: price.amount.clone(),
                currency: price.currency.clone(),
            });
        }
    }
    Ok(out)
}

async fn list_price(
    tx: &Tx,
    groups: &[Vec<ResolvedCatalog>],
    variant_id: Uuid,
    currency: &str,
    quantity: i32,
) -> Result<Option<String>> {
    for group in groups {
        let mut best: Option<(Decimal, i32, Uuid, String)> = None;
        for catalog in group {
            let Some(list_id) = owned_list(tx, catalog.id).await? else {
                continue;
            };
            let Some(amount) = rung(tx, list_id, variant_id, currency, quantity).await? else {
                continue;
            };
            let parsed = Decimal::from_str(&amount).unwrap_or(Decimal::ZERO);
            let take = match &best {
                None => true,
                Some((best_amount, best_pos, best_id, _)) => {
                    parsed < *best_amount
                        || (parsed == *best_amount
                            && (catalog.position < *best_pos
                                || (catalog.position == *best_pos && catalog.id < *best_id)))
                }
            };
            if take {
                best = Some((parsed, catalog.position, catalog.id, amount));
            }
        }
        if let Some((_, _, _, amount)) = best {
            return Ok(Some(amount));
        }
    }
    Ok(None)
}

async fn owned_list(tx: &Tx, catalog_id: Uuid) -> Result<Option<Uuid>> {
    let row = one(
        tx,
        "SELECT id FROM price_lists WHERE store_id = $1 AND catalog_id = $2 AND deleted_at IS NULL \
           AND status IN ('active', 'scheduled') \
           AND (starts_at IS NULL OR starts_at <= now()) \
           AND (ends_at IS NULL OR ends_at > now())",
        args![catalog_id],
    )
    .await?;
    match row {
        Some(row) => Ok(Some(id(&row, "id")?)),
        None => Ok(None),
    }
}

async fn rung(
    tx: &Tx,
    list_id: Uuid,
    variant_id: Uuid,
    currency: &str,
    quantity: i32,
) -> Result<Option<String>> {
    let mut q = Query::new(
        "SELECT amount, min_quantity, currency FROM prices \
         WHERE store_id = $1 AND price_list_id = ",
    );
    let list = q.bind(list_id);
    let variant = q.bind(variant_id);
    let code = q.bind(currency);
    q.sql.push_str(&format!(
        "{list} AND variant_id = {variant} AND currency = {code} AND deleted_at IS NULL \
         AND amount IS NOT NULL AND min_quantity <= "
    ));
    let qty = q.bind(quantity);
    q.sql.push_str(&qty);
    q.sql.push_str(" ORDER BY min_quantity DESC");
    let rows = all(tx, &q.sql, q.args).await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let code = currency_code(currency)?;
    let money = sql::money(tx, row, "amount", code)?.ok_or_else(|| sql::db_err("amount is null"))?;
    Ok(Some(sql::amount(money)))
}

fn currency_code(raw: &str) -> Result<CurrencyCode> {
    CurrencyCode::parse(raw).map_err(sql::db_err)
}

fn opt_id(row: &sea_orm::QueryResult, col: &str) -> Result<Option<Uuid>> {
    if get::<Option<Uuid>>(row, col).ok().flatten().is_some() {
        return Ok(get::<Option<Uuid>>(row, col)?);
    }
    if let Ok(Some(raw)) = row.try_get::<Option<Vec<u8>>>("", col) {
        return Ok(Some(Uuid::from_slice(&raw).map_err(sql::db_err)?));
    }
    if let Ok(Some(raw)) = row.try_get::<Option<String>>("", col) {
        return Ok(Some(Uuid::parse_str(&raw).map_err(sql::db_err)?));
    }
    Ok(None)
}

fn opt_i32(row: &sea_orm::QueryResult, col: &str) -> Result<Option<i32>> {
    if let Ok(value) = row.try_get::<Option<i32>>("", col) {
        return Ok(value);
    }
    if let Ok(value) = row.try_get::<Option<i64>>("", col) {
        return Ok(value.map(|n| n as i32));
    }
    Ok(None)
}

pub(crate) fn blocked_error() -> WorkflowError {
    WorkflowError::new("not_orderable", "product is not sold on this catalog")
}

pub(crate) fn quantity_error() -> WorkflowError {
    WorkflowError::new(
        "quantity_below_catalog_rule",
        "quantity is below the catalog rule",
    )
}
