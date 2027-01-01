use ecom_plugin_sdk::prelude::*;

struct TrapDelivery;

impl Plugin for TrapDelivery {}

impl DeliveryRateProvider for TrapDelivery {
    fn estimates(
        _ctx: CallContext,
        _requests: Vec<RateRequest>,
    ) -> Result<Vec<Vec<Estimate>>, PluginError> {
        panic!("plugin trap");
    }

    fn services(_ctx: CallContext, _binding: Binding) -> Result<ServiceCatalog, PluginError> {
        Ok(ServiceCatalog::None)
    }
}

ecom_plugin_sdk::export_plugin!(TrapDelivery);
