use crate::schema::{dialect_of, exec};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let _ = dialect_of(manager);
        exec(
            manager,
            "ALTER TABLE markets ADD COLUMN return_window_days INTEGER DEFAULT 30",
        )
        .await
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
