use crate::dialect::Dialect;
use crate::schema::{bool_ty, dialect_of, exec};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let (uuid, no) = match d {
            Dialect::Postgres => ("uuid", "FALSE"),
            Dialect::Sqlite => ("BLOB", "0"),
        };
        let flag = bool_ty(d);
        // Set when applied stored value shrank without the shopper asking.
        exec(manager, &format!("ALTER TABLE carts ADD COLUMN stored_value_lost {flag} NOT NULL DEFAULT {no}")).await?;
        // The customer who opened a session that spends their stored value.
        exec(manager, &format!("ALTER TABLE payment_sessions ADD COLUMN stored_value_owner_id {uuid}")).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "ALTER TABLE payment_sessions DROP COLUMN stored_value_owner_id").await?;
        exec(manager, "ALTER TABLE carts DROP COLUMN stored_value_lost").await
    }
}
