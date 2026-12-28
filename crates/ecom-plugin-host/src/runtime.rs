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
        Ok(Self { engine, linker })
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub fn compile(&self, wasm: &[u8]) -> Result<InstancePre<CallState>, HostError> {
        let component = Component::from_binary(&self.engine, wasm)
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        self.linker
            .instantiate_pre(&component)
            .map_err(|e| HostError::new("invalid_package", e.to_string()))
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
