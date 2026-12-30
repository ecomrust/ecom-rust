use crate::schema::exec;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(
            manager,
            "ALTER TABLE delivery_rates ADD COLUMN fulfillment_type TEXT NOT NULL DEFAULT 'shipping' \
             CHECK (fulfillment_type IN ('shipping', 'digital', 'pickup'))",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(
            manager,
            "ALTER TABLE delivery_rates DROP COLUMN fulfillment_type",
        )
        .await
    }
}
