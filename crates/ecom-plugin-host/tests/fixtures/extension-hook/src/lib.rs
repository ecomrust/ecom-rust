use ecom_plugin_sdk::prelude::*;

struct FixtureHook;

impl Plugin for FixtureHook {}

impl Hook for FixtureHook {
    fn run(_ctx: CallContext, _input: HookInput) -> Result<HookOutput, PluginError> {
        Ok(HookOutput::Proceed)
    }
}

ecom_plugin_sdk::export_plugin!(FixtureHook);
