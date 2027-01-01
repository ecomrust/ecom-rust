use ecom_plugin_sdk::ecom::plugin::core_services::stock_levels as read_stock_levels;
use ecom_plugin_sdk::prelude::*;

struct Inventory;

impl Plugin for Inventory {}

impl InventoryProvider for Inventory {
    fn stock_levels(
        _ctx: CallContext,
        _binding: Binding,
        variant_ids: Vec<String>,
        location: Option<String>,
    ) -> Result<Vec<StockLevel>, PluginError> {
        let rows = read_stock_levels(&variant_ids, location.as_deref())
            .map_err(|_| PluginError::Unavailable("stock levels could not be read".into()))?;
        Ok(rows
            .into_iter()
            .map(|row| StockLevel {
                variant_id: row.variant_id,
                stock_location_id: row.stock_location_id,
                on_hand: row.on_hand,
                backorderable: row.backorderable,
            })
            .collect())
    }
}

ecom_plugin_sdk::export_plugin!(Inventory);
