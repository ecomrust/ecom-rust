use ecom_plugin_sdk::prelude::*;

struct TrapHook;

impl Plugin for TrapHook {}

impl Hook for TrapHook {
    fn run(_ctx: CallContext, input: HookInput) -> Result<HookOutput, PluginError> {
        if input.payload.contains("deny") {
            let _ = ecom_plugin_sdk::ecom::plugin::http::send(
                &ecom_plugin_sdk::ecom::plugin::http::Request {
                    method: "GET".into(),
                    url: "https://example.com/".into(),
                    headers: Vec::new(),
                    body: None,
                    timeout_ms: None,
                },
            );
        }
        if input.payload.contains("grow") {
            let mut bytes = Vec::new();
            bytes.resize(80 * 1024 * 1024, 1u8);
            std::hint::black_box(&bytes);
        }
        if input.payload.contains("trap") || input.payload.contains("deny") {
            panic!("plugin trap");
        }
        Ok(HookOutput::Proceed)
    }
}

ecom_plugin_sdk::export_plugin!(TrapHook);
