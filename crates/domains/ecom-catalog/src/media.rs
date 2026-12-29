//! Product media placements. Originals are served as uploaded.

use std::collections::HashMap;

use ecom_kernel::Tx;
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::WorkflowError;
use sea_orm::QueryResult;
use uuid::Uuid;

use crate::sql::{all, args, exec, in_list, one, uid};
use crate::{db_err, emit, lock_product, require_product, touch_product};

#[derive(Clone, Debug)]
pub struct MediaView {
    pub id: Uuid,
    pub product_id: Uuid,
    pub file_id: Uuid,
    pub alt: Option<String>,
    pub position: i32,
    pub storage_key: String,
}

#[derive(Clone, Debug, Default)]
pub struct UpdateMedia {
    /// `Some(None)` clears the alt text.
    pub alt: Option<Option<String>>,
    pub position: Option<i32>,
}

const COLUMNS: &str = "id, product_id, file_id, alt, position";

fn not_found() -> WorkflowError {
    WorkflowError::new("not_found", "media was not found")
}

async fn views(tx: &Tx, ports: &Ports, rows: &[QueryResult]) -> Result<Vec<MediaView>, WorkflowError> {
    let files = rows.iter().map(|row| uid(tx, row, "file_id")).collect::<Result<Vec<_>, _>>()?;
    let found = ports.file.get_many(tx, &files).await?;
    let mut out = Vec::with_capacity(rows.len());
    for (row, file_id) in rows.iter().zip(files) {
        let Some(file) = found.get(&file_id) else {
            continue;
        };
        out.push(MediaView {
            id: uid(tx, row, "id")?,
            product_id: uid(tx, row, "product_id")?,
            file_id,
            alt: row.try_get("", "alt").map_err(db_err)?,
            position: row.try_get("", "position").map_err(db_err)?,
            storage_key: file.storage_key.clone(),
        });
    }
    Ok(out)
}

pub(crate) async fn media_of(
    tx: &Tx,
    ports: &Ports,
    products: &[Uuid],
) -> Result<HashMap<Uuid, Vec<MediaView>>, WorkflowError> {
    let mut out: HashMap<Uuid, Vec<MediaView>> = HashMap::new();
    for chunk in products.chunks(500) {
        let (list, binds) = in_list(2, chunk);
        let rows = all(
            tx,
            &format!(
                "SELECT {COLUMNS} FROM media_items WHERE store_id = $1 AND product_id IN ({list}) \
                 AND file_id IS NOT NULL ORDER BY position, id"
            ),
            binds,
        )
        .await?;
        if rows.is_empty() {
            continue;
        }
        for view in views(tx, ports, &rows).await? {
            out.entry(view.product_id).or_default().push(view);
        }
    }
    Ok(out)
}

pub async fn list_media(tx: &Tx, ports: &Ports, product_id: Uuid) -> Result<Vec<MediaView>, WorkflowError> {
    require_product(tx, product_id).await?;
    Ok(media_of(tx, ports, &[product_id]).await?.remove(&product_id).unwrap_or_default())
}

pub async fn media_for_file(tx: &Tx, ports: &Ports, media_id: Uuid) -> Result<MediaView, WorkflowError> {
    let row = one(
        tx,
        &format!("SELECT {COLUMNS} FROM media_items WHERE store_id = $1 AND id = $2 AND product_id IS NOT NULL AND file_id IS NOT NULL"),
        args![media_id],
    )
    .await?
    .ok_or_else(not_found)?;
    views(tx, ports, &[row]).await?.pop().ok_or_else(not_found)
}

pub async fn attach_media(
    tx: &mut Tx,
    ports: &Ports,
    product_id: Uuid,
    file_id: Uuid,
    alt: Option<String>,
) -> Result<MediaView, WorkflowError> {
    lock_product(tx, product_id).await?;
    let file = ports.file.claim(tx, file_id).await?;
    let last = one(
        tx,
        "SELECT COALESCE(MAX(position), -1)::bigint AS last FROM media_items WHERE store_id = $1 AND product_id = $2",
        args![product_id],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("internal_error", "media position missing"))?;
    let last: i64 = last.try_get("", "last").map_err(db_err)?;
    let position = (last as i32).saturating_add(1);
    let id = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO media_items (id, store_id, owner_type, product_id, media_type, file_id, alt, position, metadata, created_at, updated_at) \
         VALUES ($2, $1, 'product', $3, 'image', $4, $5, $6, '{}', now(), now())",
        args![id, product_id, file_id, alt.clone(), position],
    )
    .await?;
    touch_product(tx, product_id).await?;
    // shortcut: originals ship this slice; renditions wait for catalog.render_media
    emit(tx, "media_item.created", serde_json::json!({"media_id": id, "product_id": product_id})).await?;
    Ok(MediaView { id, product_id, file_id, alt, position, storage_key: file.storage_key })
}

async fn require_media(tx: &Tx, product_id: Uuid, id: Uuid) -> Result<(), WorkflowError> {
    one(tx, "SELECT id FROM media_items WHERE store_id = $1 AND id = $2 AND product_id = $3", args![id, product_id])
        .await?
        .ok_or_else(not_found)?;
    Ok(())
}

pub async fn update_media(
    tx: &mut Tx,
    ports: &Ports,
    product_id: Uuid,
    id: Uuid,
    patch: UpdateMedia,
) -> Result<MediaView, WorkflowError> {
    lock_product(tx, product_id).await?;
    require_media(tx, product_id, id).await?;
    if patch.position.is_some_and(|p| p < 0) {
        return Err(WorkflowError::new("validation_error", "position cannot be negative"));
    }
    if let Some(alt) = patch.alt {
        exec(tx, "UPDATE media_items SET alt = $3, updated_at = now() WHERE store_id = $1 AND id = $2", args![id, alt]).await?;
    }
    if let Some(position) = patch.position {
        exec(
            tx,
            "UPDATE media_items SET position = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![id, position],
        )
        .await?;
    }
    touch_product(tx, product_id).await?;
    emit(tx, "media_item.updated", serde_json::json!({"media_id": id, "product_id": product_id})).await?;
    media_for_file(tx, ports, id).await
}

pub async fn destroy_media(tx: &mut Tx, product_id: Uuid, id: Uuid) -> Result<(), WorkflowError> {
    lock_product(tx, product_id).await?;
    require_media(tx, product_id, id).await?;
    exec(tx, "DELETE FROM variant_media_items WHERE store_id = $1 AND media_id = $2", args![id]).await?;
    exec(tx, "DELETE FROM media_items WHERE store_id = $1 AND id = $2", args![id]).await?;
    touch_product(tx, product_id).await?;
    emit(tx, "media_item.deleted", serde_json::json!({"media_id": id, "product_id": product_id})).await
}
