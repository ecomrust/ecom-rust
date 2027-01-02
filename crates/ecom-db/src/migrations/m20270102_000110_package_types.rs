use crate::dialect::Dialect;
use crate::schema::{TenantOpts, dialect_of, exec, tenant_fk, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let (flag, no, measure) = match d {
            Dialect::Postgres => ("boolean", "FALSE", "numeric(12,3)"),
            Dialect::Sqlite => ("INTEGER", "0", "NUMERIC"),
        };
        let seller = match d {
            Dialect::Postgres => "uuid".to_string(),
            Dialect::Sqlite => {
                "BLOB CHECK (seller_id IS NULL OR length(seller_id) = 16)".to_string()
            }
        };
        tenant_table(
            manager,
            "package_types",
            TenantOpts {
                deleted_at: false,
                metadata: true,
            },
            &format!(
                "seller_id {seller}, \
                 name TEXT NOT NULL, \
                 kind TEXT NOT NULL, \
                 length {measure}, \
                 width {measure}, \
                 height {measure}, \
                 dimensions_unit TEXT, \
                 weight {measure}, \
                 max_weight {measure}, \
                 weight_unit TEXT, \
                 is_default {flag} NOT NULL DEFAULT {no}"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "package_types",
            "package_types_store_name",
            "store_id, lower(name)",
            Some("seller_id IS NULL"),
        )
        .await?;
        tenant_unique(
            manager,
            "package_types",
            "package_types_seller_name",
            "store_id, seller_id, lower(name)",
            Some("seller_id IS NOT NULL"),
        )
        .await?;
        tenant_unique(
            manager,
            "package_types",
            "package_types_store_default",
            "store_id",
            Some("is_default AND seller_id IS NULL"),
        )
        .await?;
        tenant_unique(
            manager,
            "package_types",
            "package_types_seller_default",
            "store_id, seller_id",
            Some("is_default AND seller_id IS NOT NULL"),
        )
        .await?;
        tenant_fk(manager, "package_types", "seller_id", "sellers").await?;
        let bytes = match d {
            Dialect::Postgres => "bytea",
            Dialect::Sqlite => "BLOB",
        };
        exec(
            manager,
            &format!("ALTER TABLE invitations ADD COLUMN token_ciphertext {bytes}"),
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS package_types").await
    }
}
