use crate::dialect::Dialect;
use crate::schema::{TenantOpts, dialect_of, exec, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        match dialect_of(manager) {
            Dialect::Postgres => create_overrides_postgres(manager).await?,
            Dialect::Sqlite => create_overrides_sqlite(manager).await?,
        }
        create_breakers(manager).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS plugin_circuit_breakers").await?;
        exec(manager, "DROP TABLE IF EXISTS plugin_policy_overrides").await
    }
}

async fn create_overrides_postgres(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    exec(
        manager,
        "CREATE TABLE plugin_policy_overrides (\
            plugin_id uuid NOT NULL REFERENCES plugin_installations(id), \
            point text NOT NULL, \
            policy text CHECK (policy IS NULL OR policy IN ('fail', 'skip', 'fallback', 'retry')), \
            fallback_ref text, \
            limits jsonb NOT NULL DEFAULT '{}', \
            PRIMARY KEY (plugin_id, point)\
        )",
    )
    .await
}

async fn create_overrides_sqlite(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    exec(
        manager,
        "CREATE TABLE plugin_policy_overrides (\
            plugin_id BLOB NOT NULL CHECK (length(plugin_id) = 16) REFERENCES plugin_installations(id), \
            point TEXT NOT NULL, \
            policy TEXT CHECK (policy IS NULL OR policy IN ('fail', 'skip', 'fallback', 'retry')), \
            fallback_ref TEXT, \
            limits TEXT NOT NULL DEFAULT '{}', \
            PRIMARY KEY (plugin_id, point)\
        )",
    )
    .await
}

async fn create_breakers(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let d = dialect_of(manager);
    let (uuid, ts) = match d {
        Dialect::Postgres => ("uuid", "timestamptz"),
        Dialect::Sqlite => ("BLOB", "TEXT"),
    };
    tenant_table(
        manager,
        "plugin_circuit_breakers",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "store_plugin_id {uuid} NOT NULL, \
             status TEXT NOT NULL DEFAULT 'closed' \
                CHECK (status IN ('closed', 'open', 'half_open')), \
             failure_count INTEGER NOT NULL DEFAULT 0, \
             opened_at {ts}, \
             retry_at {ts}, \
             open_count INTEGER NOT NULL DEFAULT 0, \
             last_error_code TEXT, \
             last_error TEXT, \
             plugin_version_id {uuid}, \
             FOREIGN KEY (store_id, store_plugin_id) REFERENCES store_plugins(store_id, id) ON DELETE CASCADE"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "plugin_circuit_breakers",
        "plugin_circuit_breakers_store_plugin",
        "store_id, store_plugin_id",
        None,
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX plugin_circuit_breakers_retry_idx ON plugin_circuit_breakers (status, retry_at)",
    )
    .await
}
