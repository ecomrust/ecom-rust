//! Digital assets attached to variants and the download links buyers receive.

use std::collections::HashMap;

use ecom_db::Dialect;
use ecom_kernel::files::{hex, mac, rfc3339, same, unix_now};
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{EmailRequest, FileInfo, WorkflowError};
use ecom_kernel::{TenantContext, Tx};
use rand::RngCore;
use sea_orm::QueryResult;
use serde_json::json;
use uuid::Uuid;

use crate::fulfill::{FulfillInput, OrderFulfillment, fulfill, order_fulfillments};
use crate::sql::{self, Result, all, exec, one};
use crate::{Fulfillment, config};

#[derive(Clone, Debug)]
pub struct DigitalAsset {
    pub id: Uuid,
    pub variant_id: Uuid,
    pub file: FileInfo,
    pub authorized_clicks: Option<i32>,
    pub authorized_days: Option<i32>,
}

#[derive(Clone, Debug)]
pub struct DigitalAssetInput {
    /// Defaults to the product's default variant.
    pub variant_id: Option<Uuid>,
    pub file_id: Uuid,
    pub authorized_clicks: Option<i32>,
    pub authorized_days: Option<i32>,
}

#[derive(Clone, Debug)]
pub struct DigitalLink {
    pub id: Uuid,
    pub order_id: Uuid,
    pub line_item_id: Uuid,
    pub digital_asset_id: Uuid,
    pub file: FileInfo,
    pub access_counter: i32,
    /// Downloads allowed in all; `None` is unlimited.
    pub authorized_clicks: Option<i64>,
    pub expires_at: Option<String>,
    pub expired: bool,
    pub access_limit_exceeded: bool,
    pub authorizable: bool,
    pub token: String,
    pub issued_at: String,
    pub created_at: String,
    pub updated_at: String,
}

fn missing(what: &str) -> WorkflowError {
    WorkflowError::new("not_found", format!("{what} was not found"))
}

fn refused() -> WorkflowError {
    WorkflowError::new("digital_link_unavailable", "download link is unavailable")
}

fn pepper(ports: &Ports) -> Result<Vec<u8>> {
    ports
        .token_pepper
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or_else(|| sql::db_err("token pepper is not configured"))
}

fn token(key: &[u8], store: Uuid, id: Uuid, nonce: &str) -> String {
    let sig = mac(key, &[b"ecom:digital-link", store.as_bytes(), id.as_bytes(), nonce.as_bytes()]);
    format!("{}.{}", id.simple(), hex(&sig))
}

/// Lock a live product and return its default variant.
async fn lock_product(tx: &Tx, product: Uuid) -> Result<Option<Uuid>> {
    if tx.dialect() == Dialect::Sqlite {
        exec(tx, "UPDATE products SET updated_at = updated_at WHERE store_id = $1 AND id = $2", vec![product.into()]).await?;
    }
    let lock = if tx.dialect() == Dialect::Postgres { " FOR UPDATE" } else { "" };
    let row = one(
        tx,
        &format!("SELECT default_variant_id FROM products WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL{lock}"),
        vec![product.into()],
    )
    .await?
    .ok_or_else(|| missing("product"))?;
    sql::opt_id(&row, "default_variant_id")
}

pub async fn digital_assets(tx: &Tx, ports: &Ports, product: Uuid) -> Result<Vec<DigitalAsset>> {
    one(tx, "SELECT id FROM products WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL", vec![product.into()])
        .await?
        .ok_or_else(|| missing("product"))?;
    let rows = all(
        tx,
        "SELECT a.id, a.variant_id, a.file_id, a.authorized_clicks, a.authorized_days FROM digital_assets a \
         JOIN variants v ON v.store_id = a.store_id AND v.id = a.variant_id \
         WHERE a.store_id = $1 AND v.product_id = $2 AND v.deleted_at IS NULL ORDER BY a.id",
        vec![product.into()],
    )
    .await?;
    let ids = rows.iter().map(|r| sql::id(r, "file_id")).collect::<Result<Vec<_>>>()?;
    let files = ports.file.get_many(tx, &ids).await?;
    let mut out = Vec::with_capacity(rows.len());
    for (row, file) in rows.iter().zip(ids) {
        let Some(file) = files.get(&file) else { continue };
        out.push(DigitalAsset {
            id: sql::id(row, "id")?,
            variant_id: sql::id(row, "variant_id")?,
            file: file.clone(),
            authorized_clicks: sql::opt_int(row, "authorized_clicks")?,
            authorized_days: sql::opt_int(row, "authorized_days")?,
        });
    }
    Ok(out)
}

pub async fn create_digital_asset(
    tx: &mut Tx,
    ports: &Ports,
    product: Uuid,
    input: DigitalAssetInput,
) -> Result<DigitalAsset> {
    for (field, value) in [("authorized_clicks", input.authorized_clicks), ("authorized_days", input.authorized_days)] {
        if value.is_some_and(|v| !(1..=100_000).contains(&v)) {
            return Err(WorkflowError::invalid(field, "must be 1 to 100000"));
        }
    }
    let default = lock_product(tx, product).await?;
    let variant = input
        .variant_id
        .or(default)
        .ok_or_else(|| WorkflowError::invalid("variant_id", "is required"))?;
    one(
        tx,
        "SELECT id FROM variants WHERE store_id = $1 AND id = $2 AND product_id = $3 AND deleted_at IS NULL",
        vec![variant.into(), product.into()],
    )
    .await?
    .ok_or_else(|| WorkflowError::invalid("variant_id", "is not a variant of this product"))?;
    let file = ports.file.claim_private(tx, input.file_id).await?;
    if file.byte_size > ecom_kernel::files::DIGITAL_MAX_BYTES {
        return Err(WorkflowError::new("file_too_large", "file is too large"));
    }
    let id = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO digital_assets (id, store_id, variant_id, file_id, authorized_clicks, authorized_days, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, now(), now())",
        vec![id.into(), variant.into(), file.id.into(), input.authorized_clicks.into(), input.authorized_days.into()],
    )
    .await?;
    Ok(DigitalAsset {
        id,
        variant_id: variant,
        file,
        authorized_clicks: input.authorized_clicks,
        authorized_days: input.authorized_days,
    })
}

/// Delete an asset and the links issued for it.
pub async fn delete_digital_asset(tx: &mut Tx, product: Uuid, asset: Uuid) -> Result<()> {
    lock_product(tx, product).await?;
    let gone = exec(
        tx,
        "DELETE FROM digital_assets WHERE store_id = $1 AND id = $2 AND variant_id IN \
         (SELECT id FROM variants WHERE store_id = $1 AND product_id = $3)",
        vec![asset.into(), product.into()],
    )
    .await?;
    if gone == 0 {
        return Err(missing("digital asset"));
    }
    exec(tx, "DELETE FROM digital_links WHERE store_id = $1 AND digital_asset_id = $2", vec![asset.into()]).await?;
    Ok(())
}

/// Issue a link for each asset of the fulfillment's lines. Existing links gain the new units.
pub(crate) async fn issue(tx: &Tx, f: &OrderFulfillment) -> Result<()> {
    for item in &f.items {
        let assets = all(
            tx,
            if tx.dialect() == Dialect::Postgres {
                "SELECT id FROM digital_assets WHERE store_id = $1 AND variant_id = $2 ORDER BY id FOR SHARE"
            } else {
                "SELECT id FROM digital_assets WHERE store_id = $1 AND variant_id = $2 ORDER BY id"
            },
            vec![item.variant_id.into()],
        )
        .await?;
        for asset in &assets {
            let mut nonce = [0u8; 16];
            rand::rngs::OsRng.fill_bytes(&mut nonce);
            exec(
                tx,
                "INSERT INTO digital_links (id, store_id, digital_asset_id, order_id, line_item_id, quantity, \
                 token_nonce, issued_at, created_at, updated_at) VALUES ($2, $1, $3, $4, $5, $6, $7, now(), now(), now()) \
                 ON CONFLICT (store_id, line_item_id, digital_asset_id) DO UPDATE SET \
                 quantity = digital_links.quantity + excluded.quantity, updated_at = excluded.updated_at",
                vec![
                    Uuid::now_v7().into(),
                    sql::id(asset, "id")?.into(),
                    f.order_id.into(),
                    item.line_item_id.into(),
                    item.quantity.into(),
                    hex(&nonce).into(),
                ],
            )
            .await?;
        }
    }
    Ok(())
}

fn link_select(tx: &Tx, filter: &str) -> String {
    let d = tx.dialect();
    let stamp = |col: &str| format!("{} AS {col}", ecom_db::dialect::rfc3339_expr(d, &format!("l.{col}")));
    let epoch = match d {
        Dialect::Postgres => "CAST(FLOOR(EXTRACT(EPOCH FROM l.issued_at)) AS bigint)",
        Dialect::Sqlite => "CAST(strftime('%s', l.issued_at) AS INTEGER)",
    };
    format!(
        "SELECT l.id, l.order_id, l.line_item_id, l.digital_asset_id, l.quantity, l.token_nonce, l.access_counter, \
         a.file_id, a.authorized_clicks, a.authorized_days, {epoch} AS issued, {}, {}, {} \
         FROM digital_links l JOIN digital_assets a ON a.store_id = l.store_id AND a.id = l.digital_asset_id \
         WHERE l.store_id = $1 AND {filter} ORDER BY l.id DESC",
        stamp("issued_at"),
        stamp("created_at"),
        stamp("updated_at"),
    )
}

async fn links(tx: &Tx, ports: &Ports, rows: Vec<QueryResult>) -> Result<Vec<DigitalLink>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let key = pepper(ports)?;
    let ids = rows.iter().map(|r| sql::id(r, "file_id")).collect::<Result<Vec<_>>>()?;
    let files = ports.file.get_many(tx, &ids).await?;
    let mut paid: HashMap<Uuid, bool> = HashMap::new();
    let now = unix_now();
    let mut out = Vec::with_capacity(rows.len());
    for (row, file) in rows.iter().zip(ids) {
        let Some(file) = files.get(&file) else { continue };
        let id = sql::id(row, "id")?;
        let order_id = sql::id(row, "order_id")?;
        let covered = match paid.get(&order_id) {
            Some(covered) => *covered,
            None => {
                let covered = match ports.order.state(tx, order_id).await {
                    Ok(state) => state.status == "placed" && state.funds_held,
                    Err(err) if err.code == "not_found" => false,
                    Err(err) => return Err(err),
                };
                paid.insert(order_id, covered);
                covered
            }
        };
        let issued: i64 = row.try_get("", "issued").map_err(sql::db_err)?;
        let expires = sql::opt_int(row, "authorized_days")?.map(|days| issued + i64::from(days) * 86_400);
        let quantity = i64::from(sql::int(row, "quantity")?);
        let limit = sql::opt_int(row, "authorized_clicks")?.map(|c| i64::from(c) * quantity);
        let access_counter = sql::int(row, "access_counter")?;
        let expired = expires.is_some_and(|at| now >= at);
        let access_limit_exceeded = limit.is_some_and(|limit| i64::from(access_counter) >= limit);
        out.push(DigitalLink {
            id,
            order_id,
            line_item_id: sql::id(row, "line_item_id")?,
            digital_asset_id: sql::id(row, "digital_asset_id")?,
            file: file.clone(),
            access_counter,
            authorized_clicks: limit,
            expires_at: expires.map(rfc3339),
            expired,
            access_limit_exceeded,
            authorizable: covered && !expired && !access_limit_exceeded,
            token: token(&key, tx.store_id(), id, &sql::text(row, "token_nonce")?),
            issued_at: sql::text(row, "issued_at")?,
            created_at: sql::text(row, "created_at")?,
            updated_at: sql::text(row, "updated_at")?,
        });
    }
    Ok(out)
}

/// Links of one order, or the store's latest links without one.
pub async fn digital_links(tx: &Tx, ports: &Ports, order: Option<Uuid>) -> Result<Vec<DigitalLink>> {
    let rows = match order {
        Some(order) => all(tx, &link_select(tx, "l.order_id = $2"), vec![order.into()]).await?,
        None => all(tx, &format!("{} LIMIT 100", link_select(tx, "1 = 1")), vec![]).await?,
    };
    links(tx, ports, rows).await
}

pub async fn customer_digital_links(tx: &Tx, ports: &Ports, customer: Uuid) -> Result<Vec<DigitalLink>> {
    let filter = "l.order_id IN (SELECT o.id FROM orders o WHERE o.store_id = $1 AND o.customer_id = $2 AND o.status = 'placed')";
    let rows = all(tx, &link_select(tx, filter), vec![customer.into()]).await?;
    links(tx, ports, rows).await
}

async fn link(tx: &Tx, ports: &Ports, id: Uuid) -> Result<Option<DigitalLink>> {
    let rows = all(tx, &link_select(tx, "l.id = $2"), vec![id.into()]).await?;
    Ok(links(tx, ports, rows).await?.pop())
}

/// Lock the link's order and then the link.
async fn lock_link(tx: &mut Tx, ports: &Ports, id: Uuid) -> Result<Option<DigitalLink>> {
    if tx.dialect() == Dialect::Sqlite {
        exec(tx, "UPDATE digital_links SET updated_at = updated_at WHERE store_id = $1 AND id = $2", vec![id.into()]).await?;
    }
    let Some(row) = one(tx, "SELECT order_id FROM digital_links WHERE store_id = $1 AND id = $2", vec![id.into()]).await? else {
        return Ok(None);
    };
    ports.order.lock(tx, sql::id(&row, "order_id")?).await?;
    if tx.dialect() == Dialect::Postgres {
        one(tx, "SELECT id FROM digital_links WHERE store_id = $1 AND id = $2 FOR UPDATE", vec![id.into()]).await?;
    }
    link(tx, ports, id).await
}

pub async fn reset_digital_link(tx: &mut Tx, ports: &Ports, id: Uuid) -> Result<DigitalLink> {
    lock_link(tx, ports, id).await?.ok_or_else(|| missing("digital link"))?;
    exec(
        tx,
        "UPDATE digital_links SET access_counter = 0, issued_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2",
        vec![id.into()],
    )
    .await?;
    link(tx, ports, id).await?.ok_or_else(|| missing("digital link"))
}

fn token_id(raw: &str) -> Result<Uuid> {
    let (id, _) = raw.split_once('.').ok_or_else(refused)?;
    Uuid::try_parse(id).ok().filter(|u| u.simple().to_string() == id).ok_or_else(refused)
}

fn usable(found: Option<DigitalLink>, raw: &str) -> Result<DigitalLink> {
    found
        .filter(|l| same(&l.token, raw) && l.authorizable)
        .ok_or_else(refused)
}

/// Check a download token without using a download.
pub async fn check_download(tx: &Tx, ports: &Ports, raw: &str) -> Result<()> {
    let id = token_id(raw)?;
    usable(link(tx, ports, id).await?, raw).map(|_| ())
}

/// Use one download of `raw` and return the file it opens.
pub async fn use_download(tx: &mut Tx, ports: &Ports, raw: &str) -> Result<Uuid> {
    let id = token_id(raw)?;
    if tx.dialect() == Dialect::Sqlite {
        exec(tx, "UPDATE digital_links SET updated_at = updated_at WHERE store_id = $1 AND id = $2", vec![id.into()]).await?;
    }
    // Refuse a forged token before locking the order.
    usable(link(tx, ports, id).await?, raw)?;
    let found = usable(lock_link(tx, ports, id).await?, raw)?;
    exec(
        tx,
        "UPDATE digital_links SET access_counter = access_counter + 1, updated_at = now() WHERE store_id = $1 AND id = $2",
        vec![id.into()],
    )
    .await?;
    Ok(found.file.id)
}

pub(crate) async fn auto_fulfill(f: &Fulfillment, tenant: &TenantContext, ports: &Ports, order: Uuid) -> Result<()> {
    let tx = f.db.begin_read(tenant).await.map_err(sql::db_err)?;
    let pending = one(
        &tx,
        "SELECT id FROM fulfillments WHERE store_id = $1 AND order_id = $2 \
         AND fulfillment_type = 'digital' AND status = 'unfulfilled' LIMIT 1",
        vec![order.into()],
    )
    .await?
    .is_some();
    tx.commit().await.map_err(sql::db_err)?;
    if !pending {
        return Ok(());
    }
    let mut tx = f.db.begin(tenant).await.map_err(sql::db_err)?;
    let state = ports.order.lock(&mut tx, order).await?;
    if state.status != "placed" || !state.funds_held {
        return Ok(());
    }
    for found in order_fulfillments(&tx, order).await? {
        if found.fulfillment_type == "digital" && found.status == "unfulfilled" {
            fulfill(&mut tx, ports, order, found.id, FulfillInput::default()).await?;
        }
    }
    tx.commit().await.map_err(sql::db_err)
}

async fn storefront(tx: &Tx) -> Result<Option<String>> {
    let web = |raw: &str| {
        let raw = raw.trim().trim_end_matches('/');
        (raw.starts_with("https://") || raw.starts_with("http://")).then(|| raw.to_string())
    };
    if let Some(row) = one(tx, "SELECT settings::text AS settings FROM stores WHERE id = $1 AND deleted_at IS NULL", vec![]).await?
        && let Some(url) = sql::json(&row, "settings")?["storefront_url"].as_str().and_then(web)
    {
        return Ok(Some(url));
    }
    for row in all(tx, "SELECT origin FROM allowed_origins WHERE store_id = $1 ORDER BY id", vec![]).await? {
        if let Some(url) = web(&sql::text(&row, "origin")?) {
            return Ok(Some(url));
        }
    }
    Ok(None)
}

pub(crate) async fn send_links(f: &Fulfillment, tenant: &TenantContext, ports: &Ports, fulfillment: Uuid) -> Result<()> {
    let dedupe = format!("order.digital_links:{fulfillment}");
    let tx = f.db.begin_read(tenant).await.map_err(sql::db_err)?;
    let Some(row) = one(
        &tx,
        "SELECT order_id FROM fulfillments WHERE store_id = $1 AND id = $2 AND fulfillment_type = 'digital' \
         AND status IN ('fulfilled', 'delivered') AND order_id IS NOT NULL",
        vec![fulfillment.into()],
    )
    .await?
    else {
        return Ok(());
    };
    let order = sql::id(&row, "order_id")?;
    if ports.email.settled(&tx, &dedupe).await? {
        return Ok(());
    }
    let filter = "l.line_item_id IN (SELECT i.line_item_id FROM fulfillment_items i WHERE i.store_id = $1 AND i.fulfillment_id = $2)";
    let rows = all(&tx, &link_select(&tx, filter), vec![fulfillment.into()]).await?;
    let found: Vec<_> = links(&tx, ports, rows).await?.into_iter().filter(|l| l.authorizable).collect();
    if found.is_empty() {
        return Ok(());
    }
    let Some(base) = storefront(&tx).await? else {
        tracing::warn!(store_id = %tenant.store_id(), %order, "no storefront_url for download links");
        return Ok(());
    };
    tx.commit().await.map_err(sql::db_err)?;
    let list: Vec<_> = found
        .iter()
        .map(|l| json!({ "name": l.file.filename, "url": format!("{base}/downloads/{}", l.token) }))
        .collect();
    let mut secrets = serde_json::Map::new();
    secrets.insert("links".into(), list.into());
    ports
        .email
        .send(
            tenant,
            EmailRequest {
                key: "order.digital_links".into(),
                subject_type: "order",
                subject_id: order,
                dedupe_key: dedupe,
                secrets,
                ..Default::default()
            },
        )
        .await?;
    Ok(())
}

pub(crate) async fn profile_kinds(tx: &Tx, ids: &[Uuid]) -> Result<HashMap<Uuid, String>> {
    Ok(config::read_profiles(tx)
        .await?
        .into_iter()
        .filter(|p| ids.contains(&p.id))
        .map(|p| (p.id, p.kind))
        .collect())
}
