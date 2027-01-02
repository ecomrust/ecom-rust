//! Store listing, category visibility, and search-document writes.

use ecom_db::Dialect;
use ecom_kernel::ports::dto::WorkflowError;
use ecom_kernel::ports::Ports;
use ecom_kernel::Tx;
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

use crate::sql::{backend, parse_uuid, uuid_val};
use crate::{ProductView, db_err, load_products};

pub const STORE_PAGE_SIZE: usize = 24;

#[derive(Clone, Debug, Default)]
pub struct StoreListQuery {
    pub cursor: Option<Uuid>,
    pub category_id: Option<Uuid>,
    pub product_ids: Option<Vec<Uuid>>,
    pub price_gte: Option<String>,
    pub price_lte: Option<String>,
    pub prices_hidden: bool,
}

#[derive(Clone, Debug)]
pub struct StoreProductPage {
    pub products: Vec<ProductView>,
    pub next_cursor: Option<Uuid>,
    pub has_more: bool,
    pub total_count: usize,
}

pub async fn store_products(
    tx: &Tx,
    ports: &Ports,
    channel: Uuid,
    query: StoreListQuery,
) -> Result<StoreProductPage, WorkflowError> {
    store_products_for(tx, ports, channel, query, crate::PriceBuyer::default()).await
}

pub async fn store_products_for(
    tx: &Tx,
    ports: &Ports,
    channel: Uuid,
    query: StoreListQuery,
    buyer: crate::PriceBuyer,
) -> Result<StoreProductPage, WorkflowError> {
    let mut ids = candidate_ids(tx, query.category_id, query.product_ids.as_deref()).await?;
    if query.product_ids.is_some() {
        if let Some(category_id) = query.category_id {
            let in_category = candidate_ids(tx, Some(category_id), None).await?;
            ids.retain(|id| in_category.contains(id));
        }
    }
    ids.sort();
    let visible = ports
        .catalog_domain
        .visible_products(tx, channel, &ids)
        .await?;
    let mut visible = visible;
    visible.sort();
    let mut kept = Vec::new();
    for id in visible {
        let blocked = ports
            .pricing
            .catalog_blocks_product(
                tx,
                &ecom_kernel::ports::dto::PriceRequest {
                    variant_ids: Vec::new(),
                    currency: String::new(),
                    customer_id: buyer.customer_id,
                    company_id: buyer.company_id,
                    quantities: Vec::new(),
                },
                id,
            )
            .await?;
        if !blocked {
            kept.push(id);
        }
    }
    let price_filter = !query.prices_hidden && (query.price_gte.is_some() || query.price_lte.is_some());
    if price_filter {
        let mut products = load_products(tx, ports, &kept).await?;
        products.retain(|product| product.status == "active");
        crate::apply_buyer_prices(tx, ports, &mut products, buyer).await?;
        products.sort_by_key(|product| product.id);
        products.retain(|product| {
            price_in_range(product, query.price_gte.as_deref(), query.price_lte.as_deref())
        });
        let total_count = products.len();
        if let Some(cursor) = query.cursor {
            products.retain(|product| product.id > cursor);
        }
        let has_more = products.len() > STORE_PAGE_SIZE;
        products.truncate(STORE_PAGE_SIZE);
        let next_cursor = if has_more {
            products.last().map(|product| product.id)
        } else {
            None
        };
        return Ok(StoreProductPage {
            products,
            next_cursor,
            has_more,
            total_count,
        });
    }
    let total_count = kept.len();
    if let Some(cursor) = query.cursor {
        kept.retain(|id| *id > cursor);
    }
    let has_more = kept.len() > STORE_PAGE_SIZE;
    kept.truncate(STORE_PAGE_SIZE);
    let next_cursor = if has_more {
        kept.last().copied()
    } else {
        None
    };
    let mut products = load_products(tx, ports, &kept).await?;
    products.retain(|product| product.status == "active");
    crate::apply_buyer_prices(tx, ports, &mut products, buyer).await?;
    Ok(StoreProductPage {
        products,
        next_cursor,
        has_more,
        total_count,
    })
}

fn price_in_range(product: &ProductView, gte: Option<&str>, lte: Option<&str>) -> bool {
    if gte.is_none() && lte.is_none() {
        return true;
    }
    let Some(price) = product.price.as_ref() else {
        return false;
    };
    let Ok(amount) = ecom_types::parse_canonical_amount(&price.amount) else {
        return false;
    };
    if let Some(raw) = gte {
        let Ok(min) = ecom_types::parse_canonical_amount(raw) else {
            return false;
        };
        if amount < min {
            return false;
        }
    }
    if let Some(raw) = lte {
        let Ok(max) = ecom_types::parse_canonical_amount(raw) else {
            return false;
        };
        if amount > max {
            return false;
        }
    }
    true
}

pub async fn store_categories(
    tx: &Tx,
    channel: Uuid,
) -> Result<Vec<crate::CategoryView>, WorkflowError> {
    let all = crate::list_categories(tx).await?;
    let mut out = Vec::new();
    for category in all {
        if category_visible(tx, channel, category.id).await? {
            out.push(category);
        }
    }
    Ok(out)
}

pub async fn store_category(
    tx: &Tx,
    channel: Uuid,
    id_or_permalink: &str,
) -> Result<crate::CategoryView, WorkflowError> {
    let category = find_category(tx, id_or_permalink).await?;
    if !category_visible(tx, channel, category.id).await? {
        return Err(WorkflowError::new("not_found", "category was not found"));
    }
    Ok(category)
}

pub async fn publish_category_row(tx: &mut Tx, id: Uuid) -> Result<(), WorkflowError> {
    let channel_sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM channels WHERE store_id = $1::uuid AND is_default = TRUE LIMIT 1"
        }
        Dialect::Sqlite => "SELECT id FROM channels WHERE store_id = ? AND is_default = 1 LIMIT 1",
    };
    let channel = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            channel_sql,
            [uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "default channel was not found"))?;
    let channel = parse_uuid(tx.dialect(), &channel, "id")
        .map_err(|e| WorkflowError::new("internal_error", e))?;
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO category_publications (id, store_id, category_id, channel_id, published_at, announced, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, now(), FALSE, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO category_publications (id, store_id, category_id, channel_id, published_at, announced, created_at, updated_at) \
             VALUES (?, ?, ?, ?, datetime('now'), 0, datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), Uuid::now_v7()),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), channel),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

pub async fn index_product(tx: &mut Tx, id: Uuid) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT name, description FROM products WHERE store_id = $1::uuid AND id = $2::uuid AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT name, description FROM products WHERE store_id = ? AND id = ? AND deleted_at IS NULL"
        }
    };
    let Some(row) = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), id),
            ],
        ))
        .await
        .map_err(db_err)?
    else {
        return Ok(());
    };
    let title: String = row.try_get("", "name").map_err(db_err)?;
    let description: Option<String> = row.try_get("", "description").ok();
    let locale = content_locale(tx).await?;
    let body = document_body(tx, id, description.as_deref()).await?;
    let existing = existing_document(tx, id, &locale).await?;
    let document_id = if let Some(document_id) = existing {
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE search_documents SET title = $1, body = $2, version = version + 1, updated_at = now() \
                 WHERE store_id = $3::uuid AND id = $4::uuid"
            }
            Dialect::Sqlite => {
                "UPDATE search_documents SET title = ?, body = ?, version = version + 1, updated_at = datetime('now') \
                 WHERE store_id = ? AND id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    title.clone().into(),
                    body.clone().into(),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), document_id),
                ],
            ))
            .await
            .map_err(db_err)?;
        document_id
    } else {
        let document_id = Uuid::now_v7();
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "INSERT INTO search_documents (id, store_id, product_id, locale, title, body, version, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3::uuid, $4, $5, $6, 1, now(), now())"
            }
            Dialect::Sqlite => {
                "INSERT INTO search_documents (id, store_id, product_id, locale, title, body, version, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, 1, datetime('now'), datetime('now'))"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    uuid_val(tx.dialect(), document_id),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), id),
                    locale.into(),
                    title.clone().into(),
                    body.clone().into(),
                ],
            ))
            .await
            .map_err(db_err)?;
        document_id
    };
    if tx.dialect() == Dialect::Sqlite {
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                "DELETE FROM search_documents_fts WHERE document_id = ?",
                [uuid_val(tx.dialect(), document_id)],
            ))
            .await
            .map_err(db_err)?;
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                "INSERT INTO search_documents_fts (store_id, document_id, title, body) VALUES (?, ?, ?, ?)",
                [
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), document_id),
                    title.into(),
                    body.into(),
                ],
            ))
            .await
            .map_err(db_err)?;
    }
    Ok(())
}

pub(crate) async fn unindex_product(tx: &mut Tx, id: Uuid) -> Result<(), WorkflowError> {
    use crate::sql::{args, exec};
    if tx.dialect() == Dialect::Sqlite {
        exec(
            tx,
            "DELETE FROM search_documents_fts WHERE store_id = $1 AND document_id IN \
             (SELECT id FROM search_documents WHERE store_id = $1 AND product_id = $2)",
            args![id],
        )
        .await?;
    }
    exec(tx, "DELETE FROM search_documents WHERE store_id = $1 AND product_id = $2", args![id]).await?;
    Ok(())
}

async fn candidate_ids(
    tx: &Tx,
    category_id: Option<Uuid>,
    product_ids: Option<&[Uuid]>,
) -> Result<Vec<Uuid>, WorkflowError> {
    if let Some(ids) = product_ids {
        return Ok(ids.to_vec());
    }
    if let Some(category_id) = category_id {
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "SELECT DISTINCT pc.product_id FROM product_categories pc \
                 JOIN category_paths cp ON cp.store_id = pc.store_id AND cp.descendant_id = pc.category_id \
                 WHERE pc.store_id = $1::uuid AND cp.ancestor_id = $2::uuid"
            }
            Dialect::Sqlite => {
                "SELECT DISTINCT pc.product_id FROM product_categories pc \
                 JOIN category_paths cp ON cp.store_id = pc.store_id AND cp.descendant_id = pc.category_id \
                 WHERE pc.store_id = ? AND cp.ancestor_id = ?"
            }
        };
        let rows = tx
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), category_id),
                ],
            ))
            .await
            .map_err(db_err)?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(parse_uuid(tx.dialect(), &row, "product_id").map_err(|e| {
                WorkflowError::new("internal_error", e)
            })?);
        }
        return Ok(ids);
    }
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM products WHERE store_id = $1::uuid AND deleted_at IS NULL"
        }
        Dialect::Sqlite => "SELECT id FROM products WHERE store_id = ? AND deleted_at IS NULL",
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(db_err)?;
    let mut ids = Vec::new();
    for row in rows {
        ids.push(
            parse_uuid(tx.dialect(), &row, "id")
                .map_err(|e| WorkflowError::new("internal_error", e))?,
        );
    }
    Ok(ids)
}

async fn category_visible(tx: &Tx, channel: Uuid, id: Uuid) -> Result<bool, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT ancestor_id FROM category_paths WHERE store_id = $1::uuid AND descendant_id = $2::uuid"
        }
        Dialect::Sqlite => {
            "SELECT ancestor_id FROM category_paths WHERE store_id = ? AND descendant_id = ?"
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), id),
            ],
        ))
        .await
        .map_err(db_err)?;
    if rows.is_empty() {
        return Ok(false);
    }
    for row in rows {
        let ancestor = parse_uuid(tx.dialect(), &row, "ancestor_id")
            .map_err(|e| WorkflowError::new("internal_error", e))?;
        if !category_published(tx, channel, ancestor).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn category_published(tx: &Tx, channel: Uuid, id: Uuid) -> Result<bool, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM category_publications WHERE store_id = $1::uuid AND category_id = $2::uuid \
             AND channel_id = $3::uuid AND (unpublished_at IS NULL OR unpublished_at > now()) \
             AND (published_at IS NULL OR published_at <= now())"
        }
        Dialect::Sqlite => {
            "SELECT id FROM category_publications WHERE store_id = ? AND category_id = ? \
             AND channel_id = ? AND (unpublished_at IS NULL OR unpublished_at > datetime('now')) \
             AND (published_at IS NULL OR published_at <= datetime('now'))"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), channel),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(row.is_some())
}

async fn find_category(
    tx: &Tx,
    id_or_permalink: &str,
) -> Result<crate::CategoryView, WorkflowError> {
    if let Ok(id) = Uuid::parse_str(id_or_permalink) {
        return crate::load_category(tx, id).await;
    }
    crate::list_categories(tx)
        .await?
        .into_iter()
        .find(|category| category.permalink == id_or_permalink)
        .ok_or_else(|| WorkflowError::new("not_found", "category was not found"))
}

async fn content_locale(tx: &Tx) -> Result<String, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => "SELECT content_locale FROM stores WHERE id = $1::uuid",
        Dialect::Sqlite => "SELECT content_locale FROM stores WHERE id = ?",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "store was not found"))?;
    row.try_get("", "content_locale").map_err(db_err)
}

async fn document_body(
    tx: &Tx,
    product_id: Uuid,
    description: Option<&str>,
) -> Result<String, WorkflowError> {
    let mut parts = Vec::new();
    if let Some(description) = description.filter(|value| !value.is_empty()) {
        parts.push(description.to_string());
    }
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT sku FROM variants WHERE store_id = $1::uuid AND product_id = $2::uuid AND deleted_at IS NULL AND sku IS NOT NULL"
        }
        Dialect::Sqlite => {
            "SELECT sku FROM variants WHERE store_id = ? AND product_id = ? AND deleted_at IS NULL AND sku IS NOT NULL"
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), product_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    for row in rows {
        if let Ok(sku) = row.try_get::<String>("", "sku") {
            parts.push(sku);
        }
    }
    Ok(parts.join(" "))
}

async fn existing_document(
    tx: &Tx,
    product_id: Uuid,
    locale: &str,
) -> Result<Option<Uuid>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM search_documents WHERE store_id = $1::uuid AND product_id = $2::uuid AND locale = $3"
        }
        Dialect::Sqlite => {
            "SELECT id FROM search_documents WHERE store_id = ? AND product_id = ? AND locale = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), product_id),
                locale.to_string().into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    match row {
        Some(row) => Ok(Some(
            parse_uuid(tx.dialect(), &row, "id")
                .map_err(|e| WorkflowError::new("internal_error", e))?,
        )),
        None => Ok(None),
    }
}
