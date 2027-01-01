use ecom_plugin_sdk::ecom::plugin::core_services::search_products;
use ecom_plugin_sdk::prelude::*;
use serde_json::{Value, json};

struct Search;

impl Plugin for Search {}

fn product_ids(body: &str) -> Result<Vec<String>, PluginError> {
    let value: Value = serde_json::from_str(body)
        .map_err(|_| PluginError::Unavailable("search documents could not be read".into()))?;
    let Some(ids) = value.get("product_ids").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    ids.iter()
        .map(|id| {
            id.as_str()
                .map(str::to_string)
                .ok_or_else(|| PluginError::Unavailable("search documents could not be read".into()))
        })
        .collect()
}

impl SearchProvider for Search {
    fn search(
        _ctx: CallContext,
        _binding: Binding,
        request: SearchRequest,
    ) -> Result<SearchResult, PluginError> {
        let query = request.query.unwrap_or_default();
        let payload = json!({ "query": query }).to_string();
        let body = search_products(&payload)
            .map_err(|_| PluginError::Unavailable("search documents could not be read".into()))?;
        let product_ids = product_ids(&body)?;
        let total = product_ids.len() as u64;
        Ok(SearchResult {
            product_ids,
            total,
            next_cursor: None,
        })
    }

    fn facets(
        _ctx: CallContext,
        _binding: Binding,
        _request: SearchRequest,
    ) -> Result<FacetsResult, PluginError> {
        Ok(FacetsResult {
            facets: Vec::new(),
            sorts: Vec::new(),
            default_sort: String::new(),
            total: 0,
        })
    }

    fn ensure_index(
        _ctx: CallContext,
        _binding: Binding,
        _fields: Vec<CustomFieldDef>,
    ) -> Result<(), PluginError> {
        Ok(())
    }

    fn index(
        _ctx: CallContext,
        _binding: Binding,
        _documents: Vec<IndexDocument>,
    ) -> Result<(), PluginError> {
        Ok(())
    }

    fn remove(
        _ctx: CallContext,
        _binding: Binding,
        _product_ids: Vec<String>,
    ) -> Result<(), PluginError> {
        Ok(())
    }

    fn clear(_ctx: CallContext, _binding: Binding) -> Result<(), PluginError> {
        Ok(())
    }
}

ecom_plugin_sdk::export_plugin!(Search);
