use crate::dialect::Dialect;
use crate::schema::{TenantOpts, bool_ty, dialect_of, exec, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const PLAIN: TenantOpts = TenantOpts { deleted_at: false, metadata: false };

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let (uuid, json, ts, bytes, no) = match d {
            Dialect::Postgres => ("uuid", "jsonb", "timestamptz", "bytea", "FALSE"),
            Dialect::Sqlite => ("BLOB", "TEXT", "TEXT", "BLOB", "0"),
        };
        let flag = bool_ty(d);
        tenant_table(
            manager,
            "store_plugins",
            TenantOpts { deleted_at: false, metadata: true },
            &format!(
                "plugin_id {uuid} NOT NULL, \
                 status TEXT NOT NULL DEFAULT 'disabled' \
                    CHECK (status IN ('disabled', 'enabled', 'needs_config', 'suspended')), \
                 config {json} NOT NULL DEFAULT '{{}}', \
                 config_version TEXT NOT NULL, \
                 revision BIGINT NOT NULL DEFAULT 1, \
                 connection_status TEXT NOT NULL DEFAULT 'unknown' CHECK (connection_status IN ('unknown', 'ok', 'failed')), \
                 connection_error TEXT, \
                 connection_checked_at {ts}, \
                 replaced_emails {json} NOT NULL DEFAULT '[]', \
                 call_log_enabled {flag} NOT NULL DEFAULT {no}, \
                 enabled_at {ts}, \
                 enabled_by_type TEXT, \
                 enabled_by_id {uuid}, \
                 disabled_at {ts}"
            ),
        )
        .await?;
        tenant_unique(manager, "store_plugins", "store_plugins_plugin", "store_id, plugin_id", None).await?;
        exec(manager, "CREATE INDEX store_plugins_status_idx ON store_plugins (store_id, status)").await?;
        exec(manager, "CREATE INDEX store_plugins_installation_idx ON store_plugins (plugin_id, status)").await?;

        tenant_table(
            manager,
            "store_plugin_secrets",
            PLAIN,
            &format!(
                "store_plugin_id {uuid} NOT NULL, \
                 binding_ref TEXT NOT NULL DEFAULT '', \
                 key TEXT NOT NULL, \
                 ciphertext {bytes} NOT NULL, \
                 hint TEXT"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "store_plugin_secrets",
            "store_plugin_secrets_key",
            "store_id, store_plugin_id, binding_ref, key",
            None,
        )
        .await?;

        tenant_table(
            manager,
            "plugin_webhook_endpoints",
            PLAIN,
            &format!("store_plugin_id {uuid} NOT NULL, webhook TEXT NOT NULL, binding_ref TEXT NOT NULL DEFAULT ''"),
        )
        .await?;
        tenant_unique(
            manager,
            "plugin_webhook_endpoints",
            "plugin_webhook_endpoints_binding",
            "store_id, store_plugin_id, webhook, binding_ref",
            None,
        )
        .await?;
        exec(manager, "CREATE INDEX plugin_webhook_endpoints_id_idx ON plugin_webhook_endpoints (id)").await?;

        tenant_table(
            manager,
            "plugin_inbound_webhooks",
            PLAIN,
            &format!(
                "store_plugin_id {uuid} NOT NULL, \
                 webhook TEXT NOT NULL, \
                 binding_ref TEXT NOT NULL DEFAULT '', \
                 external_event_id TEXT NOT NULL, \
                 outcome {json} NOT NULL, \
                 status TEXT NOT NULL DEFAULT 'received' CHECK (status IN ('received', 'processed', 'ignored', 'failed')), \
                 processed_at {ts}"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "plugin_inbound_webhooks",
            "plugin_inbound_webhooks_event",
            "store_id, store_plugin_id, webhook, binding_ref, external_event_id",
            None,
        )
        .await?;

        if d != Dialect::Postgres {
            return Ok(());
        }
        for sql in [
            "CREATE OR REPLACE FUNCTION resolve_webhook_target(p_endpoint uuid) \
             RETURNS TABLE(store_id uuid) \
             LANGUAGE sql \
             SECURITY DEFINER \
             SET search_path = public, pg_temp \
             AS $$ SELECT e.store_id FROM plugin_webhook_endpoints e \
                    JOIN stores s ON s.id = e.store_id \
                    WHERE e.id = p_endpoint AND s.deleted_at IS NULL LIMIT 1 $$",
            "GRANT SELECT ON TABLE plugin_webhook_endpoints TO ecom_system",
            "ALTER FUNCTION resolve_webhook_target(uuid) OWNER TO ecom_system",
            "REVOKE ALL ON FUNCTION resolve_webhook_target(uuid) FROM PUBLIC",
            "GRANT EXECUTE ON FUNCTION resolve_webhook_target(uuid) TO ecom_app",
        ] {
            exec(manager, sql).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if dialect_of(manager) == Dialect::Postgres {
            exec(manager, "DROP FUNCTION IF EXISTS resolve_webhook_target(uuid)").await?;
        }
        for table in ["plugin_inbound_webhooks", "plugin_webhook_endpoints", "store_plugin_secrets", "store_plugins"] {
            exec(manager, &format!("DROP TABLE IF EXISTS {table}")).await?;
        }
        Ok(())
    }
}
