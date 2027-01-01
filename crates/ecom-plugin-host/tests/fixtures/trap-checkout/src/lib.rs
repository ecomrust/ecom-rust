use ecom_plugin_sdk::prelude::*;

struct TrapCheckout;

impl Plugin for TrapCheckout {}

impl CheckoutRequirement for TrapCheckout {
    fn evaluate(
        _ctx: CallContext,
        _binding: RequirementBinding,
        _cart: ecom_plugin_sdk::ecom::plugin::types::Purchase,
        _completing: bool,
    ) -> Result<Vec<Requirement>, PluginError> {
        panic!("plugin trap");
    }
}

ecom_plugin_sdk::export_plugin!(TrapCheckout);
