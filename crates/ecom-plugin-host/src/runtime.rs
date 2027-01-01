use crate::convert::{argument, plugin_error, to_json, to_val};
use crate::error::HostError;
use crate::imports::{Call, bindings, call_context, now_ms};
use crate::manifest::Manifest;
use crate::outbound::HostConfig;
use ecom_kernel::{CoreServices, ProviderCall, TenantContext};
use serde_json::{Value, json};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};
use wasmtime::component::{Component, HasSelf, InstancePre, Linker, Val};
use wasmtime::{
    Cache, CacheConfig, Config, Engine, PoolingAllocationConfig, Store, StoreLimits,
    StoreLimitsBuilder,
};
use wasmtime_wasi::{ResourceTable, WasiCtx, WasiCtxView, WasiView};

pub struct CallState {
    wasi: WasiCtx,
    table: ResourceTable,
    pub(crate) call: Option<Call>,
    limits: StoreLimits,
}

impl WasiView for CallState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// Settings and core services shared by every call of one runtime.
#[derive(Clone, Default)]
pub(crate) struct Services {
    inner: Arc<RwLock<(Arc<HostConfig>, Option<Arc<dyn CoreServices>>)>>,
}

impl Services {
    pub fn config(&self) -> Arc<HostConfig> {
        self.inner.read().expect("host services").0.clone()
    }

    pub fn core(&self) -> Option<Arc<dyn CoreServices>> {
        self.inner.read().expect("host services").1.clone()
    }

    pub fn set_config(&self, config: HostConfig) {
        self.inner.write().expect("host services").0 = Arc::new(config);
    }

    pub fn set_core(&self, core: Arc<dyn CoreServices>) {
        self.inner.write().expect("host services").1 = Some(core);
    }
}

/// The WIT interface prefix of a provider contract.
pub(crate) fn contract_name(contract: &str) -> Option<&'static str> {
    match contract.replace('_', "-").as_str() {
        "payment" => Some("payment"),
        "tax" => Some("tax"),
        "delivery-rate" => Some("delivery-rate"),
        "email-delivery" => Some("email-delivery"),
        "pricing" => Some("pricing"),
        "inventory" => Some("inventory"),
        "search" => Some("search"),
        _ => None,
    }
}

fn budget(contract: &str) -> Duration {
    Duration::from_secs(if matches!(contract, "payment" | "email-delivery") {
        10
    } else {
        2
    })
}

fn moves_money(contract: &str, operation: &str) -> bool {
    contract == "payment"
        && matches!(
            operation,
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

fn unavailable(message: impl Into<String>) -> HostError {
    HostError::new("plugin_unavailable", message)
}

#[derive(Clone)]
pub struct Runtime {
    engine: Engine,
    linker: Linker<CallState>,
    pub(crate) services: Services,
    #[cfg(test)]
    pub compiles: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Runtime {
    pub fn new() -> Result<Self, HostError> {
        let mut config = Config::new();
        config.wasm_component_model(true);
        config.consume_fuel(true);
        config.epoch_interruption(true);
        config.cranelift_nan_canonicalization(true);
        config.allocation_strategy(PoolingAllocationConfig::default());
        // Disk cache is keyed by engine config, Wasmtime version, and component bytes.
        // A cache miss still compiles; Host, Store, fuel, and epoch stay per process.
        if let Ok(cache) = Cache::new(CacheConfig::new()) {
            config.cache(Some(cache));
        }

        let engine =
            Engine::new(&config).map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let ticker = engine.clone();
        thread::Builder::new()
            .name("ecom-plugin-epoch".into())
            .spawn(move || {
                loop {
                    thread::sleep(Duration::from_millis(10));
                    ticker.increment_epoch();
                }
            })
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;

        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        bindings::Host_::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        Ok(Self {
            engine,
            linker,
            services: Services::default(),
            #[cfg(test)]
            compiles: Default::default(),
        })
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Compiles off the async workers, which would otherwise stall for the whole compile.
    pub async fn compile(&self, wasm: &[u8]) -> Result<InstancePre<CallState>, HostError> {
        #[cfg(test)]
        self.compiles
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let runtime = self.clone();
        let wasm = wasm.to_vec();
        tokio::task::spawn_blocking(move || {
            let component = Component::from_binary(&runtime.engine, &wasm)
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            runtime
                .linker
                .instantiate_pre(&component)
                .map_err(|e| HostError::new("invalid_package", e.to_string()))
        })
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?
    }

    pub async fn self_test(&self, pre: &InstancePre<CallState>) -> Result<(), HostError> {
        let mut store = fresh_store(&self.engine, Duration::from_millis(500))?;
        let instance = pre
            .instantiate_async(&mut store)
            .await
            .map_err(|e| HostError::new("self_test_failed", e.to_string()))?;
        let lifecycle = instance
            .get_export_index(&mut store, None, "ecom:plugin/lifecycle@1.0.0")
            .ok_or_else(|| HostError::new("self_test_failed", "missing lifecycle export"))?;
        let func_index = instance
            .get_export_index(&mut store, Some(&lifecycle), "self-test")
            .ok_or_else(|| HostError::new("self_test_failed", "missing lifecycle.self-test"))?;
        let func = instance
            .get_func(&mut store, &func_index)
            .ok_or_else(|| HostError::new("self_test_failed", "missing lifecycle.self-test"))?;
        let mut results = [Val::Bool(false)];
        func.call_async(&mut store, &[], &mut results)
            .await
            .map_err(|e| HostError::new("self_test_failed", e.to_string()))?;
        match &results[0] {
            Val::Result(Ok(_)) => Ok(()),
            Val::Result(Err(_)) => {
                Err(HostError::new("self_test_failed", "guest self-test failed"))
            }
            other => Err(HostError::new(
                "self_test_failed",
                format!("unexpected self-test result {other:?}"),
            )),
        }
    }

    pub(crate) async fn invoke(
        &self,
        pre: &InstancePre<CallState>,
        manifest: Arc<Manifest>,
        grants: Arc<Vec<(String, String)>>,
        contract: &'static str,
        provider: &str,
        tenant: &TenantContext,
        request: ProviderCall,
        pool: ecom_db::Pool,
    ) -> Result<Value, HostError> {
        let limit = budget(contract);
        let operation = request.operation.replace('_', "-");
        let mut store = fresh_store(&self.engine, limit)?;
        let currency = find_currency(&request.payload).unwrap_or("USD");
        let context = call_context(
            &tenant.store_id().to_string(),
            currency,
            contract,
            &request.idempotency_key,
            now_ms() + limit.as_millis() as i64,
        );
        let config = match request.config {
            Value::Null => json!({}),
            Value::String(text) => serde_json::from_str(&text)
                .map_err(|_| HostError::new("invalid", "provider config is not JSON"))?,
            other => other,
        };
        let binding = Val::Record(vec![
            ("key".into(), Val::String(provider.to_string())),
            (
                "owner-id".into(),
                Val::Option(request.owner_id.clone().map(|id| Box::new(Val::String(id)))),
            ),
            ("config".into(), Val::String(config.to_string())),
        ]);
        let ctx = context_val(&context);
        store.data_mut().call = Some(Call {
            tenant: tenant.clone(),
            manifest,
            grants,
            contract,
            provider: provider.to_string(),
            owner_id: request.owner_id,
            config,
            context,
            deadline: Instant::now() + limit,
            services: self.services.clone(),
            http_requests: 0,
            smtp_sends: 0,
            secrets_seen: Vec::new(),
            pool,
        });

        let instance = pre
            .instantiate_async(&mut store)
            .await
            .map_err(|e| unavailable(e.to_string()))?;
        let interface = format!("ecom:plugin/{contract}-provider@1.0.0");
        let export = instance
            .get_export_index(&mut store, None, &interface)
            .ok_or_else(|| unavailable(format!("missing {contract}-provider export")))?;
        let missing = || unavailable(format!("missing {contract}-provider.{operation}"));
        let index = instance
            .get_export_index(&mut store, Some(&export), &operation)
            .ok_or_else(missing)?;
        let func = instance.get_func(&mut store, &index).ok_or_else(missing)?;

        let ty = func.ty(&store);
        let mut params = Vec::new();
        let mut extra = Vec::new();
        for (position, (name, param)) in ty.params().enumerate() {
            match (position, name) {
                (0, "ctx") => params.push(ctx.clone()),
                (1, "binding") => params.push(binding.clone()),
                _ => extra.push((name.to_string(), param)),
            }
        }
        for (name, param) in &extra {
            let value = if extra.len() == 1 {
                &request.payload
            } else {
                argument(&request.payload, name, param)?
            };
            params.push(to_val(param, value, &binding)?);
        }

        let mut results = [Val::Bool(false)];
        let outcome =
            tokio::time::timeout(limit, func.call_async(&mut store, &params, &mut results)).await;
        let call = store.data().call.as_ref().expect("provider call");
        let redact = |message: String| call.redact(message);
        let failure = match outcome {
            Ok(Ok(())) => None,
            Ok(Err(err)) => Some(redact(err.to_string())),
            Err(_) => Some("provider call timed out".to_string()),
        };
        if let Some(message) = failure {
            // A trap or timeout on a money-moving call leaves the outcome unknown.
            if moves_money(contract, &operation) {
                return Err(HostError::new("ambiguous", message));
            }
            return Err(unavailable(message));
        }
        match &results[0] {
            Val::Result(Ok(Some(value))) => Ok(to_json(value)),
            Val::Result(Ok(None)) => Ok(Value::Null),
            Val::Result(Err(Some(err))) => Err(plugin_error(err, &redact)),
            Val::Result(Err(None)) => Err(unavailable("unexpected provider error")),
            other => Ok(to_json(other)),
        }
    }

    /// Refuses a package whose declared points are missing from the component.
    pub async fn require_exports(
        &self,
        pre: &InstancePre<CallState>,
        manifest: &Manifest,
    ) -> Result<(), HostError> {
        let needed = manifest.required_exports();
        if needed.is_empty() {
            return Ok(());
        }
        let mut store = fresh_store(&self.engine, Duration::from_millis(500))?;
        let instance = pre
            .instantiate_async(&mut store)
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        for name in needed {
            let interface = format!("ecom:plugin/{name}@1.0.0");
            if instance
                .get_export_index(&mut store, None, &interface)
                .is_none()
            {
                return Err(HostError::new(
                    "invalid_package",
                    format!("manifest declares {name} without that export"),
                ));
            }
        }
        Ok(())
    }

    pub(crate) async fn call_guest(
        &self,
        pre: &InstancePre<CallState>,
        manifest: Arc<Manifest>,
        grants: Arc<Vec<(String, String)>>,
        tenant: &TenantContext,
        interface: &str,
        function: &str,
        args: &[Value],
        pool: ecom_db::Pool,
        binding_key: &str,
    ) -> Result<Value, HostError> {
        let limit = Duration::from_secs(2);
        let mut store = fresh_store(&self.engine, limit)?;
        let mut context = call_context(
            &tenant.store_id().to_string(),
            "USD",
            interface,
            function,
            now_ms() + limit.as_millis() as i64,
        );
        crate::imports::apply_plugin_call(&mut context);
        let ctx = context_val(&context);
        store.data_mut().call = Some(Call {
            tenant: tenant.clone(),
            manifest,
            grants,
            contract: "extension",
            provider: function.to_string(),
            owner_id: None,
            config: json!({}),
            context,
            deadline: Instant::now() + limit,
            services: self.services.clone(),
            http_requests: 0,
            smtp_sends: 0,
            secrets_seen: Vec::new(),
            pool,
        });
        let instance = pre
            .instantiate_async(&mut store)
            .await
            .map_err(|e| unavailable(e.to_string()))?;
        let export_name = format!("ecom:plugin/{interface}@1.0.0");
        let export = instance
            .get_export_index(&mut store, None, &export_name)
            .ok_or_else(|| unavailable(format!("missing {interface} export")))?;
        let missing = || unavailable(format!("missing {interface}.{function}"));
        let index = instance
            .get_export_index(&mut store, Some(&export), function)
            .ok_or_else(missing)?;
        let func = instance.get_func(&mut store, &index).ok_or_else(missing)?;
        let ty = func.ty(&store);
        let binding = Val::Record(vec![
            ("key".into(), Val::String(binding_key.to_string())),
            ("owner-id".into(), Val::Option(None)),
            ("config".into(), Val::String("{}".into())),
        ]);
        let mut params = Vec::new();
        let mut arg_at = 0usize;
        for (position, (name, param)) in ty.params().enumerate() {
            if position == 0 && name == "ctx" {
                params.push(ctx.clone());
                continue;
            }
            let value = args.get(arg_at).cloned().unwrap_or(Value::Null);
            arg_at += 1;
            params.push(to_val(&param, &value, &binding)?);
        }
        let mut results = [Val::Bool(false)];
        let outcome =
            tokio::time::timeout(limit, func.call_async(&mut store, &params, &mut results)).await;
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return Err(unavailable(err.to_string())),
            Err(_) => return Err(unavailable("plugin call timed out")),
        }
        match &results[0] {
            Val::Result(Ok(Some(value))) => Ok(to_json(value)),
            Val::Result(Ok(None)) => Ok(Value::Null),
            Val::Result(Err(Some(err))) => Err(plugin_error(err, &|message| message)),
            Val::Bool(flag) => Ok(Value::Bool(*flag)),
            other => Ok(to_json(other)),
        }
    }
}

fn find_currency(value: &Value) -> Option<&str> {
    match value {
        Value::Object(map) => map
            .get("currency")
            .and_then(Value::as_str)
            .or_else(|| map.values().find_map(find_currency)),
        Value::Array(items) => items.iter().find_map(find_currency),
        _ => None,
    }
}

fn surface_name(surface: bindings::ecom::plugin::types::Surface) -> &'static str {
    use bindings::ecom::plugin::types::Surface;
    match surface {
        Surface::Store => "store",
        Surface::Admin => "admin",
        Surface::Seller => "seller",
        Surface::Webhook => "webhook",
        Surface::Job => "job",
        Surface::Cli => "cli",
        Surface::Plugin => "plugin",
    }
}

fn actor_name(kind: bindings::ecom::plugin::types::ActorKind) -> &'static str {
    use bindings::ecom::plugin::types::ActorKind;
    match kind {
        ActorKind::Anonymous => "anonymous",
        ActorKind::Guest => "guest",
        ActorKind::Customer => "customer",
        ActorKind::Staff => "staff",
        ActorKind::SellerUser => "seller-user",
        ActorKind::ApiKey => "api-key",
        ActorKind::Plugin => "plugin",
        ActorKind::System => "system",
    }
}

fn context_val(ctx: &bindings::ecom::plugin::types::CallContext) -> Val {
    let none = || Val::Option(None);
    let text = |value: &str| Val::String(value.to_string());
    Val::Record(vec![
        ("store-id".into(), text(&ctx.store_id)),
        (
            "surface".into(),
            Val::Enum(surface_name(ctx.surface).into()),
        ),
        (
            "actor".into(),
            Val::Record(vec![
                ("kind".into(), Val::Enum(actor_name(ctx.actor.kind).into())),
                (
                    "id".into(),
                    match &ctx.actor.id {
                        Some(id) => Val::Option(Some(Box::new(text(id)))),
                        None => none(),
                    },
                ),
                ("seller-id".into(), none()),
                ("company-id".into(), none()),
            ]),
        ),
        ("locale".into(), text(&ctx.locale)),
        ("currency".into(), text(&ctx.currency)),
        ("channel-id".into(), none()),
        ("market-id".into(), none()),
        ("trace-id".into(), text(&ctx.trace_id)),
        ("idempotency-key".into(), text(&ctx.idempotency_key)),
        ("deadline".into(), Val::S64(ctx.deadline)),
        ("attempt".into(), Val::U32(ctx.attempt)),
    ])
}

/// Builds the provider call for the legacy payment input shape.
pub(crate) fn legacy_payment_call(
    provider: &str,
    operation: &str,
    input: &Value,
) -> Result<ProviderCall, HostError> {
    let text = |key: &str, fallback: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(fallback)
            .to_string()
    };
    let currency = text("currency", "USD");
    let amount = text("amount", "0.00");
    let payment_id = text("payment_id", "payment");
    let money = |amount: &str| json!({"amount": amount, "currency": currency});
    let purchase = json!({
        "id": text("payment_id", "purchase"),
        "kind": "cart",
        "currency": currency,
        "lines": [],
        "item_total": money(&amount),
        "discount_total": money("0.00"),
        "shipping_total": money("0.00"),
        "tax_total": money("0.00"),
        "total": money(&amount),
        "custom_fields": "{}",
        "metadata": "{}",
    });
    let payload = match operation {
        "available" => purchase,
        "authorize" | "charge" => json!({
            "payment_id": payment_id,
            "payment_number": text("payment_number", &payment_id),
            "amount": money(&amount),
            "purchase": purchase,
            "initiator": text("initiator", "customer"),
            "client_ip": input.get("client_ip").and_then(Value::as_str),
            "provider_data": match input.get("provider_data") {
                Some(Value::String(data)) => data.clone(),
                Some(other) => other.to_string(),
                None => "{}".into(),
            },
        }),
        other => {
            return Err(unavailable(format!(
                "unsupported payment operation {other}"
            )));
        }
    };
    Ok(ProviderCall {
        contract: "payment".into(),
        provider: provider.into(),
        owner_id: None,
        config: json!(text("config", "{}")),
        operation: operation.into(),
        idempotency_key: payment_id,
        payload,
    })
}

fn fresh_store(engine: &Engine, limit: Duration) -> Result<Store<CallState>, HostError> {
    let mut wasi = WasiCtx::builder();
    wasi.allow_tcp(false);
    wasi.allow_udp(false);
    wasi.allow_ip_name_lookup(false);
    let mut store = Store::new(
        engine,
        CallState {
            wasi: wasi.build(),
            table: ResourceTable::new(),
            call: None,
            limits: StoreLimitsBuilder::new()
                .memory_size(64 * 1024 * 1024)
                .trap_on_grow_failure(true)
                .build(),
        },
    );
    store.limiter(|state| &mut state.limits);
    store
        .set_fuel(50_000_000)
        .map_err(|e| HostError::new("self_test_failed", e.to_string()))?;
    store.set_epoch_deadline((limit.as_millis() / 10) as u64);
    store.epoch_deadline_trap();
    Ok(store)
}
