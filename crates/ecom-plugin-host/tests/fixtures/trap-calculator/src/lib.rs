use ecom_plugin_sdk::prelude::*;

struct TrapCalculator;

impl Plugin for TrapCalculator {}

impl Calculator for TrapCalculator {
    fn supports_currency(_ctx: CallContext, _binding: Binding, _currency: String) -> bool {
        true
    }

    fn compute(
        _ctx: CallContext,
        _requests: Vec<CalcRequest>,
    ) -> Result<Vec<CalcResult>, PluginError> {
        panic!("plugin trap");
    }
}

ecom_plugin_sdk::export_plugin!(TrapCalculator);
