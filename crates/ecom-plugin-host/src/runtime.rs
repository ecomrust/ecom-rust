use crate::error::HostError;
use std::thread;
use std::time::Duration;
use wasmtime::component::{Component, InstancePre, Linker, Val};
use wasmtime::{Config, Engine, PoolingAllocationConfig, Store};
use wasmtime_wasi::{ResourceTable, WasiCtx, WasiCtxView, WasiView};

pub struct CallState {
    wasi: WasiCtx,
    table: ResourceTable,
}

impl WasiView for CallState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

#[derive(Clone)]
pub struct Runtime {
    engine: Engine,
    linker: Linker<CallState>,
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
        Ok(Self {
            engine,
            linker,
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
        let mut store = fresh_store(&self.engine)?;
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

    pub async fn invoke_payment(
        &self,
        pre: &InstancePre<CallState>,
        store_id: &str,
        provider_key: &str,
        operation: &str,
        input: &serde_json::Value,
    ) -> Result<String, HostError> {
        let mut store = fresh_store(&self.engine)?;
        let instance = pre
            .instantiate_async(&mut store)
            .await
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
        let payment = instance
            .get_export_index(&mut store, None, "ecom:plugin/payment-provider@1.0.0")
            .ok_or_else(|| {
                HostError::new("plugin_unavailable", "missing payment-provider export")
            })?;
        let func_index = instance
            .get_export_index(&mut store, Some(&payment), operation)
            .ok_or_else(|| {
                HostError::new(
                    "plugin_unavailable",
                    format!("missing payment-provider.{operation}"),
                )
            })?;
        let func = instance.get_func(&mut store, &func_index).ok_or_else(|| {
            HostError::new(
                "plugin_unavailable",
                format!("missing payment-provider.{operation}"),
            )
        })?;
        let ctx = call_context(store_id, input);
        let binding = binding(provider_key, input);
        let params = match operation {
            "available" => vec![ctx, binding, purchase(input)],
            "authorize" | "charge" => vec![ctx, binding, charge_request(input)],
            other => {
                return Err(HostError::new(
                    "plugin_unavailable",
                    format!("unsupported payment operation {other}"),
                ));
            }
        };
        let mut results = [Val::Bool(false)];
        if let Err(err) = func.call_async(&mut store, &params, &mut results).await {
            // A trap or timeout on a money-moving call is unknown, not failed.
            if matches!(operation, "authorize" | "charge") {
                return Ok(unknown_json());
            }
            return Err(HostError::new("plugin_unavailable", err.to_string()));
        }
        payment_result_json(&results[0])
    }
}

fn unknown_json() -> String {
    serde_json::json!({
        "outcome": "unknown",
        "reference": null,
        "test": true,
        "provider_data": "{}",
    })
    .to_string()
}

fn payment_result_json(value: &Val) -> Result<String, HostError> {
    match value {
        Val::Result(Ok(Some(payload))) => match payload.as_ref() {
            Val::Bool(available) => Ok(serde_json::json!({ "available": available }).to_string()),
            record => Ok(record_to_json(record).to_string()),
        },
        Val::Result(Ok(None)) => Ok(serde_json::json!({ "available": true }).to_string()),
        Val::Result(Err(err)) => Err(HostError::new(
            "plugin_unavailable",
            format!("payment provider error {err:?}"),
        )),
        other => Err(HostError::new(
            "plugin_unavailable",
            format!("unexpected payment result {other:?}"),
        )),
    }
}

fn record_to_json(value: &Val) -> serde_json::Value {
    match value {
        Val::Record(fields) => {
            let mut map = serde_json::Map::new();
            for (name, field) in fields {
                map.insert(name.replace('-', "_"), record_to_json(field));
            }
            serde_json::Value::Object(map)
        }
        Val::Option(Some(inner)) => record_to_json(inner),
        Val::Option(None) => serde_json::Value::Null,
        Val::Enum(name) => serde_json::Value::String(name.clone()),
        Val::String(text) => serde_json::Value::String(text.clone()),
        Val::Bool(flag) => serde_json::Value::Bool(*flag),
        other => serde_json::Value::String(format!("{other:?}")),
    }
}

fn none() -> Val {
    Val::Option(None)
}

fn some_string(value: &str) -> Val {
    Val::Option(Some(Box::new(Val::String(value.to_string()))))
}

fn money(amount: &str, currency: &str) -> Val {
    Val::Record(vec![
        ("amount".into(), Val::String(amount.to_string())),
        ("currency".into(), Val::String(currency.to_string())),
    ])
}

fn call_context(store_id: &str, input: &serde_json::Value) -> Val {
    let currency = input
        .get("currency")
        .and_then(|v| v.as_str())
        .unwrap_or("USD");
    Val::Record(vec![
        ("store-id".into(), Val::String(store_id.to_string())),
        ("surface".into(), Val::Enum("store".into())),
        (
            "actor".into(),
            Val::Record(vec![
                ("kind".into(), Val::Enum("guest".into())),
                ("id".into(), none()),
                ("seller-id".into(), none()),
                ("company-id".into(), none()),
            ]),
        ),
        ("locale".into(), Val::String("en".into())),
        ("currency".into(), Val::String(currency.to_string())),
        ("channel-id".into(), none()),
        ("market-id".into(), none()),
        ("trace-id".into(), Val::String("payment".into())),
        (
            "idempotency-key".into(),
            Val::String(
                input
                    .get("payment_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("payment")
                    .to_string(),
            ),
        ),
        ("deadline".into(), Val::S64(0)),
        ("attempt".into(), Val::U32(1)),
    ])
}

fn binding(provider_key: &str, input: &serde_json::Value) -> Val {
    let config = input.get("config").and_then(|v| v.as_str()).unwrap_or("{}");
    Val::Record(vec![
        ("key".into(), Val::String(provider_key.to_string())),
        ("owner-id".into(), none()),
        ("config".into(), Val::String(config.to_string())),
    ])
}

fn purchase(input: &serde_json::Value) -> Val {
    let currency = input
        .get("currency")
        .and_then(|v| v.as_str())
        .unwrap_or("USD");
    let amount = input
        .get("amount")
        .and_then(|v| v.as_str())
        .unwrap_or("0.00");
    let id = input
        .get("payment_id")
        .and_then(|v| v.as_str())
        .unwrap_or("purchase");
    let zero = money("0.00", currency);
    Val::Record(vec![
        ("id".into(), Val::String(id.to_string())),
        ("kind".into(), Val::Enum("cart".into())),
        ("number".into(), none()),
        ("customer-id".into(), none()),
        ("company-id".into(), none()),
        ("email".into(), none()),
        ("currency".into(), Val::String(currency.to_string())),
        ("market-id".into(), none()),
        ("channel-id".into(), none()),
        ("billing-address".into(), none()),
        ("shipping-address".into(), none()),
        ("lines".into(), Val::List(Vec::new())),
        ("item-total".into(), money(amount, currency)),
        ("discount-total".into(), zero.clone()),
        ("shipping-total".into(), zero.clone()),
        ("tax-total".into(), zero),
        ("total".into(), money(amount, currency)),
        ("custom-fields".into(), Val::String("{}".into())),
        ("metadata".into(), Val::String("{}".into())),
    ])
}

fn charge_request(input: &serde_json::Value) -> Val {
    let currency = input
        .get("currency")
        .and_then(|v| v.as_str())
        .unwrap_or("USD");
    let amount = input
        .get("amount")
        .and_then(|v| v.as_str())
        .unwrap_or("0.00");
    let payment_id = input
        .get("payment_id")
        .and_then(|v| v.as_str())
        .unwrap_or("payment");
    let payment_number = input
        .get("payment_number")
        .and_then(|v| v.as_str())
        .unwrap_or(payment_id);
    let provider_data = input
        .get("provider_data")
        .map(|v| match v {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .unwrap_or_else(|| "{}".into());
    let initiator = input
        .get("initiator")
        .and_then(|v| v.as_str())
        .unwrap_or("customer");
    Val::Record(vec![
        ("payment-id".into(), Val::String(payment_id.to_string())),
        (
            "payment-number".into(),
            Val::String(payment_number.to_string()),
        ),
        ("amount".into(), money(amount, currency)),
        ("source".into(), none()),
        ("purchase".into(), purchase(input)),
        ("initiator".into(), Val::Enum(initiator.to_string())),
        (
            "client-ip".into(),
            input
                .get("client_ip")
                .and_then(|v| v.as_str())
                .map(some_string)
                .unwrap_or_else(none),
        ),
        ("provider-data".into(), Val::String(provider_data)),
    ])
}

fn fresh_store(engine: &Engine) -> Result<Store<CallState>, HostError> {
    let mut wasi = WasiCtx::builder();
    wasi.allow_tcp(false);
    wasi.allow_udp(false);
    wasi.allow_ip_name_lookup(false);
    let mut store = Store::new(
        engine,
        CallState {
            wasi: wasi.build(),
            table: ResourceTable::new(),
        },
    );
    store
        .set_fuel(50_000_000)
        .map_err(|e| HostError::new("self_test_failed", e.to_string()))?;
    store.set_epoch_deadline(50);
    store.epoch_deadline_trap();
    Ok(store)
}
