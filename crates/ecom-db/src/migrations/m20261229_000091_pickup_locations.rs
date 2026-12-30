use crate::dialect::Dialect;
use crate::schema::{TenantOpts, dialect_of, exec, tenant_fk, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let uuid = match dialect_of(manager) {
            Dialect::Postgres => "uuid",
            Dialect::Sqlite => "BLOB",
        };
        tenant_table(
            manager,
            "delivery_method_stock_locations",
            TenantOpts { deleted_at: false, metadata: false },
            &format!("delivery_method_id {uuid} NOT NULL, stock_location_id {uuid} NOT NULL"),
        )
        .await?;
        tenant_unique(
            manager,
            "delivery_method_stock_locations",
            "delivery_method_stock_locations_pair",
            "store_id, delivery_method_id, stock_location_id",
            None,
        )
        .await?;
        tenant_fk(manager, "delivery_method_stock_locations", "stock_location_id", "stock_locations").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS delivery_method_stock_locations").await
    }
}
