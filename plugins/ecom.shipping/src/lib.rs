use ecom_plugin_sdk::prelude::*;

struct Shipping;

impl Plugin for Shipping {}

impl DeliveryRateProvider for Shipping {
    fn estimates(
        _ctx: CallContext,
        requests: Vec<RateRequest>,
    ) -> Result<Vec<Vec<Estimate>>, PluginError> {
        Ok(requests
            .into_iter()
            .map(|request| {
                request
                    .calculator_amount
                    .filter(|cost| cost.currency == request.parcel.currency)
                    .map(|cost| Estimate {
                        cost: Some(cost),
                        carrier: None,
                        service_level: None,
                        name: None,
                        estimated_delivery: None,
                        data: "{}".into(),
                    })
                    .into_iter()
                    .collect()
            })
            .collect())
    }

    fn services(_ctx: CallContext, _binding: Binding) -> Result<ServiceCatalog, PluginError> {
        Ok(ServiceCatalog::None)
    }
}

ecom_plugin_sdk::export_plugin!(Shipping);
