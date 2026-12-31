use crate::dialect::Dialect;
use crate::schema::{TenantOpts, bool_ty, dialect_of, exec, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        match dialect_of(manager) {
            Dialect::Postgres => create_postgres(manager).await?,
            Dialect::Sqlite => create_sqlite(manager).await?,
        }
        create_custom_fields(manager).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS custom_fields").await?;
        exec(manager, "DROP TABLE IF EXISTS custom_field_choices").await?;
        exec(manager, "DROP TABLE IF EXISTS custom_field_definitions").await?;
        exec(manager, "DROP TABLE IF EXISTS plugin_migrations").await
    }
}

async fn create_postgres(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    exec(
        manager,
        "CREATE TABLE plugin_migrations (\
            id uuid PRIMARY KEY, \
            plugin_id uuid NOT NULL REFERENCES plugin_installations(id), \
            plugin_version_id uuid NOT NULL REFERENCES plugin_versions(id), \
            sequence integer NOT NULL, \
            name text NOT NULL, \
            checksum text NOT NULL, \
            operations jsonb NOT NULL, \
            destructive boolean NOT NULL DEFAULT FALSE, \
            created_at timestamptz NOT NULL, \
            updated_at timestamptz NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_migrations_plugin_sequence ON plugin_migrations (plugin_id, sequence)",
    )
    .await
}

async fn create_sqlite(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    exec(
        manager,
        "CREATE TABLE plugin_migrations (\
            id BLOB PRIMARY KEY CHECK (length(id) = 16), \
            plugin_id BLOB NOT NULL CHECK (length(plugin_id) = 16) REFERENCES plugin_installations(id), \
            plugin_version_id BLOB NOT NULL CHECK (length(plugin_version_id) = 16) REFERENCES plugin_versions(id), \
            sequence INTEGER NOT NULL, \
            name TEXT NOT NULL, \
            checksum TEXT NOT NULL, \
            operations TEXT NOT NULL, \
            destructive INTEGER NOT NULL DEFAULT 0, \
            created_at TEXT NOT NULL, \
            updated_at TEXT NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_migrations_plugin_sequence ON plugin_migrations (plugin_id, sequence)",
    )
    .await
}

async fn create_custom_fields(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let d = dialect_of(manager);
    let (uuid, json, ts, number) = match d {
        Dialect::Postgres => ("uuid", "jsonb", "timestamptz", "numeric(19,4)"),
        Dialect::Sqlite => ("BLOB", "TEXT", "TEXT", "INTEGER"),
    };
    let flag = bool_ty(d);
    let no = match d {
        Dialect::Postgres => "FALSE",
        Dialect::Sqlite => "0",
    };
    tenant_table(
        manager,
        "custom_field_definitions",
        TenantOpts {
            deleted_at: false,
            metadata: true,
        },
        &format!(
            "resource_type TEXT NOT NULL, \
             namespace TEXT NOT NULL DEFAULT 'custom', \
             key TEXT NOT NULL, \
             label TEXT NOT NULL, \
             field_type TEXT NOT NULL, \
             validations {json} NOT NULL DEFAULT '{{}}', \
             storefront_visible {flag} NOT NULL DEFAULT {no}, \
             storefront_writable {flag} NOT NULL DEFAULT {no}, \
             seller_writable {flag} NOT NULL DEFAULT {no}, \
             searchable {flag} NOT NULL DEFAULT {no}, \
             sortable {flag} NOT NULL DEFAULT {no}, \
             collection_condition {flag} NOT NULL DEFAULT {no}, \
             plugin_id TEXT, \
             readonly {flag} NOT NULL DEFAULT {no}, \
             position INTEGER NOT NULL DEFAULT 0, \
             CHECK (storefront_writable = {no} OR storefront_visible <> {no})"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "custom_field_definitions",
        "custom_field_definitions_key",
        "store_id, resource_type, namespace, key",
        None,
    )
    .await?;

    tenant_table(
        manager,
        "custom_field_choices",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "definition_id {uuid} NOT NULL, \
             value TEXT NOT NULL, \
             label TEXT NOT NULL, \
             position INTEGER NOT NULL DEFAULT 0, \
             FOREIGN KEY (store_id, definition_id) REFERENCES custom_field_definitions(store_id, id) ON DELETE CASCADE"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "custom_field_choices",
        "custom_field_choices_value",
        "store_id, definition_id, value",
        None,
    )
    .await?;

    tenant_table(
        manager,
        "custom_fields",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "definition_id {uuid} NOT NULL, \
             resource_type TEXT NOT NULL, \
             resource_id {uuid} NOT NULL, \
             value {json} NOT NULL, \
             value_text TEXT, \
             value_number {number}, \
             value_time {ts}, \
             FOREIGN KEY (store_id, definition_id) REFERENCES custom_field_definitions(store_id, id) ON DELETE CASCADE"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "custom_fields",
        "custom_fields_owner",
        "store_id, definition_id, resource_type, resource_id",
        None,
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX custom_fields_resource_idx ON custom_fields (store_id, resource_type, resource_id)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX custom_fields_text_idx ON custom_fields (store_id, definition_id, value_text)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX custom_fields_number_idx ON custom_fields (store_id, definition_id, value_number)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX custom_fields_time_idx ON custom_fields (store_id, definition_id, value_time)",
    )
    .await
}
