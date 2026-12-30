//! Product rows of CSV imports and exports.

use std::collections::HashMap;

use ecom_db::Dialect;
use ecom_kernel::Tx;
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{CsvRow, ExportPage, LevelUpsert, LocationInfo, WorkflowError};
use uuid::Uuid;

use crate::sql::{all, args, exec, one, uid};
use crate::{
    CreateProduct, CreateVariant, UpdateProduct, UpdateVariant, activate_product, archive_product,
    begin_write, create_category, create_option_type, create_option_value, create_product,
    create_variant, draft_product, field_code, hold_tax_category, index_product,
    list_categories, load_option_type, load_product, load_products,
    lock_product, product_option_types, slugify, update_product, update_variant,
};

type Res<T> = Result<T, WorkflowError>;

const PAGE: usize = 200;

fn bounded<'a>(row: &'a CsvRow, field: &'static str, max: usize) -> Res<Option<&'a str>> {
    let value = row.get(field);
    if value.is_some_and(|v| v.chars().count() > max) {
        return Err(WorkflowError::invalid(field, format!("must be at most {max} characters")));
    }
    Ok(value)
}

fn required<'a>(row: &'a CsvRow, field: &'static str, max: usize) -> Res<&'a str> {
    bounded(row, field, max)?.ok_or_else(|| WorkflowError::invalid(field, "is required"))
}

pub(crate) async fn import(tx: &mut Tx, ports: &Ports, row: CsvRow) -> Res<Uuid> {
    // Only price is always required; slug, sku, and name are checked once the row is known to create.
    let slug = bounded(&row, "slug", 255)?.map(slugify);
    let sku = bounded(&row, "sku", 255)?;
    let name = bounded(&row, "name", 255)?;
    let price = required(&row, "price", 64)?;
    let status = bounded(&row, "status", 32)?.map(str::to_ascii_lowercase);
    if status.as_deref().is_some_and(|s| !["draft", "active", "archived"].contains(&s)) {
        return Err(WorkflowError::invalid("status", "must be draft, active, or archived"));
    }
    let description = bounded(&row, "description", 100_000)?;
    let count = match row.get("inventory_count") {
        Some(raw) => Some(
            raw.parse::<i32>()
                .ok()
                .filter(|n| *n >= 0)
                .ok_or_else(|| WorkflowError::invalid("inventory_count", "must be a whole number of zero or more"))?,
        ),
        None => None,
    };
    let location = bounded(&row, "stock_location", 255)?;
    let tax = bounded(&row, "tax_category", 255)?;
    let category = bounded(&row, "category1", 255)?;
    let option = match (bounded(&row, "option1_name", 255)?, bounded(&row, "option1_value", 255)?) {
        (Some(kind), Some(value)) => Some((kind, value)),
        (None, None) => None,
        (Some(_), None) => return Err(WorkflowError::invalid("option1_value", "is required with option1_name")),
        (None, Some(_)) => return Err(WorkflowError::invalid("option1_name", "is required with option1_value")),
    };

    begin_write(tx, "products").await?;
    if tx.dialect() == Dialect::Postgres {
        // Imports of one store take turns, so two never create the same product, option, or category.
        exec(tx, "SELECT pg_advisory_xact_lock(hashtextextended('csv-products:' || $1::text, 0))", vec![]).await?;
    }
    let tax_category = match tax {
        Some(tax) => {
            let names = ports.pricing.tax_category_names(tx).await?;
            let found = names.iter().find(|(_, n)| n.to_lowercase() == tax.to_lowercase()).map(|(id, _)| *id);
            Some(found.ok_or_else(|| WorkflowError::invalid("tax_category", "was not found"))?)
        }
        None => None,
    };
    hold_tax_category(tx, ports, tax_category).await?;
    let location_id = match location {
        Some(location) => {
            let wanted = location.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
            let found = ports
                .inventory
                .store_locations(tx)
                .await?
                .into_iter()
                .find(|l| l.name.to_lowercase() == wanted)
                .ok_or_else(|| WorkflowError::invalid("stock_location", "was not found"))?;
            if !found.active {
                return Err(WorkflowError::invalid("stock_location", "is inactive"));
            }
            Some(found.id)
        }
        None => None,
    };

    let existing = match &slug {
        Some(slug) => one(tx, "SELECT id FROM products WHERE store_id = $1 AND slug = $2 AND deleted_at IS NULL", args![slug.as_str()])
            .await?
            .map(|r| uid(tx, &r, "id"))
            .transpose()?,
        None => None,
    };
    // A row without a slug can still name one variant of an existing product by its SKU.
    let existing = match (existing, slug.is_none(), sku) {
        (None, true, Some(sku)) => one(
            tx,
            "SELECT v.product_id FROM variants v JOIN products p ON p.store_id = v.store_id AND p.id = v.product_id \
             WHERE v.store_id = $1 AND lower(v.sku) = lower($2) AND v.deleted_at IS NULL AND p.deleted_at IS NULL",
            args![sku],
        )
        .await?
        .map(|r| uid(tx, &r, "product_id"))
        .transpose()?,
        (found, ..) => found,
    };
    let creates = existing.is_none();
    let sku = match sku {
        Some(sku) => sku,
        None if creates => return Err(WorkflowError::invalid("sku", "is required to create a product")),
        None => "",
    };
    let (product, variant) = match existing {
        None => {
            let name = name.ok_or_else(|| WorkflowError::invalid("name", "is required to create a product"))?;
            let slug = slug.clone().unwrap_or_else(|| slugify(name));
            let created = create_product(
                tx,
                ports,
                CreateProduct {
                    name: name.into(),
                    slug: Some(slug),
                    description: description.map(str::to_string),
                    sku: Some(sku.into()),
                    price: Some(price.into()),
                    stock: None,
                    category_ids: Vec::new(),
                    tax_category_id: tax_category,
                    delivery_profile_id: None,
                },
            )
            .await?;
            let variant = created.variants[0].id;
            (created.id, variant)
        }
        Some(id) => {
            lock_product(tx, id).await?;
            update_product(
                tx,
                ports,
                id,
                UpdateProduct {
                    name: name.map(str::to_string),
                    description: description.map(str::to_string),
                    tax_category_id: tax_category.map(Some),
                    ..Default::default()
                },
            )
            .await?;
            let found = if sku.is_empty() {
                one(tx, "SELECT default_variant_id AS id FROM products WHERE store_id = $1 AND id = $2", args![id]).await?
            } else {
                one(
                    tx,
                    "SELECT id FROM variants WHERE store_id = $1 AND product_id = $2 AND lower(sku) = lower($3) AND deleted_at IS NULL",
                    args![id, sku],
                )
                .await?
            }
            .and_then(|r| crate::sql::opt_uuid(tx.dialect(), &r, "id").ok().flatten());
            let variant = match found {
                Some(variant) => {
                    let patch = UpdateVariant { price: Some(price.into()), ..Default::default() };
                    update_variant(tx, ports, id, variant, patch).await?.id
                }
                None => {
                    if sku.is_empty() {
                        return Err(WorkflowError::invalid("sku", "is required to add a variant"));
                    }
                    let input = CreateVariant { sku: Some(sku.into()), price: Some(price.into()), stock: None, options: Vec::new(), tax_category_id: None };
                    create_variant(tx, ports, id, input).await?.id
                }
            };
            (id, variant)
        }
    };

    if let Some(category) = category {
        let category = category_id(tx, category).await?;
        let current = load_product(tx, ports, product).await?.category_ids;
        if current.first() != Some(&category) {
            let mut ids = vec![category];
            ids.extend(current.into_iter().filter(|c| *c != category));
            update_product(tx, ports, product, UpdateProduct { category_ids: Some(ids), ..Default::default() }).await?;
        }
    }
    if let Some((kind, value)) = option {
        let (kind, value) = option_ids(tx, kind, value).await?;
        let mut options = Vec::new();
        for r in all(tx, "SELECT option_type_id, option_value_id FROM variant_option_values WHERE store_id = $1 AND variant_id = $2 ORDER BY id", args![variant]).await? {
            options.push((uid(tx, &r, "option_type_id")?, uid(tx, &r, "option_value_id")?));
        }
        if !options.contains(&(kind, value)) {
            options.retain(|(k, _)| *k != kind);
            options.push((kind, value));
            update_variant(tx, ports, product, variant, UpdateVariant { options: Some(options), ..Default::default() }).await?;
        }
    }
    if let Some(count) = count {
        let location_id = match location_id {
            Some(id) => id,
            None => ports.inventory.ensure_default_location(tx).await?,
        };
        ports
            .inventory
            .upsert_levels(tx, &[LevelUpsert { variant_id: variant, location_id, count_on_hand: count }])
            .await
            .map_err(field_code("invalid_stock"))?;
    }
    match status.as_deref() {
        Some("active") => drop(activate_product(tx, ports, product).await?),
        Some("archived") => drop(archive_product(tx, ports, product).await?),
        Some(_) => drop(draft_product(tx, ports, product).await?),
        None => {}
    }
    index_product(tx, product).await?;
    Ok(product)
}

async fn category_id(tx: &mut Tx, name: &str) -> Res<Uuid> {
    let found = one(
        tx,
        "SELECT id FROM categories WHERE store_id = $1 AND (lower(name) = lower($2) OR permalink = $3) \
         ORDER BY CASE WHEN lower(name) = lower($2) THEN 0 ELSE 1 END, id LIMIT 1",
        args![name, slugify(name)],
    )
    .await?
    .map(|r| uid(tx, &r, "id"))
    .transpose()?;
    match found {
        Some(id) => Ok(id),
        None => Ok(create_category(tx, name, None).await?.id),
    }
}

async fn option_ids(tx: &mut Tx, kind: &str, value: &str) -> Res<(Uuid, Uuid)> {
    let id = one(tx, "SELECT id FROM option_types WHERE store_id = $1 AND lower(label) = lower($2) ORDER BY position, id LIMIT 1", args![kind])
        .await?
        .map(|r| uid(tx, &r, "id"))
        .transpose()?;
    let Some(id) = id else {
        let created = create_option_type(tx, kind, &[value.to_string()]).await?;
        return Ok((created.id, created.values[0].id));
    };
    if tx.dialect() == Dialect::Postgres {
        one(tx, "SELECT id FROM option_types WHERE store_id = $1 AND id = $2 FOR UPDATE", args![id]).await?;
    }
    let current = load_option_type(tx, id).await?;
    let label = value.to_lowercase();
    if let Some(v) = current.values.iter().find(|v| v.label.to_lowercase() == label) {
        return Ok((id, v.id));
    }
    let base = slugify(value);
    let mut name = base.clone();
    let mut n = 2;
    while current.values.iter().any(|v| v.name == name) {
        name = format!("{base}-{n}");
        n += 1;
    }
    create_option_value(tx, id, value, Some(name.clone()), current.values.len() as i32).await?;
    let row = one(tx, "SELECT id FROM option_values WHERE store_id = $1 AND option_type_id = $2 AND name = $3", args![id, name])
        .await?
        .ok_or_else(|| WorkflowError::new("internal_error", "option value missing"))?;
    Ok((id, uid(tx, &row, "id")?))
}

pub(crate) async fn export(tx: &Tx, ports: &Ports, search: &str, after: Option<Uuid>) -> Res<ExportPage> {
    let search = search.trim();
    let mut sql = String::from("SELECT p.id FROM products p WHERE p.store_id = $1 AND p.deleted_at IS NULL AND p.status <> 'archived'");
    let mut binds = Vec::new();
    if !search.is_empty() {
        let escaped = search.replace('!', "!!").replace('%', "!%").replace('_', "!_");
        binds.push(format!("%{escaped}%").into());
        sql.push_str(
            " AND (lower(p.name) LIKE lower($2) ESCAPE '!' OR EXISTS ( \
               SELECT 1 FROM variants v WHERE v.store_id = p.store_id AND v.product_id = p.id \
               AND v.deleted_at IS NULL AND lower(v.sku) LIKE lower($2) ESCAPE '!'))",
        );
    }
    if let Some(after) = after {
        binds.push(after.into());
        sql.push_str(&format!(" AND p.id < ${}", binds.len() + 1));
    }
    sql.push_str(&format!(" ORDER BY p.id DESC LIMIT {}", PAGE + 1));
    let mut ids = all(tx, &sql, binds).await?.iter().map(|r| uid(tx, r, "id")).collect::<Res<Vec<_>>>()?;
    let more = ids.len() > PAGE;
    ids.truncate(PAGE);
    let next = if more { ids.last().copied() } else { None };
    let products = load_products(tx, ports, &ids).await?;

    let variants: Vec<Uuid> = products.iter().flat_map(|p| p.variants.iter().map(|v| v.id)).collect();
    let levels = ports.inventory.levels(tx, &variants).await?;
    let locations: HashMap<Uuid, LocationInfo> =
        ports.inventory.store_locations(tx).await?.into_iter().map(|l| (l.id, l)).collect();
    let taxes = ports.pricing.tax_category_names(tx).await?;
    let categories: HashMap<Uuid, String> = list_categories(tx).await?.into_iter().map(|c| (c.id, c.name)).collect();

    let mut rows = Vec::new();
    for p in &products {
        let types = product_option_types(tx, p).await?;
        for v in &p.variants {
            let mut row = CsvRow::default();
            let mut put = |k: &str, val: Option<String>| {
                if let Some(val) = val.filter(|s| !s.is_empty()) {
                    row.fields.insert(k.into(), val);
                }
            };
            put("slug", Some(p.slug.clone()));
            put("sku", v.sku.clone());
            put("name", Some(p.name.clone()));
            put("price", v.price.as_ref().map(|m| m.amount.clone()));
            put("status", Some(p.status.clone()));
            put("description", p.description.clone());
            let held = levels.get(&v.id).map(Vec::as_slice).unwrap_or_default();
            let level = held
                .iter()
                .filter(|l| locations.get(&l.stock_location_id).is_some_and(|s| s.active))
                .min_by_key(|l| (!locations[&l.stock_location_id].is_default, l.stock_location_id));
            if let Some(level) = level.filter(|_| v.track_inventory) {
                put("inventory_count", Some(level.count_on_hand.to_string()));
                put("stock_location", Some(locations[&level.stock_location_id].name.clone()));
            }
            put("tax_category", p.tax_category_id.and_then(|t| taxes.get(&t).cloned()));
            put("category1", p.category_ids.first().and_then(|c| categories.get(c).cloned()));
            let option = types.iter().find_map(|t| {
                t.values.iter().find(|o| v.option_value_ids.contains(&o.id)).map(|o| (t.label.clone(), o.label.clone()))
            });
            if let Some((kind, value)) = option {
                put("option1_name", Some(kind));
                put("option1_value", Some(value));
            }
            rows.push(row);
        }
    }
    Ok(ExportPage { rows, next })
}
