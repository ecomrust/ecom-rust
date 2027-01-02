//! First-slice catalog workflows: products, variants, options, categories, and media.

mod browse;
mod csv;
mod media;
mod sql;

pub use browse::{
    index_product, store_categories, store_category, store_products, store_products_for, StoreListQuery,
    StoreProductPage, STORE_PAGE_SIZE,
};

pub use media::{MediaView, UpdateMedia, attach_media, destroy_media, list_media, media_for_file, update_media};

use std::collections::HashMap;

use ecom_db::Dialect;
use ecom_kernel::ports::dto::{
    BasePrice, LevelUpsert, Publishable, VariantInfo, WorkflowError,
};
use ecom_kernel::ports::{CatalogDomainPort, Ports};
use ecom_kernel::Tx;
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

use sql::{all, args, backend, exec, in_list, one, opt_uuid, parse_uuid, uid, uuid_val};

pub fn name() -> &'static str {
    "ecom-catalog"
}

#[derive(Clone, Copy, Default)]
pub struct Catalog;

#[derive(Clone, Debug)]
pub struct CreateProduct {
    pub name: String,
    pub slug: Option<String>,
    pub description: Option<String>,
    pub sku: Option<String>,
    pub price: Option<String>,
    pub stock: Option<i32>,
    pub category_ids: Vec<Uuid>,
    pub tax_category_id: Option<Uuid>,
    pub delivery_profile_id: Option<Uuid>,
}

#[derive(Clone, Debug, Default)]
pub struct UpdateProduct {
    pub name: Option<String>,
    pub slug: Option<String>,
    pub description: Option<String>,
    pub category_ids: Option<Vec<Uuid>>,
    pub tax_category_id: Option<Option<Uuid>>,
    pub delivery_profile_id: Option<Option<Uuid>>,
}

#[derive(Clone, Debug)]
pub struct CreateVariant {
    pub sku: Option<String>,
    pub price: Option<String>,
    pub stock: Option<i32>,
    pub options: Vec<(Uuid, Uuid)>,
    pub tax_category_id: Option<Uuid>,
}

#[derive(Clone, Debug, Default)]
pub struct UpdateVariant {
    pub sku: Option<String>,
    pub price: Option<String>,
    pub stock: Option<i32>,
    pub options: Option<Vec<(Uuid, Uuid)>>,
    pub tax_category_id: Option<Option<Uuid>>,
}

#[derive(Clone, Debug)]
pub struct ProductView {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub status: String,
    pub default_variant_id: Option<Uuid>,
    pub category_ids: Vec<Uuid>,
    pub tax_category_id: Option<Uuid>,
    pub delivery_profile_id: Option<Uuid>,
    pub digital: bool,
    pub variants: Vec<VariantView>,
    pub purchasable: bool,
    pub price: Option<BasePrice>,
    pub created_at: String,
    pub updated_at: String,
    pub media: Vec<MediaView>,
}

impl ProductView {
    pub fn in_stock(&self) -> bool {
        self.variants.iter().any(VariantView::in_stock)
    }

    pub fn thumbnail(&self) -> Option<&MediaView> {
        self.media.first()
    }
}

#[derive(Clone, Debug)]
pub struct VariantView {
    pub id: Uuid,
    pub sku: Option<String>,
    pub price: Option<BasePrice>,
    pub stock: i32,
    pub available_stock: i32,
    pub shopper_available: i32,
    pub option_value_ids: Vec<Uuid>,
    pub tax_category_id: Option<Uuid>,
    pub track_inventory: bool,
}

impl VariantView {
    pub fn in_stock(&self) -> bool {
        !self.track_inventory || self.shopper_available > 0
    }

    pub fn purchasable(&self) -> bool {
        self.price.is_some() && self.in_stock()
    }
}

async fn emit(tx: &mut Tx, name: &str, payload: serde_json::Value) -> Result<(), WorkflowError> {
    tx.emit(name, &payload.to_string())
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    Ok(())
}

fn product_name(name: &str) -> Result<String, WorkflowError> {
    require_name(name).map_err(|_| WorkflowError::new("invalid_name", "name is required"))
}

/// SQLite cannot upgrade a transaction that already read, so writers take the lock first.
async fn begin_write(tx: &Tx, table: &str) -> Result<(), WorkflowError> {
    if tx.dialect() == Dialect::Sqlite {
        exec(tx, &format!("UPDATE {table} SET updated_at = updated_at WHERE store_id = $1 AND 0"), vec![])
            .await?;
    }
    Ok(())
}

/// Serialize catalog writers of one product. Returns its status.
async fn lock_product(tx: &Tx, id: Uuid) -> Result<String, WorkflowError> {
    begin_write(tx, "products").await?;
    let lock = match tx.dialect() {
        Dialect::Postgres => " FOR UPDATE",
        Dialect::Sqlite => "",
    };
    let row = one(
        tx,
        &format!("SELECT status FROM products WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL{lock}"),
        args![id],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("not_found", "product was not found"))?;
    row.try_get("", "status").map_err(db_err)
}

/// Hold a tax category before the product lock, the order deleting a category follows.
async fn hold_tax_category(tx: &Tx, ports: &Ports, category: Option<Uuid>) -> Result<(), WorkflowError> {
    if let Some(category) = category {
        begin_write(tx, "products").await?;
        ports.pricing.require_tax_category(tx, category).await?;
    }
    Ok(())
}

async fn set_tax_category(tx: &Tx, table: &str, id: Uuid, category: Option<Uuid>) -> Result<(), WorkflowError> {
    match category {
        Some(category) => exec(tx, &format!("UPDATE {table} SET tax_category_id = $3 WHERE store_id = $1 AND id = $2"), args![id, category]).await?,
        None => exec(tx, &format!("UPDATE {table} SET tax_category_id = NULL WHERE store_id = $1 AND id = $2"), args![id]).await?,
    };
    Ok(())
}

async fn profile_kinds(tx: &Tx, ports: &Ports, ids: &[Uuid]) -> Result<HashMap<Uuid, String>, WorkflowError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    ports.fulfillment.delivery_profiles(tx, ids).await
}

async fn product_profile(tx: &Tx, id: Uuid) -> Result<Option<Uuid>, WorkflowError> {
    let row = one(tx, "SELECT delivery_profile_id FROM products WHERE store_id = $1 AND id = $2", args![id])
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "product was not found"))?;
    opt_uuid(tx.dialect(), &row, "delivery_profile_id").map_err(|e| WorkflowError::new("internal_error", e))
}

async fn is_digital(tx: &Tx, ports: &Ports, profile: Option<Uuid>) -> Result<bool, WorkflowError> {
    let Some(profile) = profile else { return Ok(false) };
    Ok(profile_kinds(tx, ports, &[profile]).await?.get(&profile).is_some_and(|k| k == "digital"))
}

/// Move a product to `profile`. Digital variants are untracked; leaving digital tracks them again.
async fn set_delivery_profile(tx: &Tx, ports: &Ports, id: Uuid, profile: Option<Uuid>) -> Result<(), WorkflowError> {
    let was = is_digital(tx, ports, product_profile(tx, id).await?).await?;
    let now = match profile {
        Some(profile) => {
            let kinds = profile_kinds(tx, ports, &[profile]).await?;
            let kind = kinds
                .get(&profile)
                .ok_or_else(|| WorkflowError::invalid("delivery_profile_id", "was not found"))?;
            exec(tx, "UPDATE products SET delivery_profile_id = $3, updated_at = now() WHERE store_id = $1 AND id = $2", args![id, profile]).await?;
            kind == "digital"
        }
        None => {
            exec(tx, "UPDATE products SET delivery_profile_id = NULL, updated_at = now() WHERE store_id = $1 AND id = $2", args![id]).await?;
            false
        }
    };
    if was != now {
        let tracked = if now { "FALSE" } else { "TRUE" };
        exec(
            tx,
            &format!("UPDATE variants SET track_inventory = {tracked}, updated_at = now() WHERE store_id = $1 AND product_id = $2 AND deleted_at IS NULL"),
            args![id],
        )
        .await?;
    }
    Ok(())
}

async fn touch_product(tx: &Tx, id: Uuid) -> Result<(), WorkflowError> {
    exec(tx, "UPDATE products SET updated_at = now() WHERE store_id = $1 AND id = $2", args![id]).await?;
    Ok(())
}

#[derive(Clone, Debug)]
pub struct OptionTypeView {
    pub id: Uuid,
    pub name: String,
    pub label: String,
    pub values: Vec<OptionValueView>,
}

#[derive(Clone, Debug)]
pub struct OptionValueView {
    pub id: Uuid,
    pub name: String,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct CategoryView {
    pub id: Uuid,
    pub name: String,
    pub permalink: String,
    pub parent_id: Option<Uuid>,
}

fn db_err(err: sea_orm::DbErr) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "product".into()
    } else {
        trimmed.chars().take(255).collect()
    }
}

fn require_name(name: &str) -> Result<String, WorkflowError> {
    require_text("name", name)
}

fn require_text(field: &'static str, name: &str) -> Result<String, WorkflowError> {
    let name = name.trim();
    if name.is_empty() {
        Err(WorkflowError::invalid(field, "is required"))
    } else {
        Ok(name.to_string())
    }
}

async fn slug_taken(tx: &Tx, slug: &str, except: Option<Uuid>) -> Result<bool, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM products WHERE store_id = $1::uuid AND slug = $2 AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT id FROM products WHERE store_id = ? AND slug = ? AND deleted_at IS NULL"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                slug.to_string().into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    match row {
        Some(row) => {
            let id = parse_uuid(tx.dialect(), &row, "id")
                .map_err(|e| WorkflowError::new("internal_error", e))?;
            Ok(except != Some(id))
        }
        None => Ok(false),
    }
}

async fn unique_slug(tx: &Tx, desired: &str, except: Option<Uuid>) -> Result<String, WorkflowError> {
    if !slug_taken(tx, desired, except).await? {
        return Ok(desired.to_string());
    }
    if except.is_none() {
        // Caller asked for a generated slug; suffix until free.
    }
    for n in 2..50 {
        let candidate = format!("{desired}-{n}");
        if !slug_taken(tx, &candidate, except).await? {
            return Ok(candidate);
        }
    }
    Err(WorkflowError::new("slug_taken", "slug is already used"))
}

pub async fn create_product(
    tx: &mut Tx,
    ports: &Ports,
    input: CreateProduct,
) -> Result<ProductView, WorkflowError> {
    let name = product_name(&input.name)?;
    begin_write(tx, "products").await?;
    hold_tax_category(tx, ports, input.tax_category_id).await?;
    let explicit = input.slug.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let slug = if let Some(slug) = explicit {
        let slug = slugify(slug);
        if slug_taken(tx, &slug, None).await? {
            return Err(WorkflowError::new("slug_taken", "slug is already used"));
        }
        slug
    } else {
        unique_slug(tx, &slugify(&name), None).await?
    };

    let product_id = Uuid::now_v7();
    let variant_id = Uuid::now_v7();
    let insert_product = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO products (id, store_id, name, description, slug, status, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3, $4, $5, 'draft', '{}'::jsonb, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO products (id, store_id, name, description, slug, status, metadata, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, 'draft', '{}', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            insert_product,
            [
                uuid_val(tx.dialect(), product_id),
                uuid_val(tx.dialect(), tx.store_id()),
                name.into(),
                input.description.clone().into(),
                slug.into(),
            ],
        ))
        .await
        .map_err(db_err)?;

    insert_variant(tx, product_id, variant_id, input.sku.as_deref(), 0).await?;
    if input.tax_category_id.is_some() {
        set_tax_category(tx, "products", product_id, input.tax_category_id).await?;
    }
    if input.delivery_profile_id.is_some() {
        set_delivery_profile(tx, ports, product_id, input.delivery_profile_id).await?;
    }
    let set_default = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE products SET default_variant_id = $1::uuid, updated_at = now() \
             WHERE store_id = $2::uuid AND id = $3::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE products SET default_variant_id = ?, updated_at = datetime('now') \
             WHERE store_id = ? AND id = ?"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            set_default,
            [
                uuid_val(tx.dialect(), variant_id),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), product_id),
            ],
        ))
        .await
        .map_err(db_err)?;

    apply_price_and_stock(tx, ports, variant_id, input.price.as_deref(), input.stock).await?;
    if !input.category_ids.is_empty() {
        replace_categories(tx, product_id, &input.category_ids).await?;
    }
    tx.emit(
        "product.created",
        &format!("{{\"product_id\":\"{product_id}\"}}"),
    )
    .await
    .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    tx.emit(
        "variant.created",
        &format!("{{\"variant_id\":\"{variant_id}\",\"product_id\":\"{product_id}\"}}"),
    )
    .await
    .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    load_product(tx, ports, product_id).await
}

async fn insert_variant(
    tx: &mut Tx,
    product_id: Uuid,
    variant_id: Uuid,
    sku: Option<&str>,
    position: i32,
) -> Result<(), WorkflowError> {
    let sku = sku.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if let Some(sku) = &sku {
        sku_taken(tx, sku, None).await?;
    }
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO variants (id, store_id, product_id, position, sku, track_inventory, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4, $5, TRUE, '{}'::jsonb, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO variants (id, store_id, product_id, position, sku, track_inventory, metadata, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, 1, '{}', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), variant_id),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), product_id),
                position.into(),
                sku.into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

async fn sku_taken(tx: &Tx, sku: &str, except: Option<Uuid>) -> Result<(), WorkflowError> {
    if tx.dialect() == Dialect::Postgres {
        // SKU has no unique index, so writers of one SKU queue here.
        exec(
            tx,
            "SELECT pg_advisory_xact_lock(hashtextextended('sku:' || $1::text || ':' || lower($2), 0))",
            args![sku],
        )
        .await?;
    }
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM variants WHERE store_id = $1::uuid AND lower(sku) = lower($2) AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT id FROM variants WHERE store_id = ? AND lower(sku) = lower(?) AND deleted_at IS NULL"
        }
    };
    if let Some(row) = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id()), sku.to_string().into()],
        ))
        .await
        .map_err(db_err)?
    {
        let id = parse_uuid(tx.dialect(), &row, "id")
            .map_err(|e| WorkflowError::new("internal_error", e))?;
        if except != Some(id) {
            return Err(WorkflowError::new("sku_taken", "sku is already used"));
        }
    }
    Ok(())
}

async fn apply_price_and_stock(
    tx: &mut Tx,
    ports: &Ports,
    variant_id: Uuid,
    price: Option<&str>,
    stock: Option<i32>,
) -> Result<(), WorkflowError> {
    if let Some(amount) = price {
        let currency = ports
            .store
            .markets(tx)
            .await?
            .into_iter()
            .find(|market| market.is_default)
            .map(|market| market.currency)
            .ok_or_else(|| WorkflowError::new("not_found", "default market was not found"))?;
        ports
            .pricing
            .replace_base_prices(
                tx,
                variant_id,
                &[BasePrice {
                    currency,
                    amount: amount.to_string(),
                }],
            )
            .await
            .map_err(field_code("invalid_price"))?;
    }
    if let Some(count) = stock {
        let location = ports
            .inventory
            .ensure_default_location(tx, None, "")
            .await?;
        ports
            .inventory
            .upsert_levels(
                tx,
                &[LevelUpsert {
                    variant_id,
                    location_id: location,
                    count_on_hand: count,
                }],
            )
            .await
            .map_err(field_code("invalid_stock"))?;
    }
    Ok(())
}

fn field_code(code: &'static str) -> impl Fn(WorkflowError) -> WorkflowError {
    move |err| {
        if err.code == "validation_error" {
            WorkflowError::new(code, err.message)
        } else {
            err
        }
    }
}

async fn attach_options(
    tx: &mut Tx,
    product_id: Uuid,
    variant_id: Uuid,
    options: &[(Uuid, Uuid)],
) -> Result<(), WorkflowError> {
    let mut ordered = options.to_vec();
    ordered.sort();
    if ordered.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(WorkflowError::new("validation_error", "one value per option type"));
    }
    if tx.dialect() == Dialect::Postgres {
        for (option_type_id, _) in &ordered {
            // Waits out an option type edit that may be removing a value.
            one(tx, "SELECT id FROM option_types WHERE store_id = $1 AND id = $2 FOR SHARE", args![*option_type_id]).await?;
        }
    }
    for &(option_type_id, option_value_id) in options {
        attach_option(tx, product_id, variant_id, option_type_id, option_value_id).await?;
    }
    Ok(())
}

pub async fn create_variant(
    tx: &mut Tx,
    ports: &Ports,
    product_id: Uuid,
    input: CreateVariant,
) -> Result<VariantView, WorkflowError> {
    hold_tax_category(tx, ports, input.tax_category_id).await?;
    lock_product(tx, product_id).await?;
    let variant_id = Uuid::now_v7();
    let position = next_position(tx, product_id).await?;
    insert_variant(tx, product_id, variant_id, input.sku.as_deref(), position).await?;
    attach_options(tx, product_id, variant_id, &input.options).await?;
    if is_digital(tx, ports, product_profile(tx, product_id).await?).await? {
        exec(tx, "UPDATE variants SET track_inventory = FALSE WHERE store_id = $1 AND id = $2", args![variant_id]).await?;
    }
    if input.tax_category_id.is_some() {
        set_tax_category(tx, "variants", variant_id, input.tax_category_id).await?;
    }
    apply_price_and_stock(tx, ports, variant_id, input.price.as_deref(), input.stock).await?;
    touch_product(tx, product_id).await?;
    index_product(tx, product_id).await?;
    tx.emit(
        "variant.created",
        &format!("{{\"variant_id\":\"{variant_id}\",\"product_id\":\"{product_id}\"}}"),
    )
    .await
    .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    load_variant(tx, ports, variant_id).await
}

/// The variant's current SKU, provided it is live under `product_id`.
async fn require_variant(tx: &Tx, product_id: Uuid, id: Uuid) -> Result<Option<String>, WorkflowError> {
    let row = one(
        tx,
        "SELECT sku FROM variants WHERE store_id = $1 AND id = $2 AND product_id = $3 AND deleted_at IS NULL",
        args![id, product_id],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("not_found", "variant was not found"))?;
    row.try_get("", "sku").map_err(db_err)
}

pub async fn update_variant(
    tx: &mut Tx,
    ports: &Ports,
    product_id: Uuid,
    id: Uuid,
    patch: UpdateVariant,
) -> Result<VariantView, WorkflowError> {
    hold_tax_category(tx, ports, patch.tax_category_id.flatten()).await?;
    lock_product(tx, product_id).await?;
    let current = require_variant(tx, product_id, id).await?;
    if let Some(category) = patch.tax_category_id {
        set_tax_category(tx, "variants", id, category).await?;
    }
    let mut reindex = false;
    if let Some(sku) = patch.sku {
        let sku = Some(sku.trim().to_string()).filter(|s| !s.is_empty());
        if sku != current {
            if let Some(sku) = &sku {
                sku_taken(tx, sku, Some(id)).await?;
            }
            exec(tx, "UPDATE variants SET sku = $3 WHERE store_id = $1 AND id = $2", args![id, sku]).await?;
            reindex = true;
        }
    }
    if let Some(options) = patch.options {
        exec(tx, "DELETE FROM variant_option_values WHERE store_id = $1 AND variant_id = $2", args![id]).await?;
        attach_options(tx, product_id, id, &options).await?;
    }
    apply_price_and_stock(tx, ports, id, patch.price.as_deref(), patch.stock).await?;
    exec(tx, "UPDATE variants SET updated_at = now() WHERE store_id = $1 AND id = $2", args![id]).await?;
    touch_product(tx, product_id).await?;
    if reindex {
        index_product(tx, product_id).await?;
    }
    emit(tx, "variant.updated", serde_json::json!({"variant_id": id, "product_id": product_id})).await?;
    load_variant(tx, ports, id).await
}

pub async fn destroy_variant(tx: &mut Tx, ports: &Ports, product_id: Uuid, id: Uuid) -> Result<(), WorkflowError> {
    lock_product(tx, product_id).await?;
    require_variant(tx, product_id, id).await?;
    let next = one(
        tx,
        "SELECT id FROM variants WHERE store_id = $1 AND product_id = $2 AND id <> $3 \
         AND deleted_at IS NULL ORDER BY position, id LIMIT 1",
        args![product_id, id],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("last_variant", "a product keeps at least one variant"))?;
    let next = uid(tx, &next, "id")?;
    exec(
        tx,
        "UPDATE products SET default_variant_id = $3 WHERE store_id = $1 AND id = $2 AND default_variant_id = $4",
        args![product_id, next, id],
    )
    .await?;
    exec(tx, "UPDATE variants SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2", args![id])
        .await?;
    ports.pricing.replace_base_prices(tx, id, &[]).await?;
    touch_product(tx, product_id).await?;
    index_product(tx, product_id).await?;
    emit(tx, "variant.deleted", serde_json::json!({"variant_id": id, "product_id": product_id})).await
}

async fn next_position(tx: &Tx, product_id: Uuid) -> Result<i32, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT COALESCE(MAX(position), -1)::bigint AS position FROM variants \
             WHERE store_id = $1::uuid AND product_id = $2::uuid AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT COALESCE(MAX(position), -1) AS position FROM variants \
             WHERE store_id = ? AND product_id = ? AND deleted_at IS NULL"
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
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("internal_error", "variant position missing"))?;
    let position: i64 = row.try_get("", "position").map_err(db_err)?;
    Ok(position as i32 + 1)
}

async fn attach_option(
    tx: &mut Tx,
    product_id: Uuid,
    variant_id: Uuid,
    option_type_id: Uuid,
    option_value_id: Uuid,
) -> Result<(), WorkflowError> {
    let value_sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM option_values WHERE store_id = $1::uuid AND id = $2::uuid AND option_type_id = $3::uuid"
        }
        Dialect::Sqlite => {
            "SELECT id FROM option_values WHERE store_id = ? AND id = ? AND option_type_id = ?"
        }
    };
    let found = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            value_sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), option_value_id),
                uuid_val(tx.dialect(), option_type_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    if found.is_none() {
        return Err(WorkflowError::new("not_found", "option value was not found"));
    }
    let link = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO product_option_types (id, store_id, product_id, option_type_id, position, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, 0, now(), now()) \
             ON CONFLICT DO NOTHING"
        }
        Dialect::Sqlite => {
            "INSERT OR IGNORE INTO product_option_types (id, store_id, product_id, option_type_id, position, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 0, datetime('now'), datetime('now'))"
        }
    };
    // Unique is (store_id, product_id, option_type_id); ignore duplicates with a prior select.
    let existing = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM product_option_types WHERE store_id = $1::uuid AND product_id = $2::uuid AND option_type_id = $3::uuid"
        }
        Dialect::Sqlite => {
            "SELECT id FROM product_option_types WHERE store_id = ? AND product_id = ? AND option_type_id = ?"
        }
    };
    if tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            existing,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), product_id),
                uuid_val(tx.dialect(), option_type_id),
            ],
        ))
        .await
        .map_err(db_err)?
        .is_none()
    {
        let insert = match tx.dialect() {
            Dialect::Postgres => {
                "INSERT INTO product_option_types (id, store_id, product_id, option_type_id, position, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, 0, now(), now())"
            }
            Dialect::Sqlite => {
                "INSERT INTO product_option_types (id, store_id, product_id, option_type_id, position, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, 0, datetime('now'), datetime('now'))"
            }
        };
        let _ = link;
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                insert,
                [
                    uuid_val(tx.dialect(), Uuid::now_v7()),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), product_id),
                    uuid_val(tx.dialect(), option_type_id),
                ],
            ))
            .await
            .map_err(db_err)?;
    }
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO variant_option_values (id, store_id, variant_id, option_type_id, option_value_id, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, $5::uuid, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO variant_option_values (id, store_id, variant_id, option_type_id, option_value_id, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), Uuid::now_v7()),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), variant_id),
                uuid_val(tx.dialect(), option_type_id),
                uuid_val(tx.dialect(), option_value_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

pub async fn update_product(
    tx: &mut Tx,
    ports: &Ports,
    id: Uuid,
    patch: UpdateProduct,
) -> Result<ProductView, WorkflowError> {
    hold_tax_category(tx, ports, patch.tax_category_id.flatten()).await?;
    lock_product(tx, id).await?;
    if let Some(category) = patch.tax_category_id {
        set_tax_category(tx, "products", id, category).await?;
    }
    if let Some(profile) = patch.delivery_profile_id {
        set_delivery_profile(tx, ports, id, profile).await?;
    }
    if let Some(name) = patch.name.as_deref() {
        let name = product_name(name)?;
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE products SET name = $1, updated_at = now() WHERE store_id = $2::uuid AND id = $3::uuid"
            }
            Dialect::Sqlite => {
                "UPDATE products SET name = ?, updated_at = datetime('now') WHERE store_id = ? AND id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    name.into(),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), id),
                ],
            ))
            .await
            .map_err(db_err)?;
    }
    if let Some(description) = patch.description {
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE products SET description = $1, updated_at = now() WHERE store_id = $2::uuid AND id = $3::uuid"
            }
            Dialect::Sqlite => {
                "UPDATE products SET description = ?, updated_at = datetime('now') WHERE store_id = ? AND id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    description.into(),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), id),
                ],
            ))
            .await
            .map_err(db_err)?;
    }
    if let Some(slug) = patch.slug {
        let slug = slugify(&slug);
        if slug_taken(tx, &slug, Some(id)).await? {
            return Err(WorkflowError::new("slug_taken", "slug is already used"));
        }
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE products SET slug = $1, updated_at = now() WHERE store_id = $2::uuid AND id = $3::uuid"
            }
            Dialect::Sqlite => {
                "UPDATE products SET slug = ?, updated_at = datetime('now') WHERE store_id = ? AND id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    slug.into(),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), id),
                ],
            ))
            .await
            .map_err(db_err)?;
    }
    if let Some(category_ids) = patch.category_ids {
        replace_categories(tx, id, &category_ids).await?;
    }
    tx.emit("product.updated", &format!("{{\"product_id\":\"{id}\"}}"))
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    index_product(tx, id).await?;
    load_product(tx, ports, id).await
}

async fn replace_categories(tx: &mut Tx, product_id: Uuid, category_ids: &[Uuid]) -> Result<(), WorkflowError> {
    let clear = match tx.dialect() {
        Dialect::Postgres => {
            "DELETE FROM product_categories WHERE store_id = $1::uuid AND product_id = $2::uuid"
        }
        Dialect::Sqlite => "DELETE FROM product_categories WHERE store_id = ? AND product_id = ?",
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            clear,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), product_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    for (position, category_id) in category_ids.iter().enumerate() {
        require_category(tx, *category_id).await?;
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "INSERT INTO product_categories (id, store_id, product_id, category_id, position, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, $5, now(), now())"
            }
            Dialect::Sqlite => {
                "INSERT INTO product_categories (id, store_id, product_id, category_id, position, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, datetime('now'), datetime('now'))"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    uuid_val(tx.dialect(), Uuid::now_v7()),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), product_id),
                    uuid_val(tx.dialect(), *category_id),
                    (position as i32).into(),
                ],
            ))
            .await
            .map_err(db_err)?;
    }
    Ok(())
}

pub async fn activate_product(
    tx: &mut Tx,
    ports: &Ports,
    id: Uuid,
) -> Result<ProductView, WorkflowError> {
    lock_product(tx, id).await?;
    let current = load_product(tx, ports, id).await?;
    if current.status == "active" {
        return Ok(current);
    }
    if current.status != "draft" && current.status != "archived" {
        return Err(WorkflowError::new(
            "validation_error",
            "product cannot be activated from this status",
        ));
    }
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE products SET status = 'active', updated_at = now() WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE products SET status = 'active', updated_at = datetime('now') WHERE store_id = ? AND id = ?"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), id),
            ],
        ))
        .await
        .map_err(db_err)?;
    ports
        .publication
        .publish_on_default_channel(tx, Publishable::Product, id)
        .await?;
    tx.emit(
        "product.activated",
        &format!("{{\"product_id\":\"{id}\"}}"),
    )
    .await
    .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    index_product(tx, id).await?;
    load_product(tx, ports, id).await
}

pub async fn archive_product(tx: &mut Tx, ports: &Ports, id: Uuid) -> Result<ProductView, WorkflowError> {
    hide_product(tx, ports, id, "archived", "product.archived").await
}

pub async fn draft_product(tx: &mut Tx, ports: &Ports, id: Uuid) -> Result<ProductView, WorkflowError> {
    hide_product(tx, ports, id, "draft", "product.drafted").await
}

/// Publications stay; storefront visibility already requires `active`.
async fn hide_product(
    tx: &mut Tx,
    ports: &Ports,
    id: Uuid,
    status: &str,
    event: &str,
) -> Result<ProductView, WorkflowError> {
    if lock_product(tx, id).await? != status {
        exec(tx, "UPDATE products SET status = $3, updated_at = now() WHERE store_id = $1 AND id = $2", args![id, status])
            .await?;
        emit(tx, event, serde_json::json!({"product_id": id})).await?;
    }
    load_product(tx, ports, id).await
}

/// Soft-deletes a product and its variants. Stock levels stay so older orders can still be canceled.
pub async fn destroy_product(tx: &mut Tx, ports: &Ports, id: Uuid) -> Result<(), WorkflowError> {
    lock_product(tx, id).await?;
    exec(tx, "UPDATE products SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2", args![id])
        .await?;
    let variants = all(
        tx,
        "UPDATE variants SET deleted_at = now(), updated_at = now() \
         WHERE store_id = $1 AND product_id = $2 AND deleted_at IS NULL RETURNING id",
        args![id],
    )
    .await?;
    replace_categories(tx, id, &[]).await?;
    browse::unindex_product(tx, id).await?;
    exec(
        tx,
        "DELETE FROM variant_media_items WHERE store_id = $1 AND media_id IN \
         (SELECT id FROM media_items WHERE store_id = $1 AND product_id = $2)",
        args![id],
    )
    .await?;
    exec(tx, "DELETE FROM media_items WHERE store_id = $1 AND product_id = $2", args![id]).await?;
    emit(tx, "product.deleted", serde_json::json!({"product_id": id})).await?;
    let mut variants = variants.iter().map(|row| uid(tx, row, "id")).collect::<Result<Vec<_>, _>>()?;
    variants.sort();
    for variant in variants {
        ports.pricing.replace_base_prices(tx, variant, &[]).await?;
        emit(tx, "variant.deleted", serde_json::json!({"variant_id": variant, "product_id": id})).await?;
    }
    Ok(())
}

pub async fn list_products(
    tx: &Tx,
    ports: &Ports,
    search: Option<&str>,
) -> Result<Vec<ProductView>, WorkflowError> {
    let search = search.unwrap_or("").trim();
    if search.chars().count() > 256 {
        return Err(WorkflowError::new("validation_error", "search is longer than 256 characters"));
    }
    let rows = if search.is_empty() {
        all(tx, "SELECT id FROM products WHERE store_id = $1 AND deleted_at IS NULL ORDER BY id DESC", vec![]).await?
    } else {
        let escaped = search.replace('!', "!!").replace('%', "!%").replace('_', "!_");
        all(
            tx,
            "SELECT p.id FROM products p WHERE p.store_id = $1 AND p.deleted_at IS NULL \
             AND (lower(p.name) LIKE lower($2) ESCAPE '!' OR EXISTS ( \
               SELECT 1 FROM variants v WHERE v.store_id = p.store_id AND v.product_id = p.id \
               AND v.deleted_at IS NULL AND lower(v.sku) LIKE lower($2) ESCAPE '!')) \
             ORDER BY p.id DESC",
            args![format!("%{escaped}%")],
        )
        .await?
    };
    let ids = rows.iter().map(|row| uid(tx, row, "id")).collect::<Result<Vec<_>, _>>()?;
    load_products(tx, ports, &ids).await
}

pub async fn get_product(tx: &Tx, ports: &Ports, id: Uuid) -> Result<ProductView, WorkflowError> {
    load_product(tx, ports, id).await
}

/// The buyer a catalog price is resolved for. Both fields empty keeps the base price.
#[derive(Clone, Copy, Debug, Default)]
pub struct PriceBuyer {
    pub customer_id: Option<Uuid>,
    pub company_id: Option<Uuid>,
}

pub async fn get_product_for(
    tx: &Tx,
    ports: &Ports,
    id: Uuid,
    buyer: PriceBuyer,
) -> Result<ProductView, WorkflowError> {
    let mut product = load_product(tx, ports, id).await?;
    apply_buyer_prices(tx, ports, std::slice::from_mut(&mut product), buyer).await?;
    Ok(product)
}

pub async fn list_products_for(
    tx: &Tx,
    ports: &Ports,
    search: Option<&str>,
    buyer: PriceBuyer,
) -> Result<Vec<ProductView>, WorkflowError> {
    let mut rows = list_products(tx, ports, search).await?;
    apply_buyer_prices(tx, ports, &mut rows, buyer).await?;
    Ok(rows)
}

pub(crate) async fn apply_buyer_prices(
    tx: &Tx,
    ports: &Ports,
    products: &mut [ProductView],
    buyer: PriceBuyer,
) -> Result<(), WorkflowError> {
    if buyer.customer_id.is_none() && buyer.company_id.is_none() {
        return Ok(());
    }
    let currency = store_currency(tx).await?;
    let mut variant_ids = Vec::new();
    for product in products.iter() {
        variant_ids.extend(product.variants.iter().map(|variant| variant.id));
    }
    let quotes = ports
        .pricing
        .resolved_prices(
            tx,
            &ecom_kernel::ports::dto::PriceRequest {
                variant_ids: variant_ids.clone(),
                currency: currency.clone(),
                customer_id: buyer.customer_id,
                company_id: buyer.company_id,
                quantities: Vec::new(),
            },
        )
        .await?;
    let prices: HashMap<Uuid, String> = quotes
        .into_iter()
        .map(|quote| (quote.variant_id, quote.amount))
        .collect();
    for product in products.iter_mut() {
        let blocked = ports
            .pricing
            .catalog_blocks_product(
                tx,
                &ecom_kernel::ports::dto::PriceRequest {
                    variant_ids: Vec::new(),
                    currency: currency.clone(),
                    customer_id: buyer.customer_id,
                    company_id: buyer.company_id,
                    quantities: Vec::new(),
                },
                product.id,
            )
            .await?;
        for variant in &mut product.variants {
            variant.price = if blocked {
                None
            } else {
                prices.get(&variant.id).map(|amount| BasePrice {
                    currency: currency.clone(),
                    amount: amount.clone(),
                })
            };
        }
        product.price = product
            .variants
            .iter()
            .find(|variant| Some(variant.id) == product.default_variant_id)
            .and_then(|variant| variant.price.clone())
            .or_else(|| product.variants.iter().find_map(|variant| variant.price.clone()));
        product.purchasable = product.variants.iter().any(VariantView::purchasable);
    }
    Ok(())
}

async fn store_currency(tx: &Tx) -> Result<String, WorkflowError> {
    let row = one(
        tx,
        "SELECT currency FROM markets WHERE store_id = $1 AND is_default AND deleted_at IS NULL",
        vec![],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("internal_error", "store currency missing"))?;
    row.try_get("", "currency").map_err(db_err)
}

pub async fn find_product_id(tx: &Tx, id_or_slug: &str) -> Result<Uuid, WorkflowError> {
    if let Ok(id) = Uuid::parse_str(id_or_slug) {
        require_product(tx, id).await?;
        return Ok(id);
    }
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM products WHERE store_id = $1::uuid AND slug = $2 AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT id FROM products WHERE store_id = ? AND slug = ? AND deleted_at IS NULL"
        }
    };
    if let Some(row) = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                id_or_slug.to_string().into(),
            ],
        ))
        .await
        .map_err(db_err)?
    {
        return parse_uuid(tx.dialect(), &row, "id")
            .map_err(|e| WorkflowError::new("internal_error", e));
    }
    let history = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT resource_id FROM slug_histories WHERE store_id = $1::uuid AND resource_type = 'product' AND slug = $2"
        }
        Dialect::Sqlite => {
            "SELECT resource_id FROM slug_histories WHERE store_id = ? AND resource_type = 'product' AND slug = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            history,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                id_or_slug.to_string().into(),
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "product was not found"))?;
    parse_uuid(tx.dialect(), &row, "resource_id").map_err(|e| WorkflowError::new("internal_error", e))
}

pub async fn store_product(
    tx: &Tx,
    ports: &Ports,
    channel: Uuid,
    id_or_slug: &str,
) -> Result<ProductView, WorkflowError> {
    store_product_for(tx, ports, channel, id_or_slug, PriceBuyer::default()).await
}

pub async fn store_product_for(
    tx: &Tx,
    ports: &Ports,
    channel: Uuid,
    id_or_slug: &str,
    buyer: PriceBuyer,
) -> Result<ProductView, WorkflowError> {
    let id = find_product_id(tx, id_or_slug).await?;
    let visible = ports
        .catalog_domain
        .visible_products(tx, channel, &[id])
        .await?;
    if !visible.contains(&id) {
        return Err(WorkflowError::new("not_found", "product was not found"));
    }
    if ports
        .pricing
        .catalog_blocks_product(
            tx,
            &ecom_kernel::ports::dto::PriceRequest {
                variant_ids: Vec::new(),
                currency: store_currency(tx).await?,
                customer_id: buyer.customer_id,
                company_id: buyer.company_id,
                quantities: Vec::new(),
            },
            id,
        )
        .await?
    {
        return Err(WorkflowError::new("not_found", "product was not found"));
    }
    let mut product = load_product(tx, ports, id).await?;
    apply_buyer_prices(tx, ports, std::slice::from_mut(&mut product), buyer).await?;
    // An archive may have committed since the visibility check.
    if product.status != "active" {
        return Err(WorkflowError::new("not_found", "product was not found"));
    }
    Ok(product)
}

async fn require_product(tx: &Tx, id: Uuid) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM products WHERE store_id = $1::uuid AND id = $2::uuid AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT id FROM products WHERE store_id = ? AND id = ? AND deleted_at IS NULL"
        }
    };
    tx.conn()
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
        .ok_or_else(|| WorkflowError::new("not_found", "product was not found"))?;
    Ok(())
}

async fn require_category(tx: &Tx, id: Uuid) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => "SELECT id FROM categories WHERE store_id = $1::uuid AND id = $2::uuid",
        Dialect::Sqlite => "SELECT id FROM categories WHERE store_id = ? AND id = ?",
    };
    tx.conn()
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
        .ok_or_else(|| WorkflowError::new("not_found", "category was not found"))?;
    Ok(())
}

async fn load_product(tx: &Tx, ports: &Ports, id: Uuid) -> Result<ProductView, WorkflowError> {
    load_products(tx, ports, &[id])
        .await?
        .pop()
        .ok_or_else(|| WorkflowError::new("not_found", "product was not found"))
}

/// Loads live products in the order of `ids`.
async fn load_products(tx: &Tx, ports: &Ports, ids: &[Uuid]) -> Result<Vec<ProductView>, WorkflowError> {
    use ecom_db::dialect::rfc3339_expr;
    let dialect = tx.dialect();
    let mut variants = variants_of(tx, ports, ids).await?;
    let mut media = media::media_of(tx, ports, ids).await?;
    let mut categories: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    let mut found = HashMap::new();
    for chunk in ids.chunks(500) {
        let (list, binds) = in_list(2, chunk);
        for row in all(
            tx,
            &format!(
                "SELECT product_id, category_id FROM product_categories \
                 WHERE store_id = $1 AND product_id IN ({list}) ORDER BY position"
            ),
            binds,
        )
        .await?
        {
            categories.entry(uid(tx, &row, "product_id")?).or_default().push(uid(tx, &row, "category_id")?);
        }
        let (list, binds) = in_list(2, chunk);
        let rows = all(
            tx,
            &format!(
                "SELECT id, name, slug, description, status, default_variant_id, tax_category_id, delivery_profile_id, \
                 {} AS created_at, {} AS updated_at FROM products \
                 WHERE store_id = $1 AND id IN ({list}) AND deleted_at IS NULL",
                rfc3339_expr(dialect, "created_at"),
                rfc3339_expr(dialect, "updated_at"),
            ),
            binds,
        )
        .await?;
        let profile_of = |row: &sea_orm::QueryResult| {
            opt_uuid(dialect, row, "delivery_profile_id").map_err(|e| WorkflowError::new("internal_error", e))
        };
        let mut profiles = Vec::new();
        for row in &rows {
            profiles.extend(profile_of(row)?);
        }
        profiles.sort();
        profiles.dedup();
        let kinds = profile_kinds(tx, ports, &profiles).await?;
        for row in rows {
            let id = uid(tx, &row, "id")?;
            let delivery_profile_id = profile_of(&row)?;
            let variants = variants.remove(&id).unwrap_or_default();
            let default_variant_id = opt_uuid(dialect, &row, "default_variant_id")
                .map_err(|e| WorkflowError::new("internal_error", e))?;
            let price = variants
                .iter()
                .find(|v| Some(v.id) == default_variant_id)
                .and_then(|v| v.price.clone())
                .or_else(|| variants.iter().find_map(|v| v.price.clone()));
            found.insert(
                id,
                ProductView {
                    id,
                    name: row.try_get("", "name").map_err(db_err)?,
                    slug: row.try_get("", "slug").map_err(db_err)?,
                    description: row.try_get("", "description").map_err(db_err)?,
                    status: row.try_get("", "status").map_err(db_err)?,
                    default_variant_id,
                    tax_category_id: opt_uuid(dialect, &row, "tax_category_id").map_err(|e| WorkflowError::new("internal_error", e))?,
                    delivery_profile_id,
                    digital: delivery_profile_id.and_then(|p| kinds.get(&p)).is_some_and(|k| k == "digital"),
                    category_ids: categories.remove(&id).unwrap_or_default(),
                    purchasable: variants.iter().any(VariantView::purchasable),
                    variants,
                    price,
                    media: media.remove(&id).unwrap_or_default(),
                    created_at: row.try_get("", "created_at").map_err(db_err)?,
                    updated_at: row.try_get("", "updated_at").map_err(db_err)?,
                },
            );
        }
    }
    Ok(ids.iter().filter_map(|id| found.remove(id)).collect())
}

async fn load_variant(tx: &Tx, ports: &Ports, id: Uuid) -> Result<VariantView, WorkflowError> {
    let row = one(tx, "SELECT id, sku, tax_category_id, track_inventory FROM variants WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL", args![id])
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "variant was not found"))?;
    let mut views = variant_views(tx, ports, &[row]).await?;
    Ok(views.remove(0))
}

async fn variants_of(
    tx: &Tx,
    ports: &Ports,
    products: &[Uuid],
) -> Result<HashMap<Uuid, Vec<VariantView>>, WorkflowError> {
    let mut out: HashMap<Uuid, Vec<VariantView>> = HashMap::new();
    for chunk in products.chunks(500) {
        let (list, binds) = in_list(2, chunk);
        let rows = all(
            tx,
            &format!(
                "SELECT id, product_id, sku, tax_category_id, track_inventory FROM variants WHERE store_id = $1 \
                 AND product_id IN ({list}) AND deleted_at IS NULL ORDER BY position, id"
            ),
            binds,
        )
        .await?;
        let views = variant_views(tx, ports, &rows).await?;
        for (row, view) in rows.iter().zip(views) {
            out.entry(uid(tx, row, "product_id")?).or_default().push(view);
        }
    }
    Ok(out)
}

/// The option types and values that `product`'s live variants use.
pub async fn product_option_types(tx: &Tx, product: &ProductView) -> Result<Vec<OptionTypeView>, WorkflowError> {
    let used: Vec<Uuid> = product.variants.iter().flat_map(|v| v.option_value_ids.iter().copied()).collect();
    let mut out: Vec<OptionTypeView> = Vec::new();
    let used: Vec<Uuid> = {
        let mut seen = std::collections::HashSet::new();
        used.into_iter().filter(|id| seen.insert(*id)).collect()
    };
    if used.is_empty() {
        return Ok(out);
    }
    let (list, binds) = in_list(3, &used);
    let mut values = args![product.id];
    values.extend(binds);
    let rows = all(
        tx,
        &format!(
            "SELECT t.id AS type_id, t.name AS type_name, t.label AS type_label, v.id, v.name, v.label \
             FROM option_values v JOIN option_types t ON t.store_id = v.store_id AND t.id = v.option_type_id \
             LEFT JOIN product_option_types l ON l.store_id = t.store_id AND l.option_type_id = t.id AND l.product_id = $2 \
             WHERE v.store_id = $1 AND v.id IN ({list}) \
             ORDER BY l.id, t.position, t.id, v.position, v.id"
        ),
        values,
    )
    .await?;
    for row in rows {
        let type_id = uid(tx, &row, "type_id")?;
        if out.last().is_none_or(|t| t.id != type_id) {
            out.push(OptionTypeView {
                id: type_id,
                name: row.try_get("", "type_name").map_err(db_err)?,
                label: row.try_get("", "type_label").map_err(db_err)?,
                values: Vec::new(),
            });
        }
        let value = OptionValueView {
            id: uid(tx, &row, "id")?,
            name: row.try_get("", "name").map_err(db_err)?,
            label: row.try_get("", "label").map_err(db_err)?,
        };
        if let Some(last) = out.last_mut() {
            last.values.push(value);
        }
    }
    Ok(out)
}

impl VariantView {
    pub fn options_text(&self, types: &[OptionTypeView]) -> String {
        types
            .iter()
            .flat_map(|t| {
                t.values
                    .iter()
                    .filter(|v| self.option_value_ids.contains(&v.id))
                    .map(move |v| format!("{}: {}", t.label, v.label))
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

async fn variant_views(
    tx: &Tx,
    ports: &Ports,
    rows: &[sea_orm::QueryResult],
) -> Result<Vec<VariantView>, WorkflowError> {
    let ids = rows.iter().map(|row| uid(tx, row, "id")).collect::<Result<Vec<_>, _>>()?;
    let prices = ports.pricing.base_prices(tx, &ids).await?;
    let stock = ports.inventory.stock(tx, &ids).await?;
    let mut options: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for chunk in ids.chunks(500) {
        let (list, binds) = in_list(2, chunk);
        for row in all(
            tx,
            &format!(
                "SELECT variant_id, option_value_id FROM variant_option_values \
                 WHERE store_id = $1 AND variant_id IN ({list}) ORDER BY created_at, id"
            ),
            binds,
        )
        .await?
        {
            options
                .entry(uid(tx, &row, "variant_id")?)
                .or_default()
                .push(uid(tx, &row, "option_value_id")?);
        }
    }
    rows.iter()
        .zip(ids)
        .map(|(row, id)| {
            let count = stock.get(&id).copied().unwrap_or_default();
            Ok(VariantView {
                id,
                sku: row.try_get("", "sku").map_err(db_err)?,
                price: prices.get(&id).and_then(|rows| rows.first().cloned()),
                stock: count.on_hand,
                available_stock: count.available,
                shopper_available: count.shopper_available,
                option_value_ids: options.remove(&id).unwrap_or_default(),
                tax_category_id: opt_uuid(tx.dialect(), row, "tax_category_id").map_err(|e| WorkflowError::new("internal_error", e))?,
                track_inventory: row
                    .try_get::<bool>("", "track_inventory")
                    .or_else(|_| row.try_get::<i32>("", "track_inventory").map(|v| v != 0))
                    .map_err(db_err)?,
            })
        })
        .collect()
}

pub async fn create_option_type(
    tx: &mut Tx,
    label: &str,
    values: &[String],
) -> Result<OptionTypeView, WorkflowError> {
    let label = require_text("label", label)?;
    let base = slugify(&label);
    let id = Uuid::now_v7();
    let mut name = base.clone();
    let mut n = 2;
    // The unique index settles concurrent creates, and the loser takes the next suffix.
    while exec(
        tx,
        "INSERT INTO option_types (id, store_id, name, label, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, now(), now()) ON CONFLICT (store_id, name) DO NOTHING",
        args![id, name, label.as_str()],
    )
    .await?
        == 0
    {
        let suffix = format!("-{n}");
        let stem: String = base.chars().take(255 - suffix.len()).collect();
        name = format!("{stem}{suffix}");
        n += 1;
    }
    for (position, value_label) in values.iter().enumerate() {
        create_option_value(tx, id, value_label, None, position as i32).await?;
    }
    tx.emit(
        "option_type.created",
        &format!("{{\"option_type_id\":\"{id}\"}}"),
    )
    .await
    .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    load_option_type(tx, id).await
}

#[derive(Clone, Debug, Default)]
pub struct UpdateOptionType {
    pub label: Option<String>,
    /// The full set of values: `Some(id)` keeps and relabels one, `None` adds one.
    pub option_values: Option<Vec<(Option<Uuid>, String)>>,
}

pub async fn update_option_type(
    tx: &mut Tx,
    id: Uuid,
    patch: UpdateOptionType,
) -> Result<OptionTypeView, WorkflowError> {
    begin_write(tx, "option_types").await?;
    let lock = match tx.dialect() {
        Dialect::Postgres => " FOR UPDATE",
        Dialect::Sqlite => "",
    };
    one(tx, &format!("SELECT id FROM option_types WHERE store_id = $1 AND id = $2{lock}"), args![id])
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "option type was not found"))?;
    let current = load_option_type(tx, id).await?;
    let label = match patch.label {
        Some(label) => require_text("label", &label)?,
        None => current.label.clone(),
    };
    if let Some(values) = patch.option_values {
        let mut kept = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        let mut labels = std::collections::HashSet::new();
        for (value_id, value_label) in &values {
            let value_label = require_text("values", value_label)?;
            if let Some(value_id) = value_id {
                let existing = current
                    .values
                    .iter()
                    .find(|v| v.id == *value_id)
                    .ok_or_else(|| WorkflowError::new("not_found", "option value was not found"))?;
                names.insert(existing.name.clone());
                if !kept.insert(*value_id) {
                    return Err(WorkflowError::invalid("values", "option value is duplicated"));
                }
            }
            if !labels.insert(value_label.to_lowercase()) {
                return Err(WorkflowError::invalid("values", "option value is duplicated"));
            }
        }
        for removed in current.values.iter().filter(|v| !kept.contains(&v.id)) {
            let used = one(
                tx,
                "SELECT 1 AS used FROM variant_option_values o \
                 JOIN variants v ON v.store_id = o.store_id AND v.id = o.variant_id \
                 WHERE o.store_id = $1 AND o.option_value_id = $2 AND v.deleted_at IS NULL LIMIT 1",
                args![removed.id],
            )
            .await?;
            if used.is_some() {
                return Err(WorkflowError::new("option_value_in_use", "a live variant uses this option value"));
            }
            // variant_option_values has no foreign key, so clear rows left by removed variants.
            exec(tx, "DELETE FROM variant_option_values WHERE store_id = $1 AND option_value_id = $2", args![removed.id])
                .await?;
            exec(tx, "DELETE FROM option_values WHERE store_id = $1 AND id = $2", args![removed.id]).await?;
        }
        for (position, (value_id, value_label)) in values.iter().enumerate() {
            match value_id {
                Some(value_id) => {
                    exec(
                        tx,
                        "UPDATE option_values SET label = $3, position = $4, updated_at = now() \
                         WHERE store_id = $1 AND id = $2",
                        args![*value_id, value_label.trim(), position as i32],
                    )
                    .await?;
                }
                None => {
                    // A kept value holds on to its internal name after a relabel.
                    let base = slugify(value_label.trim());
                    let mut name = base.clone();
                    let mut n = 2;
                    while !names.insert(name.clone()) {
                        name = format!("{base}-{n}");
                        n += 1;
                    }
                    create_option_value(tx, id, value_label, Some(name), position as i32).await?
                }
            }
        }
    }
    exec(tx, "UPDATE option_types SET label = $3, updated_at = now() WHERE store_id = $1 AND id = $2", args![id, label])
        .await?;
    emit(tx, "option_type.updated", serde_json::json!({"option_type_id": id})).await?;
    load_option_type(tx, id).await
}

async fn create_option_value(
    tx: &mut Tx,
    option_type_id: Uuid,
    label: &str,
    name: Option<String>,
    position: i32,
) -> Result<(), WorkflowError> {
    let label = require_text("values", label)?;
    let name = name.unwrap_or_else(|| slugify(&label));
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO option_values (id, store_id, option_type_id, name, label, position, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4, $5, $6, '{}'::jsonb, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO option_values (id, store_id, option_type_id, name, label, position, metadata, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, '{}', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), Uuid::now_v7()),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), option_type_id),
                name.into(),
                label.into(),
                position.into(),
            ],
        ))
        .await
        .map_err(|_| WorkflowError::invalid("values", "option value is duplicated"))?;
    Ok(())
}

pub async fn list_option_types(tx: &Tx) -> Result<Vec<OptionTypeView>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM option_types WHERE store_id = $1::uuid ORDER BY position, id"
        }
        Dialect::Sqlite => "SELECT id FROM option_types WHERE store_id = ? ORDER BY position, id",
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
    let mut out = Vec::new();
    for row in rows {
        let id = parse_uuid(tx.dialect(), &row, "id")
            .map_err(|e| WorkflowError::new("internal_error", e))?;
        out.push(load_option_type(tx, id).await?);
    }
    Ok(out)
}

async fn load_option_type(tx: &Tx, id: Uuid) -> Result<OptionTypeView, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id, name, label FROM option_types WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => "SELECT id, name, label FROM option_types WHERE store_id = ? AND id = ?",
    };
    let row = tx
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
        .ok_or_else(|| WorkflowError::new("not_found", "option type was not found"))?;
    let values_sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id, name, label FROM option_values WHERE store_id = $1::uuid AND option_type_id = $2::uuid ORDER BY position"
        }
        Dialect::Sqlite => {
            "SELECT id, name, label FROM option_values WHERE store_id = ? AND option_type_id = ? ORDER BY position"
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            values_sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), id),
            ],
        ))
        .await
        .map_err(db_err)?;
    let mut values = Vec::new();
    for value in rows {
        values.push(OptionValueView {
            id: parse_uuid(tx.dialect(), &value, "id")
                .map_err(|e| WorkflowError::new("internal_error", e))?,
            name: value.try_get("", "name").map_err(db_err)?,
            label: value.try_get("", "label").map_err(db_err)?,
        });
    }
    Ok(OptionTypeView {
        id,
        name: row.try_get("", "name").map_err(db_err)?,
        label: row.try_get("", "label").map_err(db_err)?,
        values,
    })
}

pub async fn create_category(
    tx: &mut Tx,
    name: &str,
    parent_id: Option<Uuid>,
) -> Result<CategoryView, WorkflowError> {
    let name = require_name(name)?;
    let id = Uuid::now_v7();
    let (permalink, pretty, depth) = if let Some(parent) = parent_id {
        let parent_row = load_category(tx, parent).await?;
        (
            format!("{}/{}", parent_row.permalink, slugify(&name)),
            format!("{} -> {}", parent_row.name, name),
            1,
        )
    } else {
        (slugify(&name), name.clone(), 0)
    };
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO categories (id, store_id, parent_id, position, depth, name, pretty_name, permalink, hide_from_nav, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, 0, $4, $5, $6, $7, FALSE, '{}'::jsonb, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO categories (id, store_id, parent_id, position, depth, name, pretty_name, permalink, hide_from_nav, metadata, created_at, updated_at) \
             VALUES (?, ?, ?, 0, ?, ?, ?, ?, 0, '{}', datetime('now'), datetime('now'))"
        }
    };
    let parent_val = match parent_id {
        Some(parent) => uuid_val(tx.dialect(), parent),
        None => sea_orm::Value::String(None),
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                parent_val,
                depth.into(),
                name.clone().into(),
                pretty.into(),
                permalink.clone().into(),
            ],
        ))
        .await
        .map_err(|_| WorkflowError::invalid("name", "category permalink is already used"))?;
    write_category_paths(tx, id, parent_id).await?;
    browse::publish_category_row(tx, id).await?;
    tx.emit(
        "category.created",
        &format!("{{\"category_id\":\"{id}\"}}"),
    )
    .await
    .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    Ok(CategoryView {
        id,
        name,
        permalink,
        parent_id,
    })
}

async fn write_category_paths(
    tx: &mut Tx,
    id: Uuid,
    parent_id: Option<Uuid>,
) -> Result<(), WorkflowError> {
    let insert = |ancestor: Uuid, distance: i32| {
        let dialect = tx.dialect();
        let sql = match dialect {
            Dialect::Postgres => {
                "INSERT INTO category_paths (id, store_id, ancestor_id, descendant_id, distance, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, $5, now(), now())"
            }
            Dialect::Sqlite => {
                "INSERT INTO category_paths (id, store_id, ancestor_id, descendant_id, distance, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, datetime('now'), datetime('now'))"
            }
        };
        (sql, ancestor, distance)
    };
    let (sql, _, _) = insert(id, 0);
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), Uuid::now_v7()),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), id),
                0.into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    if let Some(parent) = parent_id {
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "SELECT ancestor_id, distance FROM category_paths WHERE store_id = $1::uuid AND descendant_id = $2::uuid"
            }
            Dialect::Sqlite => {
                "SELECT ancestor_id, distance FROM category_paths WHERE store_id = ? AND descendant_id = ?"
            }
        };
        let rows = tx
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), parent),
                ],
            ))
            .await
            .map_err(db_err)?;
        for row in rows {
            let ancestor = parse_uuid(tx.dialect(), &row, "ancestor_id")
                .map_err(|e| WorkflowError::new("internal_error", e))?;
            let distance: i32 = row.try_get("", "distance").map_err(db_err)?;
            let (sql, _, _) = insert(ancestor, distance + 1);
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend(tx.dialect()),
                    sql,
                    [
                        uuid_val(tx.dialect(), Uuid::now_v7()),
                        uuid_val(tx.dialect(), tx.store_id()),
                        uuid_val(tx.dialect(), ancestor),
                        uuid_val(tx.dialect(), id),
                        (distance + 1).into(),
                    ],
                ))
                .await
                .map_err(db_err)?;
        }
    }
    Ok(())
}

pub async fn list_categories(tx: &Tx) -> Result<Vec<CategoryView>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id, name, permalink, parent_id FROM categories WHERE store_id = $1::uuid ORDER BY permalink"
        }
        Dialect::Sqlite => {
            "SELECT id, name, permalink, parent_id FROM categories WHERE store_id = ? ORDER BY permalink"
        }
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
    let mut out = Vec::new();
    for row in rows {
        out.push(CategoryView {
            id: parse_uuid(tx.dialect(), &row, "id")
                .map_err(|e| WorkflowError::new("internal_error", e))?,
            name: row.try_get("", "name").map_err(db_err)?,
            permalink: row.try_get("", "permalink").map_err(db_err)?,
            parent_id: opt_uuid(tx.dialect(), &row, "parent_id")
                .map_err(|e| WorkflowError::new("internal_error", e))?,
        });
    }
    Ok(out)
}

async fn load_category(tx: &Tx, id: Uuid) -> Result<CategoryView, WorkflowError> {
    list_categories(tx)
        .await?
        .into_iter()
        .find(|category| category.id == id)
        .ok_or_else(|| WorkflowError::new("not_found", "category was not found"))
}

#[async_trait::async_trait]
impl CatalogDomainPort for Catalog {
    async fn import_product(&self, tx: &mut Tx, ports: &Ports, row: ecom_kernel::ports::dto::ProductImportRow) -> Result<Uuid, WorkflowError> {
        csv::import(tx, ports, row).await
    }

    async fn export_products(&self, tx: &Tx, ports: &Ports, search: &str, after: Option<Uuid>) -> Result<ecom_kernel::ports::dto::ExportPage, WorkflowError> {
        csv::export(tx, ports, search, after).await
    }

    async fn variants(
        &self,
        tx: &Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, VariantInfo>, WorkflowError> {
        let mut out = HashMap::new();
        for chunk in ids.chunks(500) {
            let (list, binds) = in_list(2, chunk);
            let rows = all(
                tx,
                &format!(
                    "SELECT id, product_id, sku FROM variants WHERE store_id = $1 AND id IN ({list}) AND deleted_at IS NULL"
                ),
                binds,
            )
            .await?;
            for row in rows {
                let id = uid(tx, &row, "id")?;
                out.insert(
                    id,
                    VariantInfo {
                        id,
                        product_id: uid(tx, &row, "product_id")?,
                        sku: row.try_get("", "sku").ok(),
                        purchasable: false,
                    },
                );
            }
        }
        Ok(out)
    }

    async fn purchasable(
        &self,
        tx: &Tx,
        ids: &[Uuid],
    ) -> Result<std::collections::HashSet<Uuid>, WorkflowError> {
        let mut out = std::collections::HashSet::new();
        for chunk in ids.chunks(500) {
            let (list, binds) = in_list(2, chunk);
            let rows = all(
                tx,
                &format!(
                    "SELECT v.id FROM variants v JOIN products p ON p.store_id = v.store_id AND p.id = v.product_id \
                     WHERE v.store_id = $1 AND v.id IN ({list}) \
                     AND v.deleted_at IS NULL AND p.deleted_at IS NULL AND p.status = 'active'"
                ),
                binds,
            )
            .await?;
            for row in rows {
                out.insert(uid(tx, &row, "id")?);
            }
        }
        Ok(out)
    }

    async fn options_text(&self, tx: &Tx, variant: Uuid) -> Result<String, WorkflowError> {
        let rows = all(
            tx,
            "SELECT t.label AS type_label, o.label FROM variant_option_values vo \
             JOIN variants v ON v.store_id = vo.store_id AND v.id = vo.variant_id \
             JOIN option_values o ON o.store_id = vo.store_id AND o.id = vo.option_value_id \
             JOIN option_types t ON t.store_id = o.store_id AND t.id = o.option_type_id \
             LEFT JOIN product_option_types l ON l.store_id = t.store_id AND l.option_type_id = t.id \
               AND l.product_id = v.product_id \
             WHERE vo.store_id = $1 AND vo.variant_id = $2 \
             ORDER BY l.id, t.position, t.id, o.position, o.id",
            args![variant],
        )
        .await?;
        let pairs = rows
            .iter()
            .map(|row| {
                let label = |col| row.try_get::<String>("", col).map_err(db_err);
                Ok(format!("{}: {}", label("type_label")?, label("label")?))
            })
            .collect::<Result<Vec<_>, WorkflowError>>()?;
        Ok(pairs.join(", "))
    }

    async fn visible_products(
        &self,
        tx: &Tx,
        channel: Uuid,
        ids: &[Uuid],
    ) -> Result<Vec<Uuid>, WorkflowError> {
        let mut visible = std::collections::HashSet::new();
        for chunk in ids.chunks(500) {
            let (list, binds) = in_list(3, chunk);
            let mut values = args![channel];
            values.extend(binds);
            let rows = all(
                tx,
                &format!(
                    "SELECT p.id FROM products p WHERE p.store_id = $1 AND p.id IN ({list}) \
                     AND p.deleted_at IS NULL AND p.status = 'active' \
                     AND EXISTS (SELECT 1 FROM product_publications pp WHERE pp.store_id = p.store_id \
                       AND pp.product_id = p.id AND pp.channel_id = $2 \
                       AND (pp.unpublished_at IS NULL OR pp.unpublished_at > now()) \
                       AND (pp.published_at IS NULL OR pp.published_at <= now())) \
                     AND EXISTS (SELECT 1 FROM prices pr JOIN variants v \
                       ON v.store_id = pr.store_id AND v.id = pr.variant_id \
                       WHERE pr.store_id = p.store_id AND v.product_id = p.id AND v.deleted_at IS NULL \
                       AND pr.price_list_id IS NULL AND pr.deleted_at IS NULL)"
                ),
                values,
            )
            .await?;
            for row in rows {
                visible.insert(uid(tx, &row, "id")?);
            }
        }
        Ok(ids.iter().copied().filter(|id| visible.contains(id)).collect())
    }

    async fn product_variants(
        &self,
        tx: &Tx,
        products: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<VariantInfo>>, WorkflowError> {
        let mut out = HashMap::new();
        for product in products {
            let sql = match tx.dialect() {
                Dialect::Postgres => {
                    "SELECT id FROM variants WHERE store_id = $1::uuid AND product_id = $2::uuid AND deleted_at IS NULL"
                }
                Dialect::Sqlite => {
                    "SELECT id FROM variants WHERE store_id = ? AND product_id = ? AND deleted_at IS NULL"
                }
            };
            let rows = tx
                .conn()
                .query_all_raw(Statement::from_sql_and_values(
                    backend(tx.dialect()),
                    sql,
                    [
                        uuid_val(tx.dialect(), tx.store_id()),
                        uuid_val(tx.dialect(), *product),
                    ],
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
            let variants = self.variants(tx, &ids).await?;
            out.insert(*product, variants.into_values().collect());
        }
        Ok(out)
    }

    async fn tax_categories(&self, tx: &Tx, variants: &[Uuid]) -> Result<HashMap<Uuid, Uuid>, WorkflowError> {
        let mut out = HashMap::new();
        for chunk in variants.chunks(500) {
            let (list, binds) = in_list(2, chunk);
            let rows = all(
                tx,
                &format!(
                    "SELECT v.id, COALESCE(v.tax_category_id, p.tax_category_id) AS tax_category_id FROM variants v \
                     JOIN products p ON p.store_id = v.store_id AND p.id = v.product_id \
                     WHERE v.store_id = $1 AND v.id IN ({list}) AND COALESCE(v.tax_category_id, p.tax_category_id) IS NOT NULL"
                ),
                binds,
            )
            .await?;
            for row in rows {
                out.insert(uid(tx, &row, "id")?, uid(tx, &row, "tax_category_id")?);
            }
        }
        Ok(out)
    }

    async fn clear_tax_category(&self, tx: &mut Tx, category: Uuid) -> Result<(), WorkflowError> {
        for table in ["products", "variants"] {
            exec(tx, &format!("UPDATE {table} SET tax_category_id = NULL WHERE store_id = $1 AND tax_category_id = $2"), args![category]).await?;
        }
        Ok(())
    }

    async fn seller_product_counts(
        &self,
        tx: &Tx,
        sellers: &[Uuid],
    ) -> Result<HashMap<Uuid, ecom_kernel::ports::dto::SellerProductCounts>, WorkflowError> {
        let mut out = HashMap::new();
        for seller in sellers {
            let rows = all(
                tx,
                "SELECT status, COUNT(*) AS n FROM products WHERE store_id = $1 AND seller_id = $2 AND deleted_at IS NULL GROUP BY status",
                args![*seller],
            )
            .await?;
            let mut counts = ecom_kernel::ports::dto::SellerProductCounts::new();
            for row in rows {
                let status: String = row.try_get("", "status").map_err(db_err)?;
                let n: i64 = row
                    .try_get("", "n")
                    .or_else(|_| row.try_get::<i32>("", "n").map(i64::from))
                    .map_err(db_err)?;
                counts.insert(status, n);
            }
            out.insert(*seller, counts);
        }
        Ok(out)
    }

    async fn release_seller(&self, tx: &mut Tx, seller: Uuid) -> Result<(), WorkflowError> {
        begin_write(tx, "products").await?;
        let lock = match tx.dialect() {
            Dialect::Postgres => " FOR UPDATE",
            Dialect::Sqlite => "",
        };
        let rows = all(
            tx,
            &format!(
                "SELECT id FROM products WHERE store_id = $1 AND seller_id = $2 AND deleted_at IS NULL ORDER BY id{lock}"
            ),
            args![seller],
        )
        .await?;
        let _variants = all(
            tx,
            &format!(
                "SELECT id FROM variants WHERE store_id = $1 AND seller_id = $2 AND deleted_at IS NULL ORDER BY id{lock}"
            ),
            args![seller],
        )
        .await?;
        exec(
            tx,
            "UPDATE variants SET seller_id = NULL, updated_at = now() WHERE store_id = $1 AND seller_id = $2",
            args![seller],
        )
        .await?;
        exec(
            tx,
            "UPDATE products SET seller_id = NULL, updated_at = now() WHERE store_id = $1 AND seller_id = $2",
            args![seller],
        )
        .await?;
        for row in rows {
            let id = uid(tx, &row, "id")?;
            emit(tx, "product.updated", serde_json::json!({ "product_id": id })).await?;
        }
        Ok(())
    }

    async fn live_products(&self, tx: &Tx, ids: &[Uuid]) -> Result<std::collections::HashSet<Uuid>, WorkflowError> {
        let mut out = std::collections::HashSet::new();
        for chunk in ids.chunks(500) {
            let (list, binds) = in_list(2, chunk);
            let rows = all(
                tx,
                &format!(
                    "SELECT id FROM products WHERE store_id = $1 AND id IN ({list}) AND deleted_at IS NULL"
                ),
                binds,
            )
            .await?;
            for row in rows {
                out.insert(uid(tx, &row, "id")?);
            }
        }
        Ok(out)
    }
}
