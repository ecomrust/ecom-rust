use crate::dialect::Dialect;
use crate::schema::{bool_ty, dialect_of, exec};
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
}

async fn create_postgres(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let bool_ty = bool_ty(Dialect::Postgres);
    exec(
        manager,
        &format!(
            "CREATE TABLE plugin_installations (\
                id uuid PRIMARY KEY, \
                key text NOT NULL, \
                publisher text NOT NULL, \
                kind text NOT NULL DEFAULT 'extension' \
                    CHECK (kind IN ('extension', 'admin_portal', 'seller_portal')), \
                status text NOT NULL DEFAULT 'installed' \
                    CHECK (status IN ('installed', 'uninstalled')), \
                bundled {bool_ty} NOT NULL DEFAULT FALSE, \
                active_version_id uuid, \
                previous_version_id uuid, \
                table_prefix text NOT NULL, \
                uninstalled_at timestamptz, \
                created_at timestamptz NOT NULL, \
                updated_at timestamptz NOT NULL\
            )"
        ),
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_installations_key ON plugin_installations (key)",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_installations_table_prefix ON plugin_installations (table_prefix)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX plugin_installations_status ON plugin_installations (status)",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE plugin_versions (\
            id uuid PRIMARY KEY, \
            plugin_id uuid NOT NULL REFERENCES plugin_installations(id), \
            version text NOT NULL, \
            host_api text NOT NULL, \
            status text NOT NULL DEFAULT 'pending_approval' \
                CHECK (status IN ('pending_approval', 'approved', 'active', 'standby', 'retired', 'rejected')), \
            digest text NOT NULL, \
            storage_key text NOT NULL, \
            size_bytes bigint NOT NULL, \
            source_kind text NOT NULL \
                CHECK (source_kind IN ('file', 'url', 'oci', 'bundled')), \
            source_ref text NOT NULL, \
            publisher_key_id uuid, \
            manifest jsonb NOT NULL, \
            schemas jsonb NOT NULL DEFAULT '{}', \
            exports jsonb NOT NULL DEFAULT '[]', \
            installed_by text NOT NULL, \
            approved_by text, \
            approved_at timestamptz, \
            activated_at timestamptz, \
            created_at timestamptz NOT NULL, \
            updated_at timestamptz NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_versions_plugin_version ON plugin_versions (plugin_id, version)",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_versions_plugin_digest ON plugin_versions (plugin_id, digest)",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_versions_one_active ON plugin_versions (plugin_id) WHERE status = 'active'",
    )
    .await?;
    exec(
        manager,
        "ALTER TABLE plugin_installations \
            ADD CONSTRAINT plugin_installations_active_version_fk \
            FOREIGN KEY (active_version_id) REFERENCES plugin_versions(id) DEFERRABLE INITIALLY DEFERRED",
    )
    .await?;
    exec(
        manager,
        "ALTER TABLE plugin_installations \
            ADD CONSTRAINT plugin_installations_previous_version_fk \
            FOREIGN KEY (previous_version_id) REFERENCES plugin_versions(id) DEFERRABLE INITIALLY DEFERRED",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE plugin_capabilities (\
            id uuid PRIMARY KEY, \
            plugin_version_id uuid NOT NULL REFERENCES plugin_versions(id) ON DELETE CASCADE, \
            kind text NOT NULL, \
            value text NOT NULL DEFAULT '', \
            status text NOT NULL DEFAULT 'requested' \
                CHECK (status IN ('requested', 'granted', 'denied')), \
            decided_by text, \
            decided_at timestamptz, \
            created_at timestamptz NOT NULL, \
            updated_at timestamptz NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_capabilities_unique ON plugin_capabilities (plugin_version_id, kind, value)",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE plugin_registry_states (\
            id uuid PRIMARY KEY, \
            singleton boolean NOT NULL DEFAULT TRUE CHECK (singleton), \
            generation bigint NOT NULL DEFAULT 0, \
            created_at timestamptz NOT NULL, \
            updated_at timestamptz NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_registry_states_singleton ON plugin_registry_states (singleton)",
    )
    .await?;
    exec(
        manager,
        "INSERT INTO plugin_registry_states (id, singleton, generation, created_at, updated_at) \
         VALUES ('00000000-0000-7000-8000-000000000001', TRUE, 0, now(), now())",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE plugin_registry_changes (\
            id uuid PRIMARY KEY, \
            generation bigint NOT NULL, \
            kind text NOT NULL CHECK (kind IN ('plugin', 'store_plugin', 'policy', 'breaker', 'key')), \
            plugin_id uuid, \
            target_store_id uuid, \
            created_at timestamptz NOT NULL, \
            updated_at timestamptz NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_registry_changes_generation ON plugin_registry_changes (generation)",
    )
    .await
}

async fn create_sqlite(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    exec(
        manager,
        "CREATE TABLE plugin_installations (\
            id BLOB PRIMARY KEY CHECK (length(id) = 16), \
            key TEXT NOT NULL, \
            publisher TEXT NOT NULL, \
            kind TEXT NOT NULL DEFAULT 'extension' \
                CHECK (kind IN ('extension', 'admin_portal', 'seller_portal')), \
            status TEXT NOT NULL DEFAULT 'installed' \
                CHECK (status IN ('installed', 'uninstalled')), \
            bundled INTEGER NOT NULL DEFAULT 0, \
            active_version_id BLOB, \
            previous_version_id BLOB, \
            table_prefix TEXT NOT NULL, \
            uninstalled_at TEXT, \
            created_at TEXT NOT NULL, \
            updated_at TEXT NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_installations_key ON plugin_installations (key)",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_installations_table_prefix ON plugin_installations (table_prefix)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX plugin_installations_status ON plugin_installations (status)",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE plugin_versions (\
            id BLOB PRIMARY KEY CHECK (length(id) = 16), \
            plugin_id BLOB NOT NULL CHECK (length(plugin_id) = 16) REFERENCES plugin_installations(id), \
            version TEXT NOT NULL, \
            host_api TEXT NOT NULL, \
            status TEXT NOT NULL DEFAULT 'pending_approval' \
                CHECK (status IN ('pending_approval', 'approved', 'active', 'standby', 'retired', 'rejected')), \
            digest TEXT NOT NULL, \
            storage_key TEXT NOT NULL, \
            size_bytes INTEGER NOT NULL, \
            source_kind TEXT NOT NULL \
                CHECK (source_kind IN ('file', 'url', 'oci', 'bundled')), \
            source_ref TEXT NOT NULL, \
            publisher_key_id BLOB, \
            manifest TEXT NOT NULL, \
            schemas TEXT NOT NULL DEFAULT '{}', \
            exports TEXT NOT NULL DEFAULT '[]', \
            installed_by TEXT NOT NULL, \
            approved_by TEXT, \
            approved_at TEXT, \
            activated_at TEXT, \
            created_at TEXT NOT NULL, \
            updated_at TEXT NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_versions_plugin_version ON plugin_versions (plugin_id, version)",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_versions_plugin_digest ON plugin_versions (plugin_id, digest)",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_versions_one_active ON plugin_versions (plugin_id) WHERE status = 'active'",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE plugin_capabilities (\
            id BLOB PRIMARY KEY CHECK (length(id) = 16), \
            plugin_version_id BLOB NOT NULL CHECK (length(plugin_version_id) = 16) \
                REFERENCES plugin_versions(id) ON DELETE CASCADE, \
            kind TEXT NOT NULL, \
            value TEXT NOT NULL DEFAULT '', \
            status TEXT NOT NULL DEFAULT 'requested' \
                CHECK (status IN ('requested', 'granted', 'denied')), \
            decided_by TEXT, \
            decided_at TEXT, \
            created_at TEXT NOT NULL, \
            updated_at TEXT NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_capabilities_unique ON plugin_capabilities (plugin_version_id, kind, value)",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE plugin_registry_states (\
            id BLOB PRIMARY KEY CHECK (length(id) = 16), \
            singleton INTEGER NOT NULL DEFAULT 1 CHECK (singleton), \
            generation INTEGER NOT NULL DEFAULT 0, \
            created_at TEXT NOT NULL, \
            updated_at TEXT NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_registry_states_singleton ON plugin_registry_states (singleton)",
    )
    .await?;
    exec(
        manager,
        "INSERT INTO plugin_registry_states (id, singleton, generation, created_at, updated_at) \
         VALUES (X'00000000000070008000000000000001', 1, 0, datetime('now'), datetime('now'))",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE plugin_registry_changes (\
            id BLOB PRIMARY KEY CHECK (length(id) = 16), \
            generation INTEGER NOT NULL, \
            kind TEXT NOT NULL CHECK (kind IN ('plugin', 'store_plugin', 'policy', 'breaker', 'key')), \
            plugin_id BLOB, \
            target_store_id BLOB, \
            created_at TEXT NOT NULL, \
            updated_at TEXT NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX plugin_registry_changes_generation ON plugin_registry_changes (generation)",
    )
    .await
}
