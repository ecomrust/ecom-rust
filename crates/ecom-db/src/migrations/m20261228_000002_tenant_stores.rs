use crate::dialect::Dialect;
use crate::rls::{create_current_store_fn_sql, grant_current_store_fn_sql};
use crate::schema::{
    bool_ty, dialect_of, exec, status, stores_table, tenant_table, tenant_unique, TenantOpts,
};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        if d == Dialect::Postgres {
            exec(manager, create_current_store_fn_sql()).await?;
            exec(manager, grant_current_store_fn_sql()).await?;
        }
        stores_table(manager).await?;
        let bool_ty = bool_ty(d);
        let (bool_true, bool_false) = match d {
            Dialect::Postgres => ("TRUE", "FALSE"),
            Dialect::Sqlite => ("1", "0"),
        };
        let json = match d {
            Dialect::Postgres => "jsonb",
            Dialect::Sqlite => "TEXT",
        };
        tenant_table(
            manager,
            "channels",
            TenantOpts {
                deleted_at: true,
                metadata: true,
            },
            &format!(
                "name TEXT NOT NULL, \
                 code TEXT NOT NULL, \
                 kind TEXT NOT NULL DEFAULT 'retail' CHECK (kind IN ('retail', 'trade')), \
                 active {bool_ty} NOT NULL DEFAULT {bool_true}, \
                 is_default {bool_ty} NOT NULL DEFAULT {bool_false}, \
                 settings {json} NOT NULL DEFAULT '{{}}'"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "channels",
            "channels_store_code_live",
            "store_id, code",
            Some("deleted_at IS NULL"),
        )
        .await?;
        tenant_unique(
            manager,
            "channels",
            "channels_store_default_live",
            "store_id",
            Some("is_default AND deleted_at IS NULL"),
        )
        .await?;
        status(manager, "channels", "kind", &["retail", "trade"]).await?;

        let currency = match d {
            Dialect::Postgres => "char(3)",
            Dialect::Sqlite => "TEXT CHECK (length(currency) = 3)",
        };
        tenant_table(
            manager,
            "markets",
            TenantOpts {
                deleted_at: true,
                metadata: false,
            },
            &format!(
                "name TEXT NOT NULL, \
                 currency {currency} NOT NULL, \
                 default_locale TEXT NOT NULL, \
                 default_country_code TEXT NOT NULL, \
                 tax_inclusive {bool_ty} NOT NULL DEFAULT {bool_false}, \
                 is_default {bool_ty} NOT NULL DEFAULT {bool_false}, \
                 position INTEGER NOT NULL DEFAULT 0"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "markets",
            "markets_store_name_live",
            "store_id, lower(name)",
            Some("deleted_at IS NULL"),
        )
        .await?;
        tenant_unique(
            manager,
            "markets",
            "markets_store_default_live",
            "store_id",
            Some("is_default AND deleted_at IS NULL"),
        )
        .await?;
        Ok(())
    }
}
