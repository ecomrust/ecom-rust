use ecom_plugin_sdk::ecom::plugin::core_services::{PriceLookup, resolve_prices};
use ecom_plugin_sdk::prelude::*;

struct Pricing;

impl Plugin for Pricing {}

impl PricingProvider for Pricing {
    fn prices(
        _ctx: CallContext,
        _binding: Binding,
        context: PricingContext,
        items: Vec<PriceQuery>,
    ) -> Result<Vec<PriceAnswer>, PluginError> {
        let lookups = items
            .iter()
            .map(|item| PriceLookup {
                variant_id: item.variant_id.clone(),
                quantity: item.quantity,
            })
            .collect::<Vec<_>>();
        let json_id = |id: &Option<String>| match id {
            Some(id) => format!("\"{id}\""),
            None => "null".into(),
        };
        let context = format!(
            "{{\"currency\":\"{}\",\"customer_id\":{},\"company_id\":{}}}",
            context.currency,
            json_id(&context.customer_id),
            json_id(&context.company_id)
        );
        let rows = resolve_prices(&context, &lookups)
            .map_err(|_| PluginError::Unavailable("prices could not be read".into()))?;
        Ok(items
            .into_iter()
            .map(|item| {
                rows.iter()
                    .find(|row| row.variant_id == item.variant_id)
                    .map(|row| {
                        PriceAnswer::Priced(Price {
                            amount: row.amount.clone(),
                            compare_at: row.compare_at.clone(),
                            price_list_id: row.price_list_id.clone(),
                        })
                    })
                    .unwrap_or(PriceAnswer::Unpriced)
            })
            .collect())
    }
}

ecom_plugin_sdk::export_plugin!(Pricing);
