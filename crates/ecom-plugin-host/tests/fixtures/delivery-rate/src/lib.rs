use ecom_plugin_sdk::prelude::*;

struct FixtureDelivery;

impl Plugin for FixtureDelivery {}

impl DeliveryRateProvider for FixtureDelivery {
    fn estimates(
        _ctx: CallContext,
        requests: Vec<RateRequest>,
    ) -> Result<Vec<Vec<Estimate>>, PluginError> {
        Ok(requests
            .into_iter()
            .map(|request| {
                vec![Estimate {
                    cost: request.calculator_amount,
                    carrier: None,
                    service_level: None,
                    name: request.binding.owner_id,
                    estimated_delivery: None,
                    data: "{}".into(),
                }]
            })
            .collect())
    }

    fn services(_ctx: CallContext, _binding: Binding) -> Result<ServiceCatalog, PluginError> {
        Ok(ServiceCatalog::None)
    }
}

ecom_plugin_sdk::export_plugin!(FixtureDelivery);
