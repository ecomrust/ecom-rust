use crate::dialect::{Dialect, money_amount_column};
use crate::schema::{dialect_of, exec, tenant_fk, tenant_unique};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const PRODUCT_STATUSES: &str = "'draft', 'proposed', 'rejected', 'active', 'archived'";

const SELLER_LINKS: &[(&str, &str)] = &[
    ("products", "seller_id"),
    ("variants", "seller_id"),
    ("files", "seller_id"),
    ("addresses", "seller_id"),
    ("stock_locations", "seller_id"),
    ("orders", "seller_id"),
    ("line_items", "seller_id"),
    ("tax_identifiers", "seller_id"),
    ("invitations", "seller_id"),
    ("roles", "seller_id"),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_columns(manager).await?;
        widen_product_status(manager).await?;
        link_sellers(manager).await?;
        link_order_groups(manager).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let _ = manager;
        Ok(())
    }
}

async fn add_columns(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let d = dialect_of(manager);
    let uuid = match d {
        Dialect::Postgres => "uuid",
        Dialect::Sqlite => "BLOB",
    };
    let money = money_amount_column(d);
    exec(
        manager,
        &format!("ALTER TABLE roles ADD COLUMN seller_id {uuid}"),
    )
    .await?;
    for column in [
        "commission_amount_total",
        "commission_tax_total",
        "commission_total",
    ] {
        exec(
            manager,
            &format!("ALTER TABLE orders ADD COLUMN {column} {money} NOT NULL DEFAULT 0"),
        )
        .await?;
    }
    tenant_unique(
        manager,
        "roles",
        "roles_store_seller_name",
        "store_id, seller_id, lower(name)",
        Some("audience = 'seller' AND seller_id IS NOT NULL"),
    )
    .await
}

async fn widen_product_status(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    match dialect_of(manager) {
        Dialect::Postgres => {
            drop_postgres_status_checks(manager).await?;
            exec(
                manager,
                &format!(
                    "ALTER TABLE products ADD CONSTRAINT products_status_check \
                     CHECK (status IN ({PRODUCT_STATUSES}))"
                ),
            )
            .await
        }
        Dialect::Sqlite => {
            sqlite_rebuild(manager, "products", |sql| {
                let widened = sql.replace(
                    "CHECK (status IN ('draft', 'active', 'archived'))",
                    &format!("CHECK (status IN ({PRODUCT_STATUSES}))"),
                );
                if widened == sql {
                    return Err(DbErr::Custom(
                        "products status CHECK was not found for the SQLite rebuild".into(),
                    ));
                }
                Ok(widened)
            })
            .await
        }
    }
}

async fn drop_postgres_status_checks(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let rows = manager
        .get_connection()
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT c.conname AS name \
             FROM pg_constraint c \
             JOIN pg_class t ON t.oid = c.conrelid \
             WHERE t.relname = 'products' AND c.contype = 'c' \
               AND pg_get_constraintdef(c.oid) ILIKE '%status%'"
                .to_string(),
        ))
        .await?;
    for row in rows {
        let name: String = row.try_get("", "name")?;
        exec(
            manager,
            &format!("ALTER TABLE products DROP CONSTRAINT {name}"),
        )
        .await?;
    }
    Ok(())
}

async fn link_sellers(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    for (table, column) in SELLER_LINKS {
        add_tenant_fk(manager, table, column, "sellers").await?;
        tenant_fk(manager, table, column, "sellers").await?;
    }
    Ok(())
}

async fn link_order_groups(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    add_tenant_fk(manager, "orders", "order_group_id", "order_groups").await?;
    tenant_fk(manager, "orders", "order_group_id", "order_groups").await?;
    exec(
        manager,
        "CREATE INDEX orders_store_order_group_idx ON orders (store_id, order_group_id) WHERE order_group_id IS NOT NULL",
    )
    .await?;
    add_tenant_fk(manager, "payments", "order_group_id", "order_groups").await?;
    tenant_fk(manager, "payments", "order_group_id", "order_groups").await?;
    exec(
        manager,
        "CREATE INDEX payments_store_order_group_status_idx ON payments (store_id, order_group_id, status)",
    )
    .await
}

async fn add_tenant_fk(
    manager: &SchemaManager<'_>,
    table: &str,
    column: &str,
    target: &str,
) -> Result<(), DbErr> {
    match dialect_of(manager) {
        Dialect::Postgres => {
            exec(
                manager,
                &format!(
                    "ALTER TABLE {table} ADD CONSTRAINT {table}_{column}_fkey \
                     FOREIGN KEY (store_id, {column}) REFERENCES {target}(store_id, id)"
                ),
            )
            .await
        }
        Dialect::Sqlite => {
            let needle = format!("FOREIGN KEY (store_id, {column}) REFERENCES {target}");
            sqlite_rebuild(manager, table, |sql| {
                if sql.contains(&needle) {
                    return Ok(sql);
                }
                let marker = ", PRIMARY KEY (store_id, id)";
                if !sql.contains(marker) {
                    return Err(DbErr::Custom(format!(
                        "{table} SQLite rebuild could not find the primary key"
                    )));
                }
                Ok(sql.replacen(
                    marker,
                    &format!(
                        ", FOREIGN KEY (store_id, {column}) REFERENCES {target}(store_id, id){marker}"
                    ),
                    1,
                ))
            })
            .await
        }
    }
}

async fn sqlite_rebuild(
    manager: &SchemaManager<'_>,
    table: &str,
    rewrite: impl FnOnce(String) -> Result<String, DbErr>,
) -> Result<(), DbErr> {
    let conn = manager.get_connection();
    exec(manager, "PRAGMA foreign_keys = OFF").await?;
    let create = conn
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?",
            [table.into()],
        ))
        .await?
        .ok_or_else(|| DbErr::Custom(format!("{table} is missing")))?
        .try_get::<String>("", "sql")?;
    let indexes = conn
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "SELECT sql FROM sqlite_master WHERE type = 'index' AND tbl_name = ? AND sql IS NOT NULL",
            [table.into()],
        ))
        .await?;
    let tmp = format!("{table}__marketplace");
    let rewritten = rewrite(create)?;
    let quoted = format!("CREATE TABLE \"{table}\"");
    let bare = format!("CREATE TABLE {table}");
    let rewritten = if rewritten.contains(&quoted) {
        rewritten.replacen(&quoted, &format!("CREATE TABLE {tmp}"), 1)
    } else {
        rewritten.replacen(&bare, &format!("CREATE TABLE {tmp}"), 1)
    };
    if !rewritten.contains(&format!("CREATE TABLE {tmp}")) {
        return Err(DbErr::Custom(format!(
            "{table} SQLite rebuild did not rename the new table"
        )));
    }
    exec(manager, &rewritten).await?;
    exec(manager, &format!("INSERT INTO {tmp} SELECT * FROM {table}")).await?;
    exec(manager, &format!("DROP TABLE {table}")).await?;
    exec(manager, &format!("ALTER TABLE {tmp} RENAME TO {table}")).await?;
    for row in indexes {
        let sql: String = row.try_get("", "sql")?;
        exec(manager, &sql).await?;
    }
    exec(manager, "PRAGMA foreign_keys = ON").await?;
    Ok(())
}
