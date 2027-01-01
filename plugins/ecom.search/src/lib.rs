use ecom_plugin_sdk::ecom::plugin::core_services::search_products;
use ecom_plugin_sdk::prelude::*;

struct Search;

impl Plugin for Search {}

fn json_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn product_ids(body: &str) -> Vec<String> {
    let Some(start) = body.find("\"product_ids\"") else {
        return Vec::new();
    };
    let Some(open) = body[start..].find('[') else {
        return Vec::new();
    };
    let rest = &body[start + open + 1..];
    let Some(close) = rest.find(']') else {
        return Vec::new();
    };
    rest[..close]
        .split(',')
        .filter_map(|part| {
            let id = part.trim().trim_matches('"');
            (!id.is_empty()).then(|| id.to_string())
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
        let payload = format!("{{\"query\":\"{}\"}}", json_escape(&query));
        let body = search_products(&payload)
            .map_err(|_| PluginError::Unavailable("search documents could not be read".into()))?;
        let product_ids = product_ids(&body);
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
