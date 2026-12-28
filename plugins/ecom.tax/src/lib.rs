use ecom_plugin_sdk::prelude::*;

struct Tax;

impl Plugin for Tax {}

impl TaxProvider for Tax {
    fn estimate(
        _ctx: CallContext,
        _binding: Binding,
        _request: TaxRequest,
    ) -> Result<Vec<ItemTax>, PluginError> {
        Ok(Vec::new())
    }

    fn commit(
        _ctx: CallContext,
        _binding: Binding,
        _request: TaxRequest,
        _lines: Vec<RecordedLine>,
    ) -> Result<Filing, PluginError> {
        Ok(Filing {
            reference: None,
            data: "{}".to_string(),
        })
    }

    fn void(
        _ctx: CallContext,
        _binding: Binding,
        _order_id: String,
        _filing: Filing,
    ) -> Result<(), PluginError> {
        Ok(())
    }

    fn estimate_refund(
        _ctx: CallContext,
        _binding: Binding,
        _request: TaxRequest,
        _original: Vec<RecordedLine>,
    ) -> Result<Vec<ItemTax>, PluginError> {
        Ok(Vec::new())
    }

    fn refund(
        _ctx: CallContext,
        _binding: Binding,
        _record_id: String,
        _request: TaxRequest,
        _credits: Vec<RecordedLine>,
    ) -> Result<Filing, PluginError> {
        Ok(Filing {
            reference: None,
            data: "{}".to_string(),
        })
    }

    fn estimate_replacement(
        _ctx: CallContext,
        _binding: Binding,
        _request: TaxRequest,
    ) -> Result<Vec<ItemTax>, PluginError> {
        Ok(Vec::new())
    }

    fn commit_replacement(
        _ctx: CallContext,
        _binding: Binding,
        _exchange_id: String,
        _request: TaxRequest,
    ) -> Result<Filing, PluginError> {
        Ok(Filing {
            reference: None,
            data: "{}".to_string(),
        })
    }

    fn service_tax_rate(
        _ctx: CallContext,
        _binding: Binding,
        _destination: Address,
    ) -> Result<Option<String>, PluginError> {
        Ok(None)
    }

    fn tax_codes(
        _ctx: CallContext,
        _binding: Binding,
        _query: String,
    ) -> Result<Vec<TaxCode>, PluginError> {
        Ok(Vec::new())
    }

    fn exemption_reasons(
        _ctx: CallContext,
        _binding: Binding,
    ) -> Result<Vec<TaxCode>, PluginError> {
        Ok(Vec::new())
    }
}

ecom_plugin_sdk::export_plugin!(Tax);
