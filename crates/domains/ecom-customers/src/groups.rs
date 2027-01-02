//! Customer groups and membership.

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use serde::Serialize;
use uuid::Uuid;

use crate::sql::{Res, all, args, begin_write, exec, get, id, one};

#[derive(Clone, Debug, Serialize)]
pub struct CustomerGroup {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub customers_count: i32,
}

fn missing() -> WorkflowError {
    WorkflowError::new("not_found", "customer group was not found")
}

fn name_of(raw: &str) -> Res<String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 255 {
        return Err(WorkflowError::invalid("name", "is invalid"));
    }
    Ok(name.to_string())
}

fn read_group(tx: &Tx, row: &sea_orm::QueryResult) -> Res<CustomerGroup> {
    Ok(CustomerGroup {
        id: id(tx, row, "id")?,
        name: get(row, "name")?,
        description: get(row, "description")?,
        customers_count: int_col(row, "customers_count")?,
    })
}

fn int_col(row: &sea_orm::QueryResult, col: &str) -> Res<i32> {
    row.try_get::<i32>("", col)
        .or_else(|_| row.try_get::<i64>("", col).map(|n| n as i32))
        .map_err(crate::sql::internal)
}

async fn name_taken(tx: &Tx, name: &str, except: Option<Uuid>) -> Res<bool> {
    let row = match except {
        Some(id) => {
            one(
                tx,
                "SELECT id FROM customer_groups WHERE store_id = $1 AND lower(name) = lower($2) AND deleted_at IS NULL AND id <> $3",
                args![name, id],
            )
            .await?
        }
        None => {
            one(
                tx,
                "SELECT id FROM customer_groups WHERE store_id = $1 AND lower(name) = lower($2) AND deleted_at IS NULL",
                args![name],
            )
            .await?
        }
    };
    Ok(row.is_some())
}

async fn load(tx: &Tx, group: Uuid) -> Res<CustomerGroup> {
    let row = one(
        tx,
        "SELECT id, name, description, customers_count FROM customer_groups \
         WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![group],
    )
    .await?
    .ok_or_else(missing)?;
    read_group(tx, &row)
}

pub async fn list(tx: &Tx) -> Res<Vec<CustomerGroup>> {
    let rows = all(
        tx,
        "SELECT id, name, description, customers_count FROM customer_groups \
         WHERE store_id = $1 AND deleted_at IS NULL ORDER BY name, id",
        vec![],
    )
    .await?;
    rows.iter().map(|row| read_group(tx, row)).collect()
}

pub async fn show(tx: &Tx, group: Uuid) -> Res<CustomerGroup> {
    load(tx, group).await
}

pub async fn member_ids(tx: &Tx, group: Uuid) -> Res<Vec<Uuid>> {
    load(tx, group).await?;
    let rows = all(
        tx,
        "SELECT customer_id FROM customer_group_members WHERE store_id = $1 AND customer_group_id = $2 ORDER BY customer_id",
        args![group],
    )
    .await?;
    rows.iter().map(|row| id(tx, row, "customer_id")).collect()
}

pub async fn create(
    tx: &mut Tx,
    name: &str,
    description: Option<String>,
    customer_ids: &[Uuid],
) -> Res<CustomerGroup> {
    begin_write(tx, "customer_groups").await?;
    let name = name_of(name)?;
    if name_taken(tx, &name, None).await? {
        return Err(WorkflowError::invalid("name", "is already used"));
    }
    let group = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO customer_groups (id, store_id, name, description, customers_count, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, 0, now(), now())",
        args![group, name, description],
    )
    .await?;
    add_members(tx, group, customer_ids).await?;
    load(tx, group).await
}

pub async fn update(
    tx: &mut Tx,
    group: Uuid,
    name: Option<&str>,
    description: Option<Option<String>>,
) -> Res<CustomerGroup> {
    begin_write(tx, "customer_groups").await?;
    let current = load(tx, group).await?;
    let name = match name {
        Some(raw) => name_of(raw)?,
        None => current.name,
    };
    if name_taken(tx, &name, Some(group)).await? {
        return Err(WorkflowError::invalid("name", "is already used"));
    }
    let description = description.unwrap_or(current.description);
    exec(
        tx,
        "UPDATE customer_groups SET name = $3, description = $4, updated_at = now() \
         WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![group, name, description],
    )
    .await?;
    load(tx, group).await
}

async fn refresh_count(tx: &Tx, group: Uuid) -> Res<()> {
    let row = one(
        tx,
        "SELECT CAST(count(*) AS BIGINT) AS n FROM customer_group_members WHERE store_id = $1 AND customer_group_id = $2",
        args![group],
    )
    .await?
    .ok_or_else(|| crate::sql::internal("customer group count missing"))?;
    let count = row
        .try_get::<i64>("", "n")
        .or_else(|_| row.try_get::<i32>("", "n").map(i64::from))
        .map_err(crate::sql::internal)? as i32;
    exec(
        tx,
        "UPDATE customer_groups SET customers_count = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![group, count],
    )
    .await?;
    Ok(())
}

pub async fn add_members(tx: &mut Tx, group: Uuid, customer_ids: &[Uuid]) -> Res<u32> {
    begin_write(tx, "customer_groups").await?;
    load(tx, group).await?;
    let mut added = 0;
    for customer in customer_ids {
        let found = one(
            tx,
            "SELECT id FROM customers WHERE store_id = $1 AND id = $2",
            args![*customer],
        )
        .await?;
        if found.is_none() {
            return Err(WorkflowError::invalid("customer_ids", "is not a customer"));
        }
        let exists = one(
            tx,
            "SELECT id FROM customer_group_members WHERE store_id = $1 AND customer_group_id = $2 AND customer_id = $3",
            args![group, *customer],
        )
        .await?;
        if exists.is_some() {
            continue;
        }
        exec(
            tx,
            "INSERT INTO customer_group_members (id, store_id, customer_group_id, customer_id, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, now(), now())",
            args![Uuid::now_v7(), group, *customer],
        )
        .await?;
        added += 1;
    }
    refresh_count(tx, group).await?;
    Ok(added)
}

pub async fn remove_members(tx: &mut Tx, group: Uuid, customer_ids: &[Uuid]) -> Res<u32> {
    begin_write(tx, "customer_groups").await?;
    load(tx, group).await?;
    let mut removed = 0;
    for customer in customer_ids {
        removed += exec(
            tx,
            "DELETE FROM customer_group_members WHERE store_id = $1 AND customer_group_id = $2 AND customer_id = $3",
            args![group, *customer],
        )
        .await? as u32;
    }
    refresh_count(tx, group).await?;
    Ok(removed)
}

pub async fn bulk_add(tx: &mut Tx, customer_ids: &[Uuid], group_ids: &[Uuid]) -> Res<u32> {
    let mut added = 0;
    for group in group_ids {
        added += add_members(tx, *group, customer_ids).await?;
    }
    Ok(added)
}

pub async fn bulk_remove(tx: &mut Tx, customer_ids: &[Uuid], group_ids: &[Uuid]) -> Res<u32> {
    let mut removed = 0;
    for group in group_ids {
        removed += remove_members(tx, *group, customer_ids).await?;
    }
    Ok(removed)
}

pub async fn delete(tx: &mut Tx, group: Uuid) -> Res<()> {
    begin_write(tx, "customer_groups").await?;
    load(tx, group).await?;
    exec(
        tx,
        "DELETE FROM customer_group_members WHERE store_id = $1 AND customer_group_id = $2",
        args![group],
    )
    .await?;
    exec(
        tx,
        "DELETE FROM catalog_assignments WHERE store_id = $1 AND customer_group_id = $2",
        args![group],
    )
    .await?;
    exec(
        tx,
        "DELETE FROM channel_customer_groups WHERE store_id = $1 AND customer_group_id = $2",
        args![group],
    )
    .await?;
    exec(
        tx,
        "UPDATE customer_groups SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![group],
    )
    .await?;
    Ok(())
}
