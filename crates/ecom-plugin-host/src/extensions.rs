//! Host callers for hook, route, job, calculator, and checkout-requirement exports.

use crate::error::HostError;
use crate::lifecycle::{CachedPlugin, HostInner, snapshot_plugins};
use crate::policy::{self, EffectivePolicy};
use ecom_kernel::{PluginInvokeError, PluginSnapshot, TenantContext};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

tokio::task_local! {
    static ROUTE_TX: Arc<tokio::sync::Mutex<Option<ecom_kernel::Tx>>>;
}

/// Enqueues on the route transaction when a route call is running.
pub(crate) async fn route_enqueue(payload: &Value) -> Option<Result<Uuid, HostError>> {
    let slot = ROUTE_TX.try_with(Clone::clone).ok()?;
    let mut guard = slot.lock().await;
    let tx = guard.as_mut()?;
    Some(enqueue_and_stamp(tx, payload).await)
}

async fn enqueue_and_stamp(tx: &mut ecom_kernel::Tx, payload: &Value) -> Result<Uuid, HostError> {
    let id = tx
        .enqueue("plugins.run_job", &payload.to_string())
        .await
        .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
    let mut stamped = payload.clone();
    stamped["id"] = json!(id.to_string());
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE outbox_events SET payload = $1::jsonb WHERE id = $2::uuid AND store_id = $3::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE outbox_events SET payload = ? WHERE id = ? AND store_id = ?"
        }
    };
    let values = match tx.dialect() {
        ecom_db::Dialect::Postgres => vec![
            stamped.to_string().into(),
            id.to_string().into(),
            tx.store_id().to_string().into(),
        ],
        ecom_db::Dialect::Sqlite => vec![
            stamped.to_string().into(),
            id.as_bytes().to_vec().into(),
            tx.store_id().as_bytes().to_vec().into(),
        ],
    };
    let backend = match tx.dialect() {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(backend, sql, values))
        .await
        .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
    Ok(id)
}

fn invoke_err(err: HostError) -> PluginInvokeError {
    PluginInvokeError {
        code: err.code,
        message: err.message,
    }
}

fn pinned(host: &HostInner) -> PluginSnapshot {
    ecom_kernel::current_plugin_snapshot().unwrap_or_else(|| host.snapshot())
}

fn plugin_of(host: &HostInner, id: &str) -> Option<CachedPlugin> {
    snapshot_plugins(host, &pinned(host)).get(id).cloned()
}

async fn store_enabled(
    host: &HostInner,
    tenant: &TenantContext,
    plugin: &str,
) -> Result<bool, HostError> {
    Ok(store_status(host, tenant, plugin)
        .await?
        .is_some_and(|status| status == "enabled"))
}

async fn store_status(
    host: &HostInner,
    tenant: &TenantContext,
    plugin: &str,
) -> Result<Option<String>, HostError> {
    policy::store_plugin_status(host, tenant, plugin).await
}

async fn decide(host: &HostInner, plugin: &str, point: &str) -> EffectivePolicy {
    policy::effective_policy(host, plugin, point, None, None)
        .await
        .unwrap_or(EffectivePolicy {
            policy: policy::default_policy(point).into(),
            fallback_ref: None,
        })
}

async fn after_call(
    host: &HostInner,
    tenant: &TenantContext,
    plugin: &str,
    point: &str,
    result: Result<Value, HostError>,
) -> Result<Option<Value>, HostError> {
    match result {
        Ok(value) => {
            let _ = policy::record_success(host, tenant, plugin).await;
            Ok(Some(value))
        }
        Err(err) if policy::normal_outcome(err.code) => Err(err),
        Err(err) => {
            let _ = policy::record_failure(host, tenant, plugin, &err).await;
            let decided = decide(host, plugin, point).await;
            match decided.policy.as_str() {
                "skip" => Ok(None),
                "retry" => Err(HostError::new("retry", err.message)),
                "fail" if point == "job" || point.starts_with("job:") => {
                    Err(HostError::new("fatal", err.message))
                }
                _ => Err(err),
            }
        }
    }
}

async fn blocked_policy(
    host: &HostInner,
    plugin: &str,
    point: &str,
) -> Result<Option<EffectivePolicy>, PluginInvokeError> {
    let decided = decide(host, plugin, point).await;
    match decided.policy.as_str() {
        "skip" => Ok(None),
        "retry" => Err(PluginInvokeError {
            code: "retry",
            message: "plugin is suspended".into(),
        }),
        "fail" if point == "job" || point.starts_with("job:") => Err(PluginInvokeError {
            code: "fatal",
            message: "plugin is suspended".into(),
        }),
        "fallback" => Ok(Some(decided)),
        _ => Err(PluginInvokeError {
            code: "plugin_unavailable",
            message: "plugin is suspended".into(),
        }),
    }
}

async fn call_plugin(
    host: &HostInner,
    tenant: &TenantContext,
    plugin: &CachedPlugin,
    interface: &str,
    function: &str,
    args: &[Value],
) -> Result<Value, HostError> {
    call_plugin_binding(host, tenant, plugin, interface, function, args, "default").await
}

async fn call_plugin_binding(
    host: &HostInner,
    tenant: &TenantContext,
    plugin: &CachedPlugin,
    interface: &str,
    function: &str,
    args: &[Value],
    binding_key: &str,
) -> Result<Value, HostError> {
    let pre = plugin
        .instance
        .clone()
        .ok_or_else(|| HostError::new("plugin_unavailable", "plugin is not loaded"))?;
    host.runtime
        .call_guest(
            &pre,
            plugin.manifest.clone(),
            plugin.grants.clone(),
            tenant,
            interface,
            function,
            args,
            host.pool.clone(),
            binding_key,
        )
        .await
}

fn hook_kind(point: &str) -> &'static str {
    if point.ends_with(".observe") {
        "observe"
    } else if point.ends_with(".context") {
        "context"
    } else {
        "validate"
    }
}

pub(crate) async fn dispatch_hook(
    host: &HostInner,
    tenant: &TenantContext,
    point: &str,
    payload: Value,
) -> Result<Value, PluginInvokeError> {
    let key = point.strip_prefix("hook:").unwrap_or(point);
    let mut hooks: Vec<(i32, String, CachedPlugin)> = snapshot_plugins(host, &pinned(host))
        .into_iter()
        .filter(|(_, plugin)| {
            plugin
                .manifest
                .extensions
                .iter()
                .any(|ext| ext.point == point || ext.point == format!("hook:{key}"))
        })
        .map(|(id, plugin)| {
            let priority = plugin
                .manifest
                .extensions
                .iter()
                .find(|ext| ext.point == point || ext.point == format!("hook:{key}"))
                .map(|ext| ext.priority)
                .unwrap_or(100);
            (priority, id, plugin)
        })
        .collect();
    hooks.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut order = Vec::new();
    let mut context = json!({});
    for (_, id, plugin) in hooks {
        let gate = policy::gate_call(host, tenant, &id)
            .await
            .map_err(invoke_err)?;
        if gate == policy::CallGate::Absent {
            continue;
        }
        let point_name = if point.starts_with("hook:") {
            point.to_string()
        } else {
            format!("hook:{key}")
        };
        if gate == policy::CallGate::Blocked {
            match blocked_policy(host, &id, &point_name).await? {
                None => continue,
                Some(_) => {
                    return Err(PluginInvokeError {
                        code: "plugin_unavailable",
                        message: "plugin is suspended".into(),
                    });
                }
            }
        }
        let input = json!({
            "key": key,
            "kind": hook_kind(point),
            "payload": payload.to_string(),
            "context": context.to_string(),
        });
        let output = match after_call(
            host,
            tenant,
            &id,
            &point_name,
            call_plugin(host, tenant, &plugin, "hook", "run", &[input]).await,
        )
        .await
        {
            Ok(Some(output)) => output,
            Ok(None) => continue,
            Err(err) => return Err(invoke_err(err)),
        };
        order.push(id.clone());
        if let Some(reject) = output.get("reject") {
            return Ok(json!({ "order": order, "reject": reject }));
        }
        if let Some(contribute) = output.get("contribute") {
            if let Some(map) = context.as_object_mut() {
                map.insert(id, contribute.clone());
            }
        }
    }
    Ok(json!({ "order": order, "context": context }))
}

pub(crate) fn match_route<'a>(
    plugin: &'a CachedPlugin,
    surface: &str,
    method: &str,
    rest: &str,
) -> Option<&'a crate::manifest::RouteDecl> {
    let path = if rest.starts_with('/') {
        rest.to_string()
    } else {
        format!("/{rest}")
    };
    plugin.manifest.routes.iter().find(|route| {
        route.surface == surface && route.method.eq_ignore_ascii_case(method) && route.path == path
    })
}

pub(crate) async fn handle_route(
    host: &HostInner,
    tenant: &TenantContext,
    plugin_id: &str,
    surface: &str,
    method: &str,
    rest: &str,
    body: Option<Value>,
) -> Result<Value, PluginInvokeError> {
    let plugin = plugin_of(host, plugin_id).ok_or_else(|| PluginInvokeError {
        code: "record_not_found",
        message: "plugin was not found".into(),
    })?;
    let gate = policy::gate_call(host, tenant, plugin_id)
        .await
        .map_err(invoke_err)?;
    if gate == policy::CallGate::Absent {
        return Err(PluginInvokeError {
            code: "record_not_found",
            message: "plugin was not found".into(),
        });
    }
    if gate == policy::CallGate::Blocked {
        match blocked_policy(host, plugin_id, "route").await? {
            None => return Ok(json!({ "status": 204, "body": Value::Null })),
            Some(_) => {
                return Err(PluginInvokeError {
                    code: "plugin_unavailable",
                    message: "plugin is suspended".into(),
                });
            }
        }
    }
    let route = match_route(&plugin, surface, method, rest).ok_or_else(|| PluginInvokeError {
        code: "route_not_found",
        message: "plugin route was not found".into(),
    })?;
    let request = json!({
        "route_id": route.id,
        "method": method,
        "path_params": [],
        "query": [],
        "headers": [],
        "body": body.map(|value| value.to_string()),
    });
    let db = ecom_kernel::Db::new(host.pool.clone());
    let tx = db.begin(tenant).await.map_err(|e| PluginInvokeError {
        code: "plugin_unavailable",
        message: e.to_string(),
    })?;
    let slot = Arc::new(tokio::sync::Mutex::new(Some(tx)));
    let called = ROUTE_TX
        .scope(
            slot.clone(),
            call_plugin(host, tenant, &plugin, "route-handler", "handle", &[request]),
        )
        .await;
    let tx = slot.lock().await.take().ok_or_else(|| PluginInvokeError {
        code: "plugin_unavailable",
        message: "plugin route transaction was lost".into(),
    })?;
    // Finish the route transaction before the breaker write. SQLite has one
    // connection, and a breaker update started while that transaction is open waits.
    let commit_route = match &called {
        Ok(_) => true,
        Err(err) if policy::normal_outcome(err.code) => false,
        Err(_) => decide(host, plugin_id, "route").await.policy == "skip",
    };
    if commit_route {
        tx.commit().await.map_err(|e| PluginInvokeError {
            code: "plugin_unavailable",
            message: e.to_string(),
        })?;
    } else {
        let _ = tx.rollback().await;
    }
    let response = match after_call(host, tenant, plugin_id, "route", called).await {
        Ok(Some(response)) => response,
        Ok(None) => json!({ "status": 204, "body": Value::Null }),
        Err(err) => return Err(invoke_err(err)),
    };
    Ok(json!({
        "status": response.get("status").cloned().unwrap_or(json!(200)),
        "body": response.get("body").cloned().unwrap_or(Value::Null),
        "permission": route.permission,
        "access": route.access.clone().unwrap_or_else(|| "customer".into()),
    }))
}

pub(crate) async fn run_job(
    host: &HostInner,
    tenant: &TenantContext,
    payload: &Value,
) -> Result<Value, PluginInvokeError> {
    let plugin_id = payload
        .get("plugin")
        .and_then(Value::as_str)
        .ok_or_else(|| PluginInvokeError {
            code: "invalid",
            message: "plugin job is missing plugin".into(),
        })?;
    let name = payload
        .get("job")
        .and_then(Value::as_str)
        .ok_or_else(|| PluginInvokeError {
            code: "invalid",
            message: "plugin job is missing job".into(),
        })?;
    let plugin = plugin_of(host, plugin_id).ok_or_else(|| PluginInvokeError {
        code: "plugin_unavailable",
        message: "plugin is unavailable".into(),
    })?;
    if !plugin.manifest.jobs.iter().any(|job| job.name == name) {
        return Err(PluginInvokeError {
            code: "invalid",
            message: "job is not declared".into(),
        });
    }
    let gate = policy::gate_call(host, tenant, plugin_id)
        .await
        .map_err(invoke_err)?;
    if gate == policy::CallGate::Absent {
        return Err(PluginInvokeError {
            code: "plugin_unavailable",
            message: "plugin is not enabled".into(),
        });
    }
    if gate == policy::CallGate::Blocked {
        match blocked_policy(host, plugin_id, "job").await? {
            None => return Ok(json!("skipped")),
            Some(_) => {
                return Err(PluginInvokeError {
                    code: "plugin_unavailable",
                    message: "plugin is suspended".into(),
                });
            }
        }
    }
    let job_id = payload
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && *id != "job")
        .ok_or_else(|| PluginInvokeError {
            code: "invalid",
            message: "plugin job is missing id".into(),
        })?;
    let job = json!({
        "id": job_id,
        "name": name,
        "payload": payload.get("payload").cloned().unwrap_or(json!({})).to_string(),
        "checkpoint": null,
        "scheduled": false,
    });
    match after_call(
        host,
        tenant,
        plugin_id,
        "job",
        call_plugin(host, tenant, &plugin, "job-runner", "run", &[job]).await,
    )
    .await
    {
        Ok(Some(value)) => Ok(value),
        Ok(None) => Ok(json!("skipped")),
        Err(err) => Err(invoke_err(err)),
    }
}

pub(crate) async fn compute_calculator(
    host: &HostInner,
    tenant: &TenantContext,
    plugin_id: &str,
    key: &str,
    purchase: Value,
) -> Result<Value, PluginInvokeError> {
    compute_calculator_with_fallback(host, tenant, plugin_id, key, purchase, true).await
}

async fn compute_calculator_with_fallback(
    host: &HostInner,
    tenant: &TenantContext,
    plugin_id: &str,
    key: &str,
    purchase: Value,
    allow_fallback: bool,
) -> Result<Value, PluginInvokeError> {
    let plugin = plugin_of(host, plugin_id).ok_or_else(|| PluginInvokeError {
        code: "plugin_unavailable",
        message: "plugin is unavailable".into(),
    })?;
    let declared_point = plugin
        .manifest
        .extensions
        .iter()
        .find(|ext| ext.point.starts_with("calculator:") && ext.key == key)
        .map(|ext| ext.point.clone())
        .unwrap_or_else(|| format!("calculator:{key}"));
    let gate = policy::gate_call(host, tenant, plugin_id)
        .await
        .map_err(invoke_err)?;
    if gate == policy::CallGate::Absent {
        return Err(PluginInvokeError {
            code: "plugin_unavailable",
            message: "plugin is unavailable".into(),
        });
    }
    if gate == policy::CallGate::Blocked {
        match blocked_policy(host, plugin_id, &declared_point).await? {
            None => return Ok(json!([])),
            Some(decided) if allow_fallback => {
                return calculator_fallback(host, tenant, plugin_id, key, purchase, &decided).await;
            }
            Some(_) => {
                return Err(PluginInvokeError {
                    code: "plugin_unavailable",
                    message: "calculator fallback is unavailable".into(),
                });
            }
        }
    }
    let declared = plugin
        .manifest
        .extensions
        .iter()
        .any(|ext| ext.point.starts_with("calculator:") && ext.key == key);
    if !declared {
        return Err(PluginInvokeError {
            code: "invalid",
            message: "calculator is not declared".into(),
        });
    }
    let request = json!([{
        "binding": { "key": key, "config": "{}" },
        "target": { "purchase": purchase },
    }]);
    let point = plugin
        .manifest
        .extensions
        .iter()
        .find(|ext| ext.point.starts_with("calculator:") && ext.key == key)
        .map(|ext| ext.point.clone())
        .unwrap_or_else(|| format!("calculator:{key}"));
    match after_call(
        host,
        tenant,
        plugin_id,
        &point,
        call_plugin_binding(
            host,
            tenant,
            &plugin,
            "calculator",
            "compute",
            &[request],
            key,
        )
        .await,
    )
    .await
    {
        Ok(Some(results)) => Ok(results),
        Ok(None) => Ok(json!([])),
        Err(err) => {
            let decided = decide(host, plugin_id, &point).await;
            if allow_fallback && decided.policy == "fallback" {
                return calculator_fallback(host, tenant, plugin_id, key, purchase, &decided).await;
            }
            if !allow_fallback {
                return Err(PluginInvokeError {
                    code: "plugin_unavailable",
                    message: "calculator fallback is unavailable".into(),
                });
            }
            Err(invoke_err(err))
        }
    }
}

async fn calculator_fallback(
    host: &HostInner,
    tenant: &TenantContext,
    plugin_id: &str,
    key: &str,
    purchase: Value,
    decided: &EffectivePolicy,
) -> Result<Value, PluginInvokeError> {
    let (fallback_plugin, fallback_key) = if let Some(reference) = decided.fallback_ref.as_deref() {
        match reference.split_once(':') {
            Some((plugin, key)) => (plugin.to_string(), key.to_string()),
            None => (reference.to_string(), key.to_string()),
        }
    } else {
        snapshot_plugins(host, &pinned(host))
            .into_iter()
            .find(|(id, plugin)| {
                id != plugin_id
                    && plugin.manifest.extensions.iter().any(|ext| {
                        ext.point == "calculator:shipping" || ext.point.starts_with("calculator:")
                    })
            })
            .map(|(id, plugin)| {
                let key = plugin
                    .manifest
                    .extensions
                    .iter()
                    .find(|ext| ext.point.starts_with("calculator:"))
                    .map(|ext| ext.key.clone())
                    .unwrap_or_else(|| "default".into());
                (id, key)
            })
            .ok_or_else(|| PluginInvokeError {
                code: "plugin_unavailable",
                message: "calculator fallback is unavailable".into(),
            })?
    };
    if fallback_plugin == plugin_id && fallback_key == key {
        return Err(PluginInvokeError {
            code: "plugin_unavailable",
            message: "calculator fallback is unavailable".into(),
        });
    }
    match Box::pin(compute_calculator_with_fallback(
        host,
        tenant,
        &fallback_plugin,
        &fallback_key,
        purchase,
        false,
    ))
    .await
    {
        Ok(value) => Ok(value),
        Err(_) => Err(PluginInvokeError {
            code: "plugin_unavailable",
            message: "calculator fallback is unavailable".into(),
        }),
    }
}

pub(crate) async fn checkout_requirements(
    host: &HostInner,
    tenant: &TenantContext,
    cart: Value,
    completing: bool,
) -> Result<Vec<Value>, PluginInvokeError> {
    let mut out = Vec::new();
    let mut plugins: Vec<(String, CachedPlugin)> = snapshot_plugins(host, &pinned(host))
        .into_iter()
        .filter(|(_, plugin)| {
            plugin
                .manifest
                .extensions
                .iter()
                .any(|ext| ext.point == "checkout_requirement")
        })
        .collect();
    plugins.sort_by(|a, b| a.0.cmp(&b.0));
    for (id, plugin) in plugins {
        if let Some(enabled) = ecom_kernel::current_enabled_plugins() {
            if !enabled.iter().any(|plugin| plugin == &id) {
                let gate = policy::gate_call(host, tenant, &id)
                    .await
                    .map_err(invoke_err)?;
                if gate == policy::CallGate::Absent || gate == policy::CallGate::Proceed {
                    continue;
                }
                if gate == policy::CallGate::Blocked {
                    match blocked_policy(host, &id, "checkout_requirement").await? {
                        None => continue,
                        Some(_) => {
                            return Err(PluginInvokeError {
                                code: "plugin_unavailable",
                                message: "plugin is suspended".into(),
                            });
                        }
                    }
                }
            }
        } else {
            let gate = policy::gate_call(host, tenant, &id)
                .await
                .map_err(invoke_err)?;
            if gate == policy::CallGate::Absent {
                continue;
            }
            if gate == policy::CallGate::Blocked {
                match blocked_policy(host, &id, "checkout_requirement").await? {
                    None => continue,
                    Some(_) => {
                        return Err(PluginInvokeError {
                            code: "plugin_unavailable",
                            message: "plugin is suspended".into(),
                        });
                    }
                }
            }
        }
        let binding = json!({ "key": "default", "config": "{}" });
        let rows = match after_call(
            host,
            tenant,
            &id,
            "checkout_requirement",
            call_plugin(
                host,
                tenant,
                &plugin,
                "checkout-requirement",
                "evaluate",
                &[binding, cart.clone(), json!(completing)],
            )
            .await,
        )
        .await
        {
            Ok(Some(rows)) => rows,
            Ok(None) => continue,
            Err(err) => return Err(invoke_err(err)),
        };
        let Some(rows) = rows.as_array() else {
            continue;
        };
        for row in rows {
            let satisfied = row
                .get("satisfied")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if satisfied {
                continue;
            }
            let code = row
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("required");
            out.push(json!({
                "step": row.get("step").and_then(Value::as_str).unwrap_or("confirm"),
                "code": format!("{id}.{code}"),
                "message": row.get("message").cloned().unwrap_or(Value::Null),
            }));
        }
    }
    Ok(out)
}

pub(crate) async fn admin_permission_keys(host: &HostInner, tenant: &TenantContext) -> Vec<String> {
    let mut keys = Vec::new();
    for (id, plugin) in snapshot_plugins(host, &pinned(host)) {
        if !store_enabled(host, tenant, &id).await.unwrap_or(false) {
            continue;
        }
        for permission in &plugin.manifest.permissions {
            keys.push(format!("read_{}", permission.scope));
            if permission.write {
                keys.push(format!("write_{}", permission.scope));
            }
        }
        for route in &plugin.manifest.routes {
            if let Some(permission) = &route.permission {
                keys.push(permission.clone());
            }
        }
    }
    keys
}

pub(crate) fn route_permission(
    host: &HostInner,
    plugin_id: &str,
    surface: &str,
    method: &str,
    rest: &str,
) -> Option<String> {
    let plugin = plugin_of(host, plugin_id)?;
    match_route(&plugin, surface, method, rest).and_then(|route| route.permission.clone())
}

pub(crate) fn route_access(
    host: &HostInner,
    plugin_id: &str,
    surface: &str,
    method: &str,
    rest: &str,
) -> Option<String> {
    let plugin = plugin_of(host, plugin_id)?;
    let route = match_route(&plugin, surface, method, rest)?;
    Some(route.access.clone().unwrap_or_else(|| "customer".into()))
}
