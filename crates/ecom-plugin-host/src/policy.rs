//! Default failure policies, operator overrides, and the per-store breaker.

use crate::error::HostError;
use crate::lifecycle::HostInner;
use crate::plugin_data::{backend, uuid_val};
use ecom_kernel::TenantContext;
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

const OPEN_AFTER: i32 = 5;

/// Design default for an extension point or `provider:<contract>`.
pub fn default_policy(point: &str) -> &'static str {
    if point == "job" || point.starts_with("job:") || point == "event" {
        return "retry";
    }
    if point == "route" || point.starts_with("route:") || point == "webhook" {
        return "fail";
    }
    if point == "checkout_requirement" || point == "lifecycle" {
        return "fail";
    }
    if let Some(hook) = point.strip_prefix("hook:") {
        if hook.ends_with(".observe") || hook.ends_with(".context") {
            return "skip";
        }
        return "fail";
    }
    if point == "calculator:shipping" || point == "calculator:shipping_rate" {
        return "fallback";
    }
    if point.starts_with("calculator:") {
        return "skip";
    }
    let contract = point.strip_prefix("provider:").unwrap_or(point);
    match contract.replace('_', "-").as_str() {
        "delivery-rate" | "search" | "inventory" => "fallback",
        "email-delivery" => "retry",
        _ => "fail",
    }
}

pub fn provider_point(contract: &str) -> String {
    format!("provider:{}", contract.replace('-', "_"))
}

pub fn money_moving(contract: &str, operation: &str) -> bool {
    let contract = contract.replace('_', "-");
    contract == "payment"
        && matches!(
            operation.replace('_', "-").as_str(),
            "authorize"
                | "charge"
                | "capture"
                | "void"
                | "refund"
                | "create-session"
                | "update-session"
                | "complete-session"
                | "cancel-session"
        )
}

pub fn normal_outcome(code: &str) -> bool {
    matches!(code, "invalid" | "refused" | "ok")
}

pub fn counts_toward_breaker(code: &str) -> bool {
    matches!(
        code,
        "plugin_unavailable"
            | "unavailable"
            | "internal"
            | "unsupported"
            | "ambiguous"
            | "rate_limited"
            | "denied"
            | "retry"
    )
}

#[derive(Clone, Debug)]
pub struct EffectivePolicy {
    pub policy: String,
    pub fallback_ref: Option<String>,
}

pub async fn set_policy(
    host: &HostInner,
    plugin: &str,
    point: &str,
    policy: &str,
    fallback_ref: Option<&str>,
) -> Result<(), HostError> {
    if !matches!(policy, "fail" | "skip" | "fallback" | "retry") {
        return Err(HostError::new(
            "invalid",
            "policy must be fail, skip, fallback, or retry",
        ));
    }
    if point.trim().is_empty() {
        return Err(HostError::new("invalid", "policy point is required"));
    }
    let dialect = host.pool.dialect();
    let backend = backend(dialect);
    let tx = host.pool.begin_global().await?;
    let plugin_id = installation_id(tx.conn(), dialect, plugin).await?;
    let sql = match dialect {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO plugin_policy_overrides (plugin_id, point, policy, fallback_ref, limits) \
             VALUES ($1::uuid, $2, $3, $4, '{}'::jsonb) \
             ON CONFLICT (plugin_id, point) DO UPDATE SET policy = EXCLUDED.policy, \
             fallback_ref = EXCLUDED.fallback_ref"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO plugin_policy_overrides (plugin_id, point, policy, fallback_ref, limits) \
             VALUES (?, ?, ?, ?, '{}') \
             ON CONFLICT (plugin_id, point) DO UPDATE SET policy = excluded.policy, \
             fallback_ref = excluded.fallback_ref"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [
                plugin_id,
                point.into(),
                policy.into(),
                fallback_ref
                    .map(|value| value.to_string().into())
                    .unwrap_or(sea_orm::Value::String(None)),
            ],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    tx.commit().await?;
    Ok(())
}

pub async fn effective_policy(
    host: &HostInner,
    plugin: &str,
    point: &str,
    contract: Option<&str>,
    operation: Option<&str>,
) -> Result<EffectivePolicy, HostError> {
    if let (Some(contract), Some(operation)) = (contract, operation) {
        if money_moving(contract, operation) {
            return Ok(EffectivePolicy {
                policy: "fail".into(),
                fallback_ref: None,
            });
        }
    }
    if let Some(found) = lookup_override(host, plugin, point).await? {
        return Ok(found);
    }
    if point != "*" {
        if let Some(found) = lookup_override(host, plugin, "*").await? {
            return Ok(found);
        }
    }
    Ok(EffectivePolicy {
        policy: default_policy(point).into(),
        fallback_ref: None,
    })
}

async fn lookup_override(
    host: &HostInner,
    plugin: &str,
    point: &str,
) -> Result<Option<EffectivePolicy>, HostError> {
    let dialect = host.pool.dialect();
    let backend = backend(dialect);
    let sql = match dialect {
        ecom_db::Dialect::Postgres => {
            "SELECT o.policy AS policy, o.fallback_ref AS fallback_ref \
             FROM plugin_policy_overrides o \
             JOIN plugin_installations i ON i.id = o.plugin_id \
             WHERE i.key = $1 AND o.point = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT o.policy AS policy, o.fallback_ref AS fallback_ref \
             FROM plugin_policy_overrides o \
             JOIN plugin_installations i ON i.id = o.plugin_id \
             WHERE i.key = ? AND o.point = ?"
        }
    };
    let values = [plugin.into(), point.into()];
    let row = if dialect == ecom_db::Dialect::Sqlite && ecom_kernel::sqlite_tx_held() {
        let tx = ecom_kernel::current_held_tx()
            .ok_or_else(|| HostError::new("plugin_unavailable", "checkout transaction is missing"))?;
        tx.conn()
            .query_one_raw(Statement::from_sql_and_values(backend, sql, values))
            .await
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?
    } else {
        let tx = host.pool.begin_global().await?;
        let row = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(backend, sql, values))
            .await
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
        tx.rollback().await?;
        row
    };
    let Some(row) = row else {
        return Ok(None);
    };
    let policy: Option<String> = row.try_get("", "policy").ok();
    let Some(policy) = policy.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let fallback_ref: Option<String> = row.try_get("", "fallback_ref").ok().flatten();
    Ok(Some(EffectivePolicy {
        policy,
        fallback_ref,
    }))
}

pub async fn store_plugin_status(
    host: &HostInner,
    tenant: &TenantContext,
    plugin: &str,
) -> Result<Option<String>, HostError> {
    let dialect = host.pool.dialect();
    // Cached provider unit tests use an unmigrated pool. A missing store_plugins
    // table means there is no store row, not a failed call.
    let row = if dialect == ecom_db::Dialect::Sqlite {
        let sql = "SELECT sp.status FROM store_plugins sp \
                   JOIN plugin_installations i ON i.id = sp.plugin_id \
                   WHERE sp.store_id = ? AND i.key = ?";
        let values = [
            tenant.store_id().as_bytes().to_vec().into(),
            plugin.into(),
        ];
        let queried = if let Some(tx) = ecom_kernel::current_held_tx() {
            tx.conn()
                .query_one_raw(Statement::from_sql_and_values(
                    backend(dialect),
                    sql,
                    values,
                ))
                .await
        } else {
            host.pool
                .conn()
                .query_one_raw(Statement::from_sql_and_values(
                    backend(dialect),
                    sql,
                    values,
                ))
                .await
        };
        match queried {
            Ok(row) => row,
            Err(_) => return Ok(None),
        }
    } else {
        let db = ecom_kernel::Db::new(host.pool.clone());
        let Ok(tx) = db.begin_read(tenant).await else {
            return Ok(None);
        };
        let row = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend(dialect),
                "SELECT sp.status FROM store_plugins sp \
                 JOIN plugin_installations i ON i.id = sp.plugin_id \
                 WHERE sp.store_id = $1::uuid AND i.key = $2",
                [tenant.store_id().to_string().into(), plugin.into()],
            ))
            .await
            .ok()
            .flatten();
        let _ = tx.commit().await;
        row
    };
    Ok(row.and_then(|row| row.try_get::<String>("", "status").ok()))
}

pub fn sqlite_checkout_holds_connection(host: &HostInner) -> bool {
    host.pool.dialect() == ecom_db::Dialect::Sqlite && ecom_kernel::sqlite_tx_held()
}

pub async fn record_success(
    host: &HostInner,
    tenant: &TenantContext,
    plugin: &str,
) -> Result<(), HostError> {
    if sqlite_checkout_holds_connection(host) {
        defer_breaker(host.pool.clone(), tenant.clone(), plugin.to_string(), None);
        return Ok(());
    }
    update_breaker(&host.pool, tenant, plugin, None, false).await
}

pub async fn record_failure(
    host: &HostInner,
    tenant: &TenantContext,
    plugin: &str,
    err: &HostError,
) -> Result<(), HostError> {
    if !counts_toward_breaker(err.code) {
        return Ok(());
    }
    if sqlite_checkout_holds_connection(host) {
        let probe = breaker_is_half_open(tenant, plugin).await;
        defer_breaker_probe(
            host.pool.clone(),
            tenant.clone(),
            plugin.to_string(),
            Some(err.clone()),
            probe,
        );
        return Ok(());
    }
    update_breaker(&host.pool, tenant, plugin, Some(err), false).await
}

async fn breaker_is_half_open(tenant: &TenantContext, plugin: &str) -> bool {
    let Some(tx) = ecom_kernel::current_held_tx() else {
        return false;
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(ecom_db::Dialect::Sqlite),
            "SELECT b.status AS status FROM plugin_circuit_breakers b \
             JOIN store_plugins sp ON sp.store_id = b.store_id AND sp.id = b.store_plugin_id \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE b.store_id = ? AND i.key = ?",
            [
                tenant.store_id().as_bytes().to_vec().into(),
                plugin.into(),
            ],
        ))
        .await
        .ok()
        .flatten();
    row.and_then(|row| row.try_get::<String>("", "status").ok())
        .as_deref()
        == Some("half_open")
}

fn defer_breaker(
    pool: ecom_db::Pool,
    tenant: TenantContext,
    plugin: String,
    failure: Option<HostError>,
) {
    defer_breaker_probe(pool, tenant, plugin, failure, false);
}

fn defer_breaker_probe(
    pool: ecom_db::Pool,
    tenant: TenantContext,
    plugin: String,
    failure: Option<HostError>,
    probe: bool,
) {
    tokio::spawn(async move {
        for _ in 0..50 {
            if update_breaker(&pool, &tenant, &plugin, failure.as_ref(), probe)
                .await
                .is_ok()
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallGate {
    Proceed,
    Probe,
    Blocked,
    Absent,
}

pub async fn gate_call(
    host: &HostInner,
    tenant: &TenantContext,
    plugin: &str,
) -> Result<CallGate, HostError> {
    if sqlite_checkout_holds_connection(host) {
        if let Some(enabled) = ecom_kernel::current_enabled_plugins() {
            if enabled.iter().any(|id| id == plugin) {
                return Ok(CallGate::Proceed);
            }
        }
    }
    let status = store_plugin_status(host, tenant, plugin).await?;
    match status.as_deref() {
        Some("enabled") => Ok(CallGate::Proceed),
        Some("suspended") => {
            if claim_probe(&host.pool, tenant, plugin).await? {
                Ok(CallGate::Probe)
            } else {
                Ok(CallGate::Blocked)
            }
        }
        _ => Ok(CallGate::Absent),
    }
}

async fn claim_probe(
    pool: &ecom_db::Pool,
    tenant: &TenantContext,
    plugin: &str,
) -> Result<bool, HostError> {
    let dialect = pool.dialect();
    if dialect == ecom_db::Dialect::Sqlite {
        if let Some(tx) = ecom_kernel::current_held_tx() {
            return claim_probe_on(tx.conn(), dialect, tenant, plugin).await;
        }
    }
    let db = ecom_kernel::Db::new(pool.clone());
    let Ok(tx) = db.begin(tenant).await else {
        return Ok(false);
    };
    let claimed = claim_probe_on(tx.conn(), dialect, tenant, plugin).await?;
    tx.commit()
        .await
        .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
    Ok(claimed)
}

async fn claim_probe_on(
    conn: &impl sea_orm::ConnectionTrait,
    dialect: ecom_db::Dialect,
    tenant: &TenantContext,
    plugin: &str,
) -> Result<bool, HostError> {
    let backend = backend(dialect);
    let lookup = match dialect {
        ecom_db::Dialect::Postgres => {
            "SELECT sp.id::text AS id FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = $1::uuid AND i.key = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT sp.id AS id FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = ? AND i.key = ?"
        }
    };
    let Some(row) = conn
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            lookup,
            match dialect {
                ecom_db::Dialect::Postgres => {
                    vec![tenant.store_id().to_string().into(), plugin.into()]
                }
                ecom_db::Dialect::Sqlite => {
                    vec![tenant.store_id().as_bytes().to_vec().into(), plugin.into()]
                }
            },
        ))
        .await
        .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?
    else {
        return Ok(false);
    };
    let store_plugin_id = read_uuid(dialect, &row, "id")?;
    let claim = match dialect {
        ecom_db::Dialect::Postgres => {
            "UPDATE plugin_circuit_breakers SET status = 'half_open', updated_at = now() \
             WHERE store_id = $1::uuid AND store_plugin_id = $2::uuid \
               AND status = 'open' AND retry_at IS NOT NULL AND retry_at <= now()"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE plugin_circuit_breakers SET status = 'half_open', updated_at = datetime('now') \
             WHERE store_id = ? AND store_plugin_id = ? \
               AND status = 'open' AND retry_at IS NOT NULL AND retry_at <= datetime('now')"
        }
    };
    let result = conn
        .execute_raw(Statement::from_sql_and_values(
            backend,
            claim,
            [
                uuid_val(dialect, tenant.store_id()),
                uuid_val(dialect, store_plugin_id),
            ],
        ))
        .await
        .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
    Ok(result.rows_affected() == 1)
}

async fn update_breaker(
    pool: &ecom_db::Pool,
    tenant: &TenantContext,
    plugin: &str,
    failure: Option<&HostError>,
    probe_failure: bool,
) -> Result<(), HostError> {
    let dialect = pool.dialect();
    let db = ecom_kernel::Db::new(pool.clone());
    let tx = db
        .begin(tenant)
        .await
        .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
    let backend = backend(dialect);
    let lookup = match dialect {
        ecom_db::Dialect::Postgres => {
            "SELECT sp.id::text AS id, i.bundled AS bundled FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = $1::uuid AND i.key = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT sp.id AS id, i.bundled AS bundled FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = ? AND i.key = ?"
        }
    };
    let row = match tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            lookup,
            match dialect {
                ecom_db::Dialect::Postgres => {
                    vec![tenant.store_id().to_string().into(), plugin.into()]
                }
                ecom_db::Dialect::Sqlite => {
                    vec![tenant.store_id().as_bytes().to_vec().into(), plugin.into()]
                }
            },
        ))
        .await
    {
        Ok(row) => row,
        Err(_) => {
            let _ = tx.commit().await;
            return Ok(());
        }
    };
    let Some(row) = row else {
        tx.commit()
            .await
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
        return Ok(());
    };
    let store_plugin_id = read_uuid(dialect, &row, "id")?;
    let bundled = match dialect {
        ecom_db::Dialect::Postgres => row.try_get::<bool>("", "bundled").unwrap_or(false),
        ecom_db::Dialect::Sqlite => row.try_get::<i32>("", "bundled").unwrap_or(0) != 0,
    };
    let insert = match dialect {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO plugin_circuit_breakers \
             (id, store_id, store_plugin_id, status, failure_count, open_count, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, 'closed', 0, 0, now(), now()) \
             ON CONFLICT (store_id, store_plugin_id) DO NOTHING"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO plugin_circuit_breakers \
             (id, store_id, store_plugin_id, status, failure_count, open_count, created_at, updated_at) \
             VALUES (?, ?, ?, 'closed', 0, 0, datetime('now'), datetime('now')) \
             ON CONFLICT (store_id, store_plugin_id) DO NOTHING"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend,
            insert,
            [
                uuid_val(dialect, Uuid::now_v7()),
                uuid_val(dialect, tenant.store_id()),
                uuid_val(dialect, store_plugin_id),
            ],
        ))
        .await
        .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
    let lock = match dialect {
        ecom_db::Dialect::Postgres => {
            "SELECT failure_count, status, open_count FROM plugin_circuit_breakers \
             WHERE store_id = $1::uuid AND store_plugin_id = $2::uuid FOR UPDATE"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT failure_count, status, open_count FROM plugin_circuit_breakers \
             WHERE store_id = ? AND store_plugin_id = ?"
        }
    };
    let locked = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            lock,
            [
                uuid_val(dialect, tenant.store_id()),
                uuid_val(dialect, store_plugin_id),
            ],
        ))
        .await
        .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?
        .ok_or_else(|| HostError::new("plugin_unavailable", "breaker row is missing"))?;
    let status: String = locked
        .try_get("", "status")
        .unwrap_or_else(|_| "closed".into());
    let mut open_count: i32 = locked.try_get("", "open_count").unwrap_or(0);
    let error_code = failure.map(|err| err.code.to_string());
    let error_text = failure.map(|err| err.message.chars().take(255).collect::<String>());
    let count = if failure.is_none() {
        0
    } else {
        let bump = match dialect {
            ecom_db::Dialect::Postgres => {
                "UPDATE plugin_circuit_breakers SET failure_count = failure_count + 1, \
                 last_error_code = $3, last_error = $4, updated_at = now() \
                 WHERE store_id = $1::uuid AND store_plugin_id = $2::uuid \
                 RETURNING failure_count"
            }
            ecom_db::Dialect::Sqlite => {
                "UPDATE plugin_circuit_breakers SET failure_count = failure_count + 1, \
                 last_error_code = ?, last_error = ?, updated_at = datetime('now') \
                 WHERE store_id = ? AND store_plugin_id = ?"
            }
        };
        let values = match dialect {
            ecom_db::Dialect::Postgres => vec![
                uuid_val(dialect, tenant.store_id()),
                uuid_val(dialect, store_plugin_id),
                error_code
                    .clone()
                    .map(|value| value.into())
                    .unwrap_or(sea_orm::Value::String(None)),
                error_text
                    .clone()
                    .map(|value| value.into())
                    .unwrap_or(sea_orm::Value::String(None)),
            ],
            ecom_db::Dialect::Sqlite => vec![
                error_code
                    .clone()
                    .map(|value| value.into())
                    .unwrap_or(sea_orm::Value::String(None)),
                error_text
                    .clone()
                    .map(|value| value.into())
                    .unwrap_or(sea_orm::Value::String(None)),
                uuid_val(dialect, tenant.store_id()),
                uuid_val(dialect, store_plugin_id),
            ],
        };
        if dialect == ecom_db::Dialect::Postgres {
            tx.conn()
                .query_one_raw(Statement::from_sql_and_values(backend, bump, values))
                .await
                .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?
                .and_then(|row| row.try_get::<i32>("", "failure_count").ok())
                .unwrap_or(0)
        } else {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(backend, bump, values))
                .await
                .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
            tx.conn()
                .query_one_raw(Statement::from_sql_and_values(
                    backend,
                    "SELECT failure_count FROM plugin_circuit_breakers \
                     WHERE store_id = ? AND store_plugin_id = ?",
                    [
                        uuid_val(dialect, tenant.store_id()),
                        uuid_val(dialect, store_plugin_id),
                    ],
                ))
                .await
                .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?
                .and_then(|row| row.try_get::<i32>("", "failure_count").ok())
                .unwrap_or(0)
        }
    };
    let probe = status == "half_open" || probe_failure;
    let open = failure.is_some()
        && !bundled
        && (probe || (status == "closed" && count >= OPEN_AFTER));
    if failure.is_none() {
        let reset = match dialect {
            ecom_db::Dialect::Postgres => {
                "UPDATE plugin_circuit_breakers SET status = 'closed', failure_count = 0, \
                 open_count = 0, retry_at = NULL, opened_at = NULL, updated_at = now() \
                 WHERE store_id = $1::uuid AND store_plugin_id = $2::uuid"
            }
            ecom_db::Dialect::Sqlite => {
                "UPDATE plugin_circuit_breakers SET status = 'closed', failure_count = 0, \
                 open_count = 0, retry_at = NULL, opened_at = NULL, updated_at = datetime('now') \
                 WHERE store_id = ? AND store_plugin_id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                reset,
                [
                    uuid_val(dialect, tenant.store_id()),
                    uuid_val(dialect, store_plugin_id),
                ],
            ))
            .await
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
    } else if open {
        let delay = (30i64 * 2i64.pow(open_count.max(0) as u32)).min(15 * 60);
        open_count += 1;
        let open_sql = match dialect {
            ecom_db::Dialect::Postgres => format!(
                "UPDATE plugin_circuit_breakers SET status = 'open', open_count = $3, \
                 opened_at = now(), retry_at = now() + interval '{delay} seconds', updated_at = now() \
                 WHERE store_id = $1::uuid AND store_plugin_id = $2::uuid"
            ),
            ecom_db::Dialect::Sqlite => format!(
                "UPDATE plugin_circuit_breakers SET status = 'open', open_count = ?, \
                 opened_at = datetime('now'), retry_at = datetime('now', '+{delay} seconds'), \
                 updated_at = datetime('now') \
                 WHERE store_id = ? AND store_plugin_id = ?"
            ),
        };
        let values = match dialect {
            ecom_db::Dialect::Postgres => vec![
                uuid_val(dialect, tenant.store_id()),
                uuid_val(dialect, store_plugin_id),
                open_count.into(),
            ],
            ecom_db::Dialect::Sqlite => vec![
                open_count.into(),
                uuid_val(dialect, tenant.store_id()),
                uuid_val(dialect, store_plugin_id),
            ],
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(backend, &open_sql, values))
            .await
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
    }
    if open {
        let suspend = match dialect {
            ecom_db::Dialect::Postgres => {
                "UPDATE store_plugins SET status = 'suspended', updated_at = now() \
                 WHERE store_id = $1::uuid AND id = $2::uuid AND status IN ('enabled', 'suspended')"
            }
            ecom_db::Dialect::Sqlite => {
                "UPDATE store_plugins SET status = 'suspended', updated_at = datetime('now') \
                 WHERE store_id = ? AND id = ? AND status IN ('enabled', 'suspended')"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                suspend,
                [
                    uuid_val(dialect, tenant.store_id()),
                    uuid_val(dialect, store_plugin_id),
                ],
            ))
            .await
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
    } else if failure.is_none() && !bundled {
        let restore = match dialect {
            ecom_db::Dialect::Postgres => {
                "UPDATE store_plugins SET status = 'enabled', updated_at = now() \
                 WHERE store_id = $1::uuid AND id = $2::uuid AND status = 'suspended'"
            }
            ecom_db::Dialect::Sqlite => {
                "UPDATE store_plugins SET status = 'enabled', updated_at = datetime('now') \
                 WHERE store_id = ? AND id = ? AND status = 'suspended'"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                restore,
                [
                    uuid_val(dialect, tenant.store_id()),
                    uuid_val(dialect, store_plugin_id),
                ],
            ))
            .await
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
    }
    tx.commit()
        .await
        .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
    Ok(())
}

async fn installation_id(
    conn: &impl ConnectionTrait,
    dialect: ecom_db::Dialect,
    plugin: &str,
) -> Result<sea_orm::Value, HostError> {
    let sql = match dialect {
        ecom_db::Dialect::Postgres => {
            "SELECT id::text AS id FROM plugin_installations WHERE key = $1"
        }
        ecom_db::Dialect::Sqlite => "SELECT id FROM plugin_installations WHERE key = ?",
    };
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(
            backend(dialect),
            sql,
            [plugin.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?
        .ok_or_else(|| HostError::new("invalid_package", "plugin is not installed"))?;
    if dialect == ecom_db::Dialect::Postgres {
        let id: String = row
            .try_get("", "id")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        Ok(id.into())
    } else {
        let id: Vec<u8> = row
            .try_get("", "id")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        Ok(id.into())
    }
}

fn read_uuid(
    dialect: ecom_db::Dialect,
    row: &sea_orm::QueryResult,
    col: &str,
) -> Result<Uuid, HostError> {
    if dialect == ecom_db::Dialect::Postgres {
        let id: String = row
            .try_get("", col)
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
        Uuid::parse_str(&id).map_err(|e| HostError::new("plugin_unavailable", e.to_string()))
    } else {
        let id: Vec<u8> = row
            .try_get("", col)
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
        Uuid::from_slice(&id).map_err(|e| HostError::new("plugin_unavailable", e.to_string()))
    }
}

pub fn bundled_fallback(contract: &str) -> Option<&'static str> {
    match contract.replace('_', "-").as_str() {
        "delivery-rate" => Some("ecom.shipping:internal"),
        "tax" => Some("ecom.tax:internal"),
        "pricing" => Some("ecom.pricing:internal"),
        "search" => Some("ecom.search:database"),
        "inventory" => Some("ecom.inventory:internal"),
        _ => None,
    }
}
