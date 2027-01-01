//! Catalogs, assortment, quantity rules, and audience assignments.

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use serde::Serialize;
use uuid::Uuid;

use crate::sql::{self, Res, all, args, begin_write, exec, get, id, int, one, opt_id, opt_int};

#[derive(Clone, Debug, Serialize)]
pub struct Catalog {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub status: String,
    pub position: i32,
    pub minimum_order_quantity: Option<i32>,
    pub order_multiple: Option<i32>,
    pub products_count: i32,
    pub price_list_id: Option<Uuid>,
    pub assignments: Vec<CatalogAssignment>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CatalogAssignment {
    pub id: Uuid,
    pub catalog_id: Uuid,
    pub audience_type: String,
    pub customer_group_id: Option<Uuid>,
    pub company_id: Option<Uuid>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CatalogProduct {
    pub product_id: Uuid,
    pub name: String,
    pub variants: Vec<CatalogVariantPrice>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CatalogVariantPrice {
    pub variant_id: Uuid,
    pub price: Option<CatalogMoney>,
    pub source: Option<String>,
    pub breaks: Vec<CatalogBreak>,
    pub quantity_rule: Option<CatalogRule>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CatalogMoney {
    pub amount: String,
    pub currency: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct CatalogBreak {
    pub min_quantity: i32,
    pub amount: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct CatalogRule {
    pub minimum_order_quantity: Option<i32>,
    pub order_multiple: Option<i32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct QuantityRule {
    pub variant_id: Uuid,
    pub product_id: Uuid,
    pub minimum_order_quantity: Option<i32>,
    pub order_multiple: Option<i32>,
}

#[derive(Clone, Debug, Default)]
pub struct CatalogInput {
    pub name: Option<String>,
    pub description: Option<String>,
    pub minimum_order_quantity: Option<Option<i32>>,
    pub order_multiple: Option<Option<i32>>,
}

#[derive(Clone, Debug)]
pub struct QuantityTerm {
    pub product_id: Option<Uuid>,
    pub variant_id: Option<Uuid>,
    pub minimum_order_quantity: Option<i32>,
    pub order_multiple: Option<i32>,
}

fn missing() -> WorkflowError {
    WorkflowError::new("not_found", "catalog was not found")
}

fn name_of(raw: &str) -> Res<String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 255 {
        return Err(WorkflowError::invalid("name", "is invalid"));
    }
    Ok(name.to_string())
}

fn positive(field: &'static str, value: Option<i32>) -> Res<Option<i32>> {
    match value {
        Some(n) if n <= 0 => Err(WorkflowError::invalid(field, "must be greater than 0")),
        other => Ok(other),
    }
}

fn read_catalog(tx: &Tx, row: &sea_orm::QueryResult) -> Res<Catalog> {
    Ok(Catalog {
        id: id(tx, row, "id")?,
        name: get(row, "name")?,
        description: get(row, "description")?,
        status: get(row, "status")?,
        position: int(row, "position")?,
        minimum_order_quantity: opt_int(row, "minimum_order_quantity")?,
        order_multiple: opt_int(row, "order_multiple")?,
        products_count: int(row, "products_count")?,
        price_list_id: None,
        assignments: Vec::new(),
    })
}

async fn load(tx: &Tx, catalog: Uuid) -> Res<Catalog> {
    let row = one(
        tx,
        "SELECT id, name, description, status, position, minimum_order_quantity, order_multiple, products_count \
         FROM catalogs WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![catalog],
    )
    .await?
    .ok_or_else(missing)?;
    let mut catalog = read_catalog(tx, &row)?;
    catalog.price_list_id = owned_list(tx, catalog.id).await?;
    catalog.assignments = assignments(tx, catalog.id).await?;
    Ok(catalog)
}

async fn owned_list(tx: &Tx, catalog: Uuid) -> Res<Option<Uuid>> {
    let row = one(
        tx,
        "SELECT id FROM price_lists WHERE store_id = $1 AND catalog_id = $2 AND deleted_at IS NULL",
        args![catalog],
    )
    .await?;
    match row {
        Some(row) => Ok(Some(id(tx, &row, "id")?)),
        None => Ok(None),
    }
}

async fn assignments(tx: &Tx, catalog: Uuid) -> Res<Vec<CatalogAssignment>> {
    let rows = all(
        tx,
        "SELECT id, catalog_id, audience_type, customer_group_id, company_id \
         FROM catalog_assignments WHERE store_id = $1 AND catalog_id = $2 ORDER BY id",
        args![catalog],
    )
    .await?;
    rows.iter()
        .map(|row| {
            Ok(CatalogAssignment {
                id: id(tx, row, "id")?,
                catalog_id: id(tx, row, "catalog_id")?,
                audience_type: get(row, "audience_type")?,
                customer_group_id: opt_id(tx, row, "customer_group_id")?,
                company_id: opt_id(tx, row, "company_id")?,
            })
        })
        .collect()
}

pub async fn list(tx: &Tx) -> Res<Vec<Catalog>> {
    let rows = all(
        tx,
        "SELECT id, name, description, status, position, minimum_order_quantity, order_multiple, products_count \
         FROM catalogs WHERE store_id = $1 AND deleted_at IS NULL ORDER BY position, id",
        vec![],
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        let mut catalog = read_catalog(tx, &row)?;
        catalog.price_list_id = owned_list(tx, catalog.id).await?;
        catalog.assignments = assignments(tx, catalog.id).await?;
        out.push(catalog);
    }
    Ok(out)
}

pub async fn show(tx: &Tx, catalog: Uuid) -> Res<Catalog> {
    load(tx, catalog).await
}

pub async fn create(tx: &mut Tx, input: CatalogInput) -> Res<Catalog> {
    begin_write(tx, "catalogs").await?;
    let name = name_of(input.name.as_deref().unwrap_or(""))?;
    let minimum = positive("minimum_order_quantity", input.minimum_order_quantity.flatten())?;
    let multiple = positive("order_multiple", input.order_multiple.flatten())?;
    let catalog = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO catalogs (id, store_id, name, description, status, position, minimum_order_quantity, order_multiple, products_count, lock_version, metadata, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, 'inactive', 0, $5, $6, 0, 0, '{}', now(), now())",
        args![catalog, name, input.description, minimum, multiple],
    )
    .await?;
    load(tx, catalog).await
}

pub async fn update(tx: &mut Tx, catalog: Uuid, input: CatalogInput) -> Res<Catalog> {
    begin_write(tx, "catalogs").await?;
    let current = load(tx, catalog).await?;
    let name = match input.name.as_deref() {
        Some(raw) => name_of(raw)?,
        None => current.name,
    };
    let description = input.description.or(current.description);
    let minimum = match input.minimum_order_quantity {
        Some(value) => positive("minimum_order_quantity", value)?,
        None => current.minimum_order_quantity,
    };
    let multiple = match input.order_multiple {
        Some(value) => positive("order_multiple", value)?,
        None => current.order_multiple,
    };
    exec(
        tx,
        "UPDATE catalogs SET name = $3, description = $4, minimum_order_quantity = $5, order_multiple = $6, \
         lock_version = lock_version + 1, updated_at = now() \
         WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![catalog, name, description, minimum, multiple],
    )
    .await?;
    load(tx, catalog).await
}

pub async fn set_status(tx: &mut Tx, catalog: Uuid, status: &str) -> Res<Catalog> {
    begin_write(tx, "catalogs").await?;
    let current = load(tx, catalog).await?;
    if status == "active" && current.assignments.is_empty() {
        return Err(WorkflowError::new(
            "audience_required",
            "activate a catalog after assigning it",
        ));
    }
    exec(
        tx,
        "UPDATE catalogs SET status = $3, updated_at = now() WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![catalog, status],
    )
    .await?;
    let list_status = if status == "active" { "active" } else { "inactive" };
    exec(
        tx,
        "UPDATE price_lists SET status = $3, updated_at = now() \
         WHERE store_id = $1 AND catalog_id = $2 AND deleted_at IS NULL",
        args![catalog, list_status],
    )
    .await?;
    load(tx, catalog).await
}

pub async fn delete(tx: &mut Tx, catalog: Uuid) -> Res<()> {
    begin_write(tx, "catalogs").await?;
    load(tx, catalog).await?;
    exec(
        tx,
        "UPDATE price_lists SET deleted_at = now(), updated_at = now() \
         WHERE store_id = $1 AND catalog_id = $2 AND deleted_at IS NULL",
        args![catalog],
    )
    .await?;
    exec(
        tx,
        "UPDATE catalogs SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![catalog],
    )
    .await?;
    Ok(())
}

async fn refresh_count(tx: &Tx, catalog: Uuid) -> Res<()> {
    let row = one(
        tx,
        "SELECT CAST(count(*) AS BIGINT) AS n FROM catalog_products WHERE store_id = $1 AND catalog_id = $2",
        args![catalog],
    )
    .await?
    .ok_or_else(|| sql::internal("catalog product count missing"))?;
    let count = row
        .try_get::<i64>("", "n")
        .or_else(|_| row.try_get::<i32>("", "n").map(i64::from))
        .map_err(sql::internal)? as i32;
    exec(
        tx,
        "UPDATE catalogs SET products_count = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![catalog, count],
    )
    .await?;
    Ok(())
}

pub async fn products(tx: &Tx, catalog: Uuid, currency: Option<&str>) -> Res<Vec<CatalogProduct>> {
    load(tx, catalog).await?;
    let currency = match currency {
        Some(code) if !code.trim().is_empty() => code.trim().to_ascii_uppercase(),
        _ => store_currency(tx).await?,
    };
    let list = owned_list(tx, catalog).await?;
    let rows = all(
        tx,
        "SELECT p.id AS product_id, p.name FROM catalog_products c \
         JOIN products p ON p.store_id = c.store_id AND p.id = c.product_id \
         WHERE c.store_id = $1 AND c.catalog_id = $2 AND p.deleted_at IS NULL \
         ORDER BY p.name, p.id",
        args![catalog],
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        let product_id = id(tx, &row, "product_id")?;
        let mut variants = Vec::new();
        for variant in variants_of(tx, product_id).await? {
            variants.push(variant_price(tx, catalog, list, variant, &currency).await?);
        }
        out.push(CatalogProduct {
            product_id,
            name: get(&row, "name")?,
            variants,
        });
    }
    Ok(out)
}

async fn store_currency(tx: &Tx) -> Res<String> {
    let row = one(
        tx,
        "SELECT currency FROM markets WHERE store_id = $1 AND is_default AND deleted_at IS NULL",
        vec![],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("not_found", "default market was not found"))?;
    get(&row, "currency")
}

fn money_text(tx: &Tx, row: &sea_orm::QueryResult, col: &str, currency: &str) -> Res<Option<String>> {
    let code = ecom_types::CurrencyCode::parse(currency).map_err(sql::internal)?;
    let amount = match tx.dialect() {
        ecom_db::Dialect::Postgres => row.try_get::<Option<rust_decimal::Decimal>>("", col).ok().flatten(),
        ecom_db::Dialect::Sqlite => row
            .try_get::<Option<i64>>("", col)
            .ok()
            .flatten()
            .map(|n| ecom_db::DbDecimal::<4>::from_sqlite_integer(n).0),
    };
    Ok(amount.map(|mut value| {
        value = value.normalize();
        if value.scale() < code.exponent() {
            value.rescale(code.exponent());
        }
        value.to_string()
    }))
}

async fn variant_price(
    tx: &Tx,
    catalog: Uuid,
    list: Option<Uuid>,
    variant: Uuid,
    currency: &str,
) -> Res<CatalogVariantPrice> {
    let mut breaks = Vec::new();
    if let Some(list) = list {
        let rows = all(
            tx,
            "SELECT min_quantity, amount FROM prices \
             WHERE store_id = $1 AND price_list_id = $2 AND variant_id = $3 AND currency = $4 \
               AND deleted_at IS NULL AND amount IS NOT NULL \
             ORDER BY min_quantity",
            args![list, variant, currency],
        )
        .await?;
        for row in rows {
            if let Some(amount) = money_text(tx, &row, "amount", currency)? {
                breaks.push(CatalogBreak {
                    min_quantity: int(&row, "min_quantity")?,
                    amount,
                });
            }
        }
    }
    let base = one(
        tx,
        "SELECT amount FROM prices WHERE store_id = $1 AND variant_id = $2 AND currency = $3 \
         AND price_list_id IS NULL AND deleted_at IS NULL",
        args![variant, currency],
    )
    .await?;
    let base_amount = match base {
        Some(row) => money_text(tx, &row, "amount", currency)?,
        None => None,
    };
    let (price, source) = if let Some(first) = breaks.first() {
        (
            Some(CatalogMoney {
                amount: first.amount.clone(),
                currency: currency.to_string(),
            }),
            Some("price_list".to_string()),
        )
    } else if let Some(amount) = base_amount {
        (
            Some(CatalogMoney {
                amount,
                currency: currency.to_string(),
            }),
            Some("base".to_string()),
        )
    } else {
        (None, None)
    };
    let rule = one(
        tx,
        "SELECT minimum_order_quantity, order_multiple FROM catalog_quantity_rules \
         WHERE store_id = $1 AND catalog_id = $2 AND variant_id = $3",
        args![catalog, variant],
    )
    .await?;
    let quantity_rule = match rule {
        Some(row) => Some(CatalogRule {
            minimum_order_quantity: opt_int(&row, "minimum_order_quantity")?,
            order_multiple: opt_int(&row, "order_multiple")?,
        }),
        None => None,
    };
    Ok(CatalogVariantPrice {
        variant_id: variant,
        price,
        source,
        breaks,
        quantity_rule,
    })
}

pub async fn add_products(tx: &mut Tx, catalog: Uuid, product_ids: &[Uuid]) -> Res<u32> {
    begin_write(tx, "catalogs").await?;
    load(tx, catalog).await?;
    let mut added = 0;
    for product in product_ids {
        let found = one(
            tx,
            "SELECT id FROM products WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
            args![*product],
        )
        .await?;
        if found.is_none() {
            return Err(WorkflowError::invalid("product_ids", "is not a product"));
        }
        let exists = one(
            tx,
            "SELECT id FROM catalog_products WHERE store_id = $1 AND catalog_id = $2 AND product_id = $3",
            args![catalog, *product],
        )
        .await?;
        if exists.is_some() {
            continue;
        }
        exec(
            tx,
            "INSERT INTO catalog_products (id, store_id, catalog_id, product_id, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, now(), now())",
            args![Uuid::now_v7(), catalog, *product],
        )
        .await?;
        added += 1;
    }
    refresh_count(tx, catalog).await?;
    Ok(added)
}

pub async fn remove_products(tx: &mut Tx, catalog: Uuid, product_ids: &[Uuid]) -> Res<u32> {
    begin_write(tx, "catalogs").await?;
    load(tx, catalog).await?;
    let mut removed = 0;
    for product in product_ids {
        removed += exec(
            tx,
            "DELETE FROM catalog_products WHERE store_id = $1 AND catalog_id = $2 AND product_id = $3",
            args![catalog, *product],
        )
        .await? as u32;
    }
    refresh_count(tx, catalog).await?;
    Ok(removed)
}

async fn variants_of(tx: &Tx, product: Uuid) -> Res<Vec<Uuid>> {
    let rows = all(
        tx,
        "SELECT id FROM variants WHERE store_id = $1 AND product_id = $2 AND deleted_at IS NULL",
        args![product],
    )
    .await?;
    rows.iter().map(|row| id(tx, row, "id")).collect()
}

pub async fn put_quantity_rules(tx: &mut Tx, catalog: Uuid, terms: &[QuantityTerm]) -> Res<u32> {
    begin_write(tx, "catalogs").await?;
    load(tx, catalog).await?;
    let mut updated = 0;
    for term in terms {
        let minimum = positive("minimum_order_quantity", term.minimum_order_quantity)?;
        let multiple = positive("order_multiple", term.order_multiple)?;
        let variants = match (term.variant_id, term.product_id) {
            (Some(variant), None) => {
                let found = one(
                    tx,
                    "SELECT id FROM variants WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
                    args![variant],
                )
                .await?;
                if found.is_none() {
                    return Err(WorkflowError::invalid("variant_id", "is not a variant"));
                }
                vec![variant]
            }
            (None, Some(product)) => {
                let found = one(
                    tx,
                    "SELECT id FROM products WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
                    args![product],
                )
                .await?;
                if found.is_none() {
                    return Err(WorkflowError::invalid("product_id", "is not a product"));
                }
                variants_of(tx, product).await?
            }
            _ => {
                return Err(WorkflowError::invalid(
                    "terms",
                    "names one product or one variant",
                ));
            }
        };
        for variant in variants {
            exec(
                tx,
                "DELETE FROM catalog_quantity_rules WHERE store_id = $1 AND catalog_id = $2 AND variant_id = $3",
                args![catalog, variant],
            )
            .await?;
            if minimum.is_some() || multiple.is_some() {
                exec(
                    tx,
                    "INSERT INTO catalog_quantity_rules (id, store_id, catalog_id, variant_id, minimum_order_quantity, order_multiple, created_at, updated_at) \
                     VALUES ($2, $1, $3, $4, $5, $6, now(), now())",
                    args![Uuid::now_v7(), catalog, variant, minimum, multiple],
                )
                .await?;
            }
            updated += 1;
        }
    }
    Ok(updated)
}

pub async fn quantity_rules(tx: &Tx, catalog: Uuid) -> Res<Vec<QuantityRule>> {
    load(tx, catalog).await?;
    let rows = all(
        tx,
        "SELECT r.variant_id, v.product_id, r.minimum_order_quantity, r.order_multiple \
         FROM catalog_quantity_rules r \
         JOIN variants v ON v.store_id = r.store_id AND v.id = r.variant_id \
         WHERE r.store_id = $1 AND r.catalog_id = $2 ORDER BY r.variant_id",
        args![catalog],
    )
    .await?;
    rows.iter()
        .map(|row| {
            Ok(QuantityRule {
                variant_id: id(tx, row, "variant_id")?,
                product_id: id(tx, row, "product_id")?,
                minimum_order_quantity: opt_int(row, "minimum_order_quantity")?,
                order_multiple: opt_int(row, "order_multiple")?,
            })
        })
        .collect()
}

pub async fn assign(
    tx: &mut Tx,
    catalog: Uuid,
    audience_type: &str,
    audience_id: Uuid,
) -> Res<CatalogAssignment> {
    begin_write(tx, "catalogs").await?;
    load(tx, catalog).await?;
    let (group, company) = match audience_type {
        "customer_group" => {
            let found = one(
                tx,
                "SELECT id FROM customer_groups WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
                args![audience_id],
            )
            .await?;
            if found.is_none() {
                return Err(WorkflowError::new("not_found", "customer group was not found"));
            }
            (Some(audience_id), None)
        }
        "company" => {
            let found = one(
                tx,
                "SELECT id FROM companies WHERE store_id = $1 AND id = $2",
                args![audience_id],
            )
            .await?;
            if found.is_none() {
                return Err(WorkflowError::new("not_found", "company was not found"));
            }
            (None, Some(audience_id))
        }
        _ => {
            return Err(WorkflowError::invalid(
                "audience_type",
                "names one customer group or one company",
            ));
        }
    };
    let existing = match (group, company) {
        (Some(group), None) => {
            one(
                tx,
                "SELECT id FROM catalog_assignments WHERE store_id = $1 AND catalog_id = $2 AND customer_group_id = $3",
                args![catalog, group],
            )
            .await?
        }
        (None, Some(company)) => {
            one(
                tx,
                "SELECT id FROM catalog_assignments WHERE store_id = $1 AND catalog_id = $2 AND company_id = $3",
                args![catalog, company],
            )
            .await?
        }
        _ => None,
    };
    if existing.is_some() {
        return Err(WorkflowError::new("conflict", "catalog is already assigned"));
    }
    let assignment = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO catalog_assignments (id, store_id, catalog_id, audience_type, customer_group_id, company_id, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, now(), now())",
        args![assignment, catalog, audience_type, group, company],
    )
    .await?;
    Ok(CatalogAssignment {
        id: assignment,
        catalog_id: catalog,
        audience_type: audience_type.to_string(),
        customer_group_id: group,
        company_id: company,
    })
}

pub async fn unassign(tx: &mut Tx, assignment: Uuid) -> Res<()> {
    begin_write(tx, "catalogs").await?;
    let removed = exec(
        tx,
        "DELETE FROM catalog_assignments WHERE store_id = $1 AND id = $2",
        args![assignment],
    )
    .await?;
    if removed == 0 {
        return Err(WorkflowError::new(
            "not_found",
            "catalog assignment was not found",
        ));
    }
    Ok(())
}
