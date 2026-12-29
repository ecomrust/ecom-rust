use crate::schema::exec;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for sql in [
            "ALTER TABLE webhook_deliveries ADD COLUMN parked INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE webhook_deliveries ADD COLUMN recoveries INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE email_deliveries ADD COLUMN recoveries INTEGER NOT NULL DEFAULT 0",
            "CREATE INDEX webhook_deliveries_parked_idx ON webhook_deliveries (store_id, webhook_endpoint_id, id) WHERE parked = 1",
        ] {
            exec(manager, sql).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for sql in [
            "DROP INDEX IF EXISTS webhook_deliveries_parked_idx",
            "ALTER TABLE webhook_deliveries DROP COLUMN parked",
            "ALTER TABLE webhook_deliveries DROP COLUMN recoveries",
            "ALTER TABLE email_deliveries DROP COLUMN recoveries",
        ] {
            exec(manager, sql).await?;
        }
        Ok(())
    }
}
