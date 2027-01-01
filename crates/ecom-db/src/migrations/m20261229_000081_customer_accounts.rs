use crate::dialect::Dialect;
use crate::schema::{dialect_of, exec, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const COLUMNS: [&str; 3] = ["default_billing_address_id", "default_shipping_address_id", "last_order_completed_at"];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let (uuid, ts) = match dialect_of(manager) {
            Dialect::Postgres => ("uuid", "timestamptz"),
            Dialect::Sqlite => ("BLOB", "TEXT"),
        };
        for (col, ty) in COLUMNS.iter().zip([uuid, uuid, ts]) {
            exec(manager, &format!("ALTER TABLE customers ADD COLUMN {col} {ty}")).await?;
        }
        tenant_unique(
            manager,
            "addresses",
            "addresses_customer_label",
            "store_id, customer_id, lower(label)",
            Some("deleted_at IS NULL AND label IS NOT NULL AND customer_id IS NOT NULL"),
        )
        .await?;
        exec(manager, "CREATE INDEX orders_customer_idx ON orders (store_id, customer_id, id)").await?;
        exec(manager, "CREATE INDEX carts_customer_idx ON carts (store_id, customer_id)").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for index in ["carts_customer_idx", "orders_customer_idx", "addresses_customer_label"] {
            exec(manager, &format!("DROP INDEX IF EXISTS {index}")).await?;
        }
        for col in COLUMNS {
            exec(manager, &format!("ALTER TABLE customers DROP COLUMN {col}")).await?;
        }
        Ok(())
    }
}
