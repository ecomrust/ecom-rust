//! Price lists, catalog-owned lists, and quantity-break writes.

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use serde::Serialize;
use uuid::Uuid;

use crate::sql::{self, Result, all, args, begin_write, exec, get, id, one};

#[derive(Clone, Debug, Serialize)]
pub struct PriceList {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub status: String,
    pub position: i32,
    pub match_policy: String,
    pub catalog_id: Option<Uuid>,
    pub standalone: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct PriceListProduct {
    pub product_id: Uuid,
    pub variant_id: Uuid,
    pub min_quantity: i32,
    pub amount: Option<String>,
    pub currency: String,
}

#[derive(Clone, Debug, Default)]
pub struct PriceListInput {
    pub name: Option<String>,
    pub description: Option<String>,
}

fn missing() -> WorkflowError {
    WorkflowError::new("not_found", "price list was not found")
}

fn name_of(raw: &str) -> Result<String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 255 {
        return Err(WorkflowError::invalid("name", "is invalid"));
    }
    Ok(name.to_string())
}

fn opt_uuid(tx: &Tx, row: &sea_orm::QueryResult, col: &str) -> Result<Option<Uuid>> {
    match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            if let Ok(id) = row.try_get::<Option<Uuid>>("", col) {
                return Ok(id);
            }
            Ok(row
                .try_get::<Option<String>>("", col)
                .map_err(sql::db_err)?
                .map(|raw| Uuid::parse_str(&raw).map_err(sql::db_err))
                .transpose()?)
        }
        ecom_db::Dialect::Sqlite => row
            .try_get::<Option<Vec<u8>>>("", col)
            .map_err(sql::db_err)?
            .map(|raw| Uuid::from_slice(&raw).map_err(sql::db_err))
            .transpose(),
    }
}

fn int_col(row: &sea_orm::QueryResult, col: &str) -> Result<i32> {
    row.try_get::<i32>("", col)
        .or_else(|_| row.try_get::<i64>("", col).map(|n| n as i32))
        .map_err(sql::db_err)
}

fn read_list(tx: &Tx, row: &sea_orm::QueryResult) -> Result<PriceList> {
    let catalog_id = opt_uuid(tx, row, "catalog_id")?;
    Ok(PriceList {
        id: id(row, "id")?,
        name: get(row, "name")?,
        description: get(row, "description")?,
        status: get(row, "status")?,
        position: int_col(row, "position")?,
        match_policy: get(row, "match_policy")?,
        catalog_id,
        standalone: catalog_id.is_none(),
    })
}

async fn name_taken(tx: &Tx, name: &str, except: Option<Uuid>) -> Result<bool> {
    let row = match except {
        Some(list) => {
            one(
                tx,
                "SELECT id FROM price_lists WHERE store_id = $1 AND lower(name) = lower($2) AND deleted_at IS NULL AND id <> $3",
                args![name, list],
            )
            .await?
        }
        None => {
            one(
                tx,
                "SELECT id FROM price_lists WHERE store_id = $1 AND lower(name) = lower($2) AND deleted_at IS NULL",
                args![name],
            )
            .await?
        }
    };
    Ok(row.is_some())
}

async fn load(tx: &Tx, list: Uuid) -> Result<PriceList> {
    let row = one(
        tx,
        "SELECT id, name, description, status, position, match_policy, catalog_id FROM price_lists \
         WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![list],
    )
    .await?
    .ok_or_else(missing)?;
    read_list(tx, &row)
}

pub async fn list(tx: &Tx) -> Result<Vec<PriceList>> {
    let rows = all(
        tx,
        "SELECT id, name, description, status, position, match_policy, catalog_id FROM price_lists \
         WHERE store_id = $1 AND deleted_at IS NULL ORDER BY position, name, id",
        vec![],
    )
    .await?;
    rows.iter().map(|row| read_list(tx, row)).collect()
}

pub async fn show(tx: &Tx, list: Uuid) -> Result<PriceList> {
    load(tx, list).await
}

pub async fn create(tx: &mut Tx, input: PriceListInput) -> Result<PriceList> {
    begin_write(tx).await?;
    let name = name_of(input.name.as_deref().unwrap_or(""))?;
    if name_taken(tx, &name, None).await? {
        return Err(WorkflowError::invalid("name", "is already used"));
    }
    let list = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO price_lists (id, store_id, name, description, position, status, match_policy, adjust_compare_at, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, 0, 'draft', 'all', $5, now(), now())",
        args![list, name, input.description, false],
    )
    .await?;
    load(tx, list).await
}

pub async fn create_owned(tx: &mut Tx, catalog: Uuid, name: &str) -> Result<PriceList> {
    begin_write(tx).await?;
    if let Some(existing) = owned(tx, catalog).await? {
        return load(tx, existing).await;
    }
    let mut list_name = name_of(name)?;
    if name_taken(tx, &list_name, None).await? {
        list_name = format!("{list_name} {}", &catalog.to_string()[..8]);
    }
    let list = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO price_lists (id, store_id, name, description, position, status, match_policy, catalog_id, adjust_compare_at, created_at, updated_at) \
         VALUES ($2, $1, $3, NULL, 0, 'inactive', 'all', $4, $5, now(), now())",
        args![list, list_name, catalog, false],
    )
    .await?;
    load(tx, list).await
}

async fn owned(tx: &Tx, catalog: Uuid) -> Result<Option<Uuid>> {
    let row = one(
        tx,
        "SELECT id FROM price_lists WHERE store_id = $1 AND catalog_id = $2 AND deleted_at IS NULL",
        args![catalog],
    )
    .await?;
    match row {
        Some(row) => Ok(Some(id(&row, "id")?)),
        None => Ok(None),
    }
}

pub async fn update(tx: &mut Tx, list: Uuid, input: PriceListInput) -> Result<PriceList> {
    begin_write(tx).await?;
    let current = load(tx, list).await?;
    let name = match input.name.as_deref() {
        Some(raw) => name_of(raw)?,
        None => current.name,
    };
    if name_taken(tx, &name, Some(list)).await? {
        return Err(WorkflowError::invalid("name", "is already used"));
    }
    let description = input.description.or(current.description);
    exec(
        tx,
        "UPDATE price_lists SET name = $3, description = $4, updated_at = now() \
         WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![list, name, description],
    )
    .await?;
    load(tx, list).await
}

pub async fn set_status(tx: &mut Tx, list: Uuid, status: &str) -> Result<PriceList> {
    begin_write(tx).await?;
    load(tx, list).await?;
    if status == "active" {
        let row = one(
            tx,
            "SELECT id FROM prices WHERE store_id = $1 AND price_list_id = $2 AND deleted_at IS NULL LIMIT 1",
            args![list],
        )
        .await?;
        if row.is_none() {
            return Err(WorkflowError::invalid(
                "status",
                "needs a price before it can activate",
            ));
        }
    }
    exec(
        tx,
        "UPDATE price_lists SET status = $3, updated_at = now() WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![list, status],
    )
    .await?;
    load(tx, list).await
}

pub async fn delete(tx: &mut Tx, list: Uuid) -> Result<()> {
    begin_write(tx).await?;
    let current = load(tx, list).await?;
    if current.catalog_id.is_some() {
        return Err(WorkflowError::invalid(
            "id",
            "a catalog-owned list is deleted with its catalog",
        ));
    }
    exec(
        tx,
        "UPDATE prices SET deleted_at = now(), updated_at = now() \
         WHERE store_id = $1 AND price_list_id = $2 AND deleted_at IS NULL",
        args![list],
    )
    .await?;
    exec(
        tx,
        "UPDATE price_lists SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![list],
    )
    .await?;
    Ok(())
}

pub async fn products(tx: &Tx, list: Uuid) -> Result<Vec<PriceListProduct>> {
    load(tx, list).await?;
    let rows = all(
        tx,
        "SELECT v.product_id, p.variant_id, p.min_quantity, p.amount, p.currency \
         FROM prices p JOIN variants v ON v.store_id = p.store_id AND v.id = p.variant_id \
         WHERE p.store_id = $1 AND p.price_list_id = $2 AND p.deleted_at IS NULL AND v.deleted_at IS NULL \
         ORDER BY v.product_id, p.variant_id, p.min_quantity",
        args![list],
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        let currency: String = get(&row, "currency")?;
        let code = ecom_types::CurrencyCode::parse(&currency).map_err(sql::db_err)?;
        let amount = sql::money(tx, &row, "amount", code)?.map(sql::amount);
        out.push(PriceListProduct {
            product_id: id(&row, "product_id")?,
            variant_id: id(&row, "variant_id")?,
            min_quantity: int_col(&row, "min_quantity")?,
            amount,
            currency,
        });
    }
    Ok(out)
}

async fn store_currency(tx: &Tx) -> Result<String> {
    let row = one(
        tx,
        "SELECT currency FROM markets WHERE store_id = $1 AND is_default AND deleted_at IS NULL",
        vec![],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("not_found", "default market was not found"))?;
    get(&row, "currency")
}

pub async fn add_products(tx: &mut Tx, list: Uuid, product_ids: &[Uuid]) -> Result<u32> {
    begin_write(tx).await?;
    load(tx, list).await?;
    let currency = store_currency(tx).await?;
    let mut added = 0;
    for product in product_ids {
        let variants = all(
            tx,
            "SELECT id FROM variants WHERE store_id = $1 AND product_id = $2 AND deleted_at IS NULL",
            args![*product],
        )
        .await?;
        if variants.is_empty() {
            return Err(WorkflowError::invalid("product_ids", "is not a product"));
        }
        for row in variants {
            let variant = id(&row, "id")?;
            let exists = one(
                tx,
                "SELECT id FROM prices WHERE store_id = $1 AND price_list_id = $2 AND variant_id = $3 \
                 AND currency = $4 AND min_quantity = 1 AND deleted_at IS NULL",
                args![list, variant, currency.as_str()],
            )
            .await?;
            if exists.is_some() {
                continue;
            }
            let wrote = exec(
                tx,
                "INSERT INTO prices (id, store_id, variant_id, price_list_id, currency, amount, min_quantity, created_at, updated_at) \
                 VALUES ($2, $1, $3, $4, $5, NULL, 1, now(), now()) \
                 ON CONFLICT (store_id, price_list_id, variant_id, currency, min_quantity) \
                 WHERE price_list_id IS NOT NULL AND deleted_at IS NULL \
                 DO NOTHING",
                args![Uuid::now_v7(), variant, list, currency.as_str()],
            )
            .await?;
            added += wrote as u32;
        }
    }
    Ok(added)
}

pub async fn remove_products(tx: &mut Tx, list: Uuid, product_ids: &[Uuid]) -> Result<u32> {
    begin_write(tx).await?;
    load(tx, list).await?;
    let mut removed = 0;
    for product in product_ids {
        removed += exec(
            tx,
            "UPDATE prices SET deleted_at = now(), updated_at = now() \
             WHERE store_id = $1 AND price_list_id = $2 AND deleted_at IS NULL \
               AND variant_id IN (SELECT id FROM variants WHERE store_id = $1 AND product_id = $3)",
            args![list, *product],
        )
        .await? as u32;
    }
    Ok(removed)
}

pub async fn require_live(tx: &Tx, list: Uuid) -> Result<()> {
    load(tx, list).await.map(|_| ())
}
