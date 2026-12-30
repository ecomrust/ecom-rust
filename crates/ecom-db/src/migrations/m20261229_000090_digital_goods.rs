use crate::dialect::Dialect;
use crate::schema::{TenantOpts, dialect_of, exec, tenant_fk, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let (uuid, ts) = match dialect_of(manager) {
            Dialect::Postgres => ("uuid", "timestamptz"),
            Dialect::Sqlite => ("BLOB", "TEXT"),
        };
        let opts = TenantOpts { deleted_at: false, metadata: false };
        exec(manager, &format!("ALTER TABLE products ADD COLUMN delivery_profile_id {uuid}")).await?;
        tenant_fk(manager, "products", "delivery_profile_id", "delivery_profiles").await?;

        tenant_table(
            manager,
            "digital_assets",
            opts,
            &format!(
                "variant_id {uuid} NOT NULL, \
                 file_id {uuid} NOT NULL, \
                 authorized_clicks INTEGER CHECK (authorized_clicks > 0), \
                 authorized_days INTEGER CHECK (authorized_days > 0)"
            ),
        )
        .await?;
        tenant_fk(manager, "digital_assets", "variant_id", "variants").await?;
        tenant_fk(manager, "digital_assets", "file_id", "files").await?;

        tenant_table(
            manager,
            "digital_links",
            opts,
            &format!(
                "digital_asset_id {uuid} NOT NULL, \
                 order_id {uuid} NOT NULL, \
                 line_item_id {uuid} NOT NULL, \
                 quantity INTEGER NOT NULL DEFAULT 1 CHECK (quantity > 0), \
                 token_nonce TEXT NOT NULL, \
                 access_counter INTEGER NOT NULL DEFAULT 0 CHECK (access_counter >= 0), \
                 issued_at {ts} NOT NULL"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "digital_links",
            "digital_links_line_asset",
            "store_id, line_item_id, digital_asset_id",
            None,
        )
        .await?;
        tenant_fk(manager, "digital_links", "digital_asset_id", "digital_assets").await?;
        tenant_fk(manager, "digital_links", "order_id", "orders").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS digital_links").await?;
        exec(manager, "DROP TABLE IF EXISTS digital_assets").await?;
        exec(manager, "DROP INDEX products_delivery_profile_id_idx").await?;
        exec(manager, "ALTER TABLE products DROP COLUMN delivery_profile_id").await
    }
}
