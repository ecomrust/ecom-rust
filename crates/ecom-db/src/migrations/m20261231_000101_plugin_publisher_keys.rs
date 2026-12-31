use crate::dialect::Dialect;
use crate::schema::{dialect_of, exec};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        match dialect_of(manager) {
            Dialect::Postgres => create_postgres(manager).await,
            Dialect::Sqlite => create_sqlite(manager).await,
        }
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS plugin_publisher_keys").await
    }
}

async fn create_postgres(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    exec(
        manager,
        "CREATE TABLE plugin_publisher_keys (\
            id uuid PRIMARY KEY, \
            publisher text NOT NULL, \
            key_id text NOT NULL, \
            public_key bytea NOT NULL, \
            status text NOT NULL DEFAULT 'active' \
                CHECK (status IN ('active', 'revoked')), \
            expires_at timestamptz, \
            added_by text NOT NULL, \
            created_at timestamptz NOT NULL, \
            updated_at timestamptz NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_publisher_keys_key_id ON plugin_publisher_keys (key_id)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX plugin_publisher_keys_publisher ON plugin_publisher_keys (publisher)",
    )
    .await
}

async fn create_sqlite(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    exec(
        manager,
        "CREATE TABLE plugin_publisher_keys (\
            id BLOB PRIMARY KEY CHECK (length(id) = 16), \
            publisher TEXT NOT NULL, \
            key_id TEXT NOT NULL, \
            public_key BLOB NOT NULL, \
            status TEXT NOT NULL DEFAULT 'active' \
                CHECK (status IN ('active', 'revoked')), \
            expires_at TEXT, \
            added_by TEXT NOT NULL, \
            created_at TEXT NOT NULL, \
            updated_at TEXT NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_publisher_keys_key_id ON plugin_publisher_keys (key_id)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX plugin_publisher_keys_publisher ON plugin_publisher_keys (publisher)",
    )
    .await
}
