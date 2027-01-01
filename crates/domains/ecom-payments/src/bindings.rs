//! Sealed provider secrets and inbound webhook endpoints of payment methods.

use std::collections::BTreeMap;
use std::sync::RwLock;

use ecom_kernel::ports::ProviderBindingPort;
use ecom_kernel::ports::dto::{ProviderRef, WorkflowError};
use ecom_kernel::{Db, SecretBox, TenantContext, Tx};
use uuid::Uuid;

use crate::internal;
use crate::sql::{self, Res, args};

const TABLE: &str = "store_plugin_secrets";
const COLUMN: &str = "ciphertext";
/// The webhook name of payment method endpoints.
pub const WEBHOOK: &str = "payments";
/// The secret that signs inbound webhooks.
pub const WEBHOOK_SECRET: &str = "webhook_secret";

pub struct Bindings {
    db: Db,
    secrets: RwLock<Option<SecretBox>>,
}

impl Bindings {
    pub fn new(db: Db) -> Self {
        Self { db, secrets: RwLock::new(None) }
    }

    fn secrets(&self) -> Res<SecretBox> {
        self.secrets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| WorkflowError::new("internal_error", "secret keys are not set"))
    }
}

fn secret_err(_: ecom_kernel::secrets::SecretError) -> WorkflowError {
    WorkflowError::new("internal_error", "secret could not be sealed or opened")
}

/// The store's enabled row for an installed plugin, created on first use.
async fn store_plugin(tx: &Tx, plugin: &str) -> Res<Uuid> {
    let row = sql::one(
        tx,
        "SELECT i.id, v.version FROM plugin_installations i JOIN plugin_versions v ON v.plugin_id = i.id \
         WHERE i.key = $2 AND $1 IS NOT NULL AND i.status = 'installed' AND v.status = 'active'",
        args![plugin],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("plugin_unavailable", "plugin is not installed"))?;
    let installation = sql::id(tx, &row, "id")?;
    let version: String = sql::get(&row, "version")?;
    sql::exec(
        tx,
        "INSERT INTO store_plugins (id, store_id, plugin_id, status, config_version, enabled_at, created_at, updated_at) \
         VALUES ($2, $1, $3, 'enabled', $4, now(), now(), now()) ON CONFLICT (store_id, plugin_id) DO NOTHING",
        args![Uuid::now_v7(), installation, version],
    )
    .await?;
    let row = sql::one(tx, "SELECT id FROM store_plugins WHERE store_id = $1 AND plugin_id = $2 FOR UPDATE", args![installation])
        .await?
        .ok_or_else(|| WorkflowError::new("internal_error", "store plugin is missing"))?;
    sql::id(tx, &row, "id")
}

const OF_PLUGIN: &str = "s.store_id = $1 AND s.binding_ref = $3 AND s.store_plugin_id IN ( \
     SELECT p.id FROM store_plugins p JOIN plugin_installations i ON i.id = p.plugin_id \
     WHERE p.store_id = $1 AND i.key = $2)";

#[async_trait::async_trait]
impl ProviderBindingPort for Bindings {
    async fn validate_config(&self, _tenant: &TenantContext, _provider: &ProviderRef, config: &str) -> Res<String> {
        let value: serde_json::Value = serde_json::from_str(config)
            .ok()
            .filter(serde_json::Value::is_object)
            .ok_or_else(|| WorkflowError::invalid("provider_config", "provider config must be an object"))?;
        Ok(value.to_string())
    }

    fn use_secrets(&self, secrets: &SecretBox) {
        *self.secrets.write().unwrap_or_else(|e| e.into_inner()) = Some(secrets.clone());
    }

    async fn binding_secret(
        &self,
        tenant: &TenantContext,
        provider: &ProviderRef,
        owner: Option<&str>,
        key: &str,
    ) -> Res<Option<String>> {
        let tx = self.db.begin_read(tenant).await.map_err(internal)?;
        let row = sql::one(
            &tx,
            &format!("SELECT s.id, s.ciphertext FROM store_plugin_secrets s WHERE {OF_PLUGIN} AND s.key = $4"),
            args![provider.plugin_id.as_str(), owner.unwrap_or(""), key],
        )
        .await?;
        let found = row.map(|row| Ok::<_, WorkflowError>((sql::id(&tx, &row, "id")?, sql::get::<Vec<u8>>(&row, "ciphertext")?)));
        tx.commit().await.map_err(internal)?;
        let Some((id, sealed)) = found.transpose()? else {
            return Ok(None);
        };
        let plain = self.secrets()?.open(tenant.store_id(), TABLE, COLUMN, id, &sealed).map_err(secret_err)?;
        String::from_utf8(plain).map(Some).map_err(|_| secret_err(ecom_kernel::secrets::SecretError))
    }

    async fn set_secrets(
        &self,
        tx: &mut Tx,
        provider: &ProviderRef,
        owner: &str,
        secrets: &BTreeMap<String, String>,
    ) -> Res<()> {
        let sealer = self.secrets()?;
        let plugin = store_plugin(tx, &provider.plugin_id).await?;
        for (key, value) in secrets {
            let (key, value) = (key.trim(), value.trim());
            if key.is_empty() || value.is_empty() || key.contains('\0') {
                return Err(WorkflowError::invalid("secrets", "secret key and value are required"));
            }
            sql::exec(
                tx,
                "DELETE FROM store_plugin_secrets WHERE store_id = $1 AND store_plugin_id = $2 AND binding_ref = $3 AND key = $4",
                args![plugin, owner, key],
            )
            .await?;
            let id = Uuid::now_v7();
            let sealed = sealer.seal(tx.store_id(), TABLE, COLUMN, id, value.as_bytes()).map_err(secret_err)?;
            let chars: Vec<char> = value.chars().collect();
            let hint = (chars.len() > 8).then(|| chars[chars.len() - 4..].iter().collect::<String>());
            sql::exec(
                tx,
                "INSERT INTO store_plugin_secrets (id, store_id, store_plugin_id, binding_ref, key, ciphertext, hint, created_at, updated_at) \
                 VALUES ($2, $1, $3, $4, $5, $6, $7, now(), now())",
                args![id, plugin, owner, key, sealed, hint],
            )
            .await?;
        }
        Ok(())
    }

    async fn masked_secrets(&self, tx: &Tx, provider: &ProviderRef, owner: &str) -> Res<BTreeMap<String, String>> {
        let rows = sql::all(
            tx,
            &format!("SELECT s.key, s.hint FROM store_plugin_secrets s WHERE {OF_PLUGIN}"),
            args![provider.plugin_id.as_str(), owner],
        )
        .await?;
        rows.iter()
            .map(|row| {
                let hint: Option<String> = sql::get(row, "hint")?;
                Ok((sql::get(row, "key")?, format!("••••{}", hint.unwrap_or_default())))
            })
            .collect()
    }

    async fn ensure_webhook(&self, tx: &mut Tx, provider: &ProviderRef, owner: &str) -> Res<Uuid> {
        let plugin = store_plugin(tx, &provider.plugin_id).await?;
        sql::exec(
            tx,
            "INSERT INTO plugin_webhook_endpoints (id, store_id, store_plugin_id, webhook, binding_ref, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, now(), now()) ON CONFLICT (store_id, store_plugin_id, webhook, binding_ref) DO NOTHING",
            args![Uuid::now_v7(), plugin, WEBHOOK, owner],
        )
        .await?;
        let row = sql::one(
            tx,
            "SELECT id FROM plugin_webhook_endpoints WHERE store_id = $1 AND store_plugin_id = $2 AND webhook = $3 AND binding_ref = $4",
            args![plugin, WEBHOOK, owner],
        )
        .await?
        .ok_or_else(|| WorkflowError::new("internal_error", "webhook endpoint is missing"))?;
        sql::id(tx, &row, "id")
    }
}
