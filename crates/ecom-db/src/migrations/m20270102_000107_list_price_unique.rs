use crate::dialect::Dialect;
use crate::schema::{dialect_of, exec, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let now = match dialect_of(manager) {
            Dialect::Postgres => "now()",
            Dialect::Sqlite => "datetime('now')",
        };
        exec(
            manager,
            &format!(
                "UPDATE prices SET deleted_at = {now}, updated_at = {now} \
                 WHERE price_list_id IS NOT NULL AND deleted_at IS NULL \
                   AND EXISTS (\
                     SELECT 1 FROM prices AS kept \
                     WHERE kept.store_id = prices.store_id \
                       AND kept.price_list_id = prices.price_list_id \
                       AND kept.variant_id = prices.variant_id \
                       AND kept.currency = prices.currency \
                       AND kept.min_quantity = prices.min_quantity \
                       AND kept.deleted_at IS NULL \
                       AND (kept.updated_at > prices.updated_at \
                         OR (kept.updated_at = prices.updated_at AND kept.id > prices.id))\
                   )"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "prices",
            "prices_store_list_variant_currency_qty",
            "store_id, price_list_id, variant_id, currency, min_quantity",
            Some("price_list_id IS NOT NULL AND deleted_at IS NULL"),
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(
            manager,
            "DROP INDEX IF EXISTS prices_store_list_variant_currency_qty",
        )
        .await
    }
}
