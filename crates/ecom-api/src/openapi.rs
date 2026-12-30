use axum::Json;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use utoipa::OpenApi;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

#[derive(OpenApi)]
#[openapi(
    info(title = "Ecom Store API", version = "0.1.0"),
    paths(
        crate::surfaces::store::store_get,
        crate::surfaces::store::store_show,
        crate::surfaces::store::products_index,
        crate::surfaces::store::products_filters,
        crate::surfaces::store::product_show,
        crate::surfaces::store::categories_index,
        crate::surfaces::store::category_show,
        crate::surfaces::store::cart_create,
        crate::surfaces::store::cart_show,
        crate::surfaces::store::cart_update,
        crate::surfaces::store::cart_add_item,
        crate::surfaces::store::cart_update_item,
        crate::surfaces::store::cart_remove_item,
        crate::surfaces::store::cart_update_fulfillment,
        crate::surfaces::store::pickup_locations_index,
        crate::surfaces::store::digital::digital_links_check,
        crate::surfaces::store::digital::digital_links_download,
        crate::surfaces::store::digital::customer_me_digital_links,
        crate::surfaces::store::cart_apply_code,
        crate::surfaces::store::cart_remove_code,
        crate::surfaces::store::cart_apply_store_credit,
        crate::surfaces::store::cart_remove_store_credit,
        crate::surfaces::store::cart_associate,
        crate::surfaces::store::delivery_methods_index,
        crate::surfaces::store::cart_payment_methods,
        crate::surfaces::store::cart_payment,
        crate::surfaces::store::sessions::payment_sessions_create,
        crate::surfaces::store::sessions::payment_sessions_show,
        crate::surfaces::store::sessions::payment_sessions_complete,
        crate::surfaces::store::cart_complete,
        crate::surfaces::store::order_show,
        crate::surfaces::store::order_cancel,
        crate::surfaces::store::account::customer_me_show,
        crate::surfaces::store::account::customer_me_update,
        crate::surfaces::store::account::customer_me_addresses_index,
        crate::surfaces::store::account::customer_me_addresses_create,
        crate::surfaces::store::account::customer_me_addresses_show,
        crate::surfaces::store::account::customer_me_addresses_update,
        crate::surfaces::store::account::customer_me_addresses_destroy,
        crate::surfaces::store::account::customer_me_orders_index,
        crate::surfaces::store::account::customer_me_orders_show,
        crate::surfaces::store::account::customer_me_gift_cards_index,
        crate::surfaces::store::account::customer_me_store_credits_index,
        crate::surfaces::store::auth::auth_register,
        crate::surfaces::store::auth::auth_login,
        crate::surfaces::store::auth::auth_refresh,
        crate::surfaces::store::auth::auth_logout,
        crate::surfaces::store::auth::auth_password_reset,
        crate::surfaces::store::auth::auth_password_reset_complete
    )
)]
struct StoreApiDoc;

#[derive(OpenApi)]
#[openapi(
    info(title = "Ecom Admin API", version = "0.1.0"),
    paths(
        crate::surfaces::admin::admin_get,
        crate::surfaces::admin::auth::login,
        crate::surfaces::admin::auth::refresh,
        crate::surfaces::admin::auth::logout,
        crate::surfaces::admin::auth::setup_status,
        crate::surfaces::admin::auth::setup,
        crate::surfaces::admin::auth::setup_countries,
        crate::surfaces::admin::auth::dashboard_context,
        crate::surfaces::admin::store_show,
        crate::surfaces::admin::store_update,
        crate::surfaces::admin::markets_index,
        crate::surfaces::admin::markets_update,
        crate::surfaces::admin::delivery::delivery_profiles_index,
        crate::surfaces::admin::delivery::delivery_zones_index,
        crate::surfaces::admin::delivery::delivery_zones_create,
        crate::surfaces::admin::delivery::delivery_zones_show,
        crate::surfaces::admin::delivery::delivery_zones_update,
        crate::surfaces::admin::delivery::delivery_zones_destroy,
        crate::surfaces::admin::delivery::delivery_methods_index,
        crate::surfaces::admin::delivery::delivery_methods_create,
        crate::surfaces::admin::delivery::delivery_methods_show,
        crate::surfaces::admin::delivery::delivery_methods_update,
        crate::surfaces::admin::delivery::delivery_methods_destroy,
        crate::surfaces::admin::auth::me,
        crate::surfaces::admin::products_index,
        crate::surfaces::admin::products_create,
        crate::surfaces::admin::products_show,
        crate::surfaces::admin::products_update,
        crate::surfaces::admin::products_destroy,
        crate::surfaces::admin::products_archive,
        crate::surfaces::admin::products_draft,
        crate::surfaces::admin::option_types_update,
        crate::surfaces::admin::variants_create,
        crate::surfaces::admin::variants_update,
        crate::surfaces::admin::variants_destroy,
        crate::surfaces::admin::products_activate,
        crate::surfaces::admin::option_types_index,
        crate::surfaces::admin::option_types_create,
        crate::surfaces::admin::categories_index,
        crate::surfaces::admin::categories_create,
        crate::surfaces::admin::files_upload,
        crate::surfaces::admin::files_download,
        crate::surfaces::admin::digital::digital_assets_index,
        crate::surfaces::admin::digital::digital_assets_create,
        crate::surfaces::admin::digital::digital_assets_destroy,
        crate::surfaces::admin::digital::digital_links_index,
        crate::surfaces::admin::digital::digital_links_reset,
        crate::surfaces::admin::media_create,
        crate::surfaces::admin::media_index,
        crate::surfaces::admin::media_update,
        crate::surfaces::admin::media_destroy,
        crate::surfaces::admin::media_show,
        crate::surfaces::admin::orders_index,
        crate::surfaces::admin::orders_show,
        crate::surfaces::admin::orders_payments,
        crate::surfaces::admin::payments::payments_capture,
        crate::surfaces::admin::payments::payments_void,
        crate::surfaces::admin::payments::refunds_index,
        crate::surfaces::admin::payments::refunds_create,
        crate::surfaces::admin::payments::payment_methods_index,
        crate::surfaces::admin::payments::payment_methods_create,
        crate::surfaces::admin::payments::payment_methods_show,
        crate::surfaces::admin::payments::payment_methods_update,
        crate::surfaces::admin::payments::payment_methods_destroy,
        crate::surfaces::admin::payments::payment_providers_index,
        crate::surfaces::admin::customers::customers_index,
        crate::surfaces::admin::customers::customers_create,
        crate::surfaces::admin::customers::customers_show,
        crate::surfaces::admin::customers::customers_update,
        crate::surfaces::admin::customers::customers_destroy,
        crate::surfaces::admin::customers::customer_addresses_index,
        crate::surfaces::admin::customers::customer_addresses_create,
        crate::surfaces::admin::customers::customer_addresses_show,
        crate::surfaces::admin::customers::customer_addresses_update,
        crate::surfaces::admin::customers::customer_addresses_destroy,
        crate::surfaces::admin::loyalty::gift_cards_index,
        crate::surfaces::admin::loyalty::gift_cards_create,
        crate::surfaces::admin::loyalty::gift_cards_show,
        crate::surfaces::admin::loyalty::gift_cards_update,
        crate::surfaces::admin::loyalty::gift_cards_cancel,
        crate::surfaces::admin::loyalty::gift_cards_destroy,
        crate::surfaces::admin::loyalty::store_credits_index,
        crate::surfaces::admin::customers::customer_store_credits_index,
        crate::surfaces::admin::loyalty::store_credits_create,
        crate::surfaces::admin::loyalty::store_credits_destroy,
        crate::surfaces::admin::webhooks::webhook_endpoints_index,
        crate::surfaces::admin::webhooks::webhook_endpoints_create,
        crate::surfaces::admin::webhooks::webhook_endpoints_show,
        crate::surfaces::admin::webhooks::webhook_endpoints_update,
        crate::surfaces::admin::webhooks::webhook_endpoints_destroy,
        crate::surfaces::admin::webhooks::webhook_endpoints_enable,
        crate::surfaces::admin::webhooks::webhook_endpoints_disable,
        crate::surfaces::admin::webhooks::webhook_endpoints_rotate_secret,
        crate::surfaces::admin::webhooks::webhook_endpoints_send_test,
        crate::surfaces::admin::webhooks::webhook_deliveries_index,
        crate::surfaces::admin::webhooks::webhook_deliveries_show,
        crate::surfaces::admin::webhooks::webhook_deliveries_redeliver,
        crate::surfaces::admin::imports::imports_index,
        crate::surfaces::admin::imports::imports_create,
        crate::surfaces::admin::imports::imports_upload,
        crate::surfaces::admin::imports::imports_template,
        crate::surfaces::admin::imports::imports_show,
        crate::surfaces::admin::imports::imports_destroy,
        crate::surfaces::admin::imports::imports_complete_mapping,
        crate::surfaces::admin::imports::imports_rows,
        crate::surfaces::admin::imports::imports_retry,
        crate::surfaces::admin::imports::exports_index,
        crate::surfaces::admin::imports::exports_create,
        crate::surfaces::admin::imports::exports_show,
        crate::surfaces::admin::imports::exports_destroy,
        crate::surfaces::admin::orders_cancel,
        crate::surfaces::admin::fulfillments::fulfillments_index,
        crate::surfaces::admin::fulfillments::fulfillments_fulfill,
        crate::surfaces::admin::fulfillments::fulfillments_update,
        crate::surfaces::admin::fulfillments::fulfillments_mark_delivered,
        crate::surfaces::admin::fulfillments::fulfillments_cancel,
        crate::surfaces::admin::variants_index,
        crate::surfaces::admin::stock_locations_index,
        crate::surfaces::admin::stock_locations_create,
        crate::surfaces::admin::stock_locations_show,
        crate::surfaces::admin::stock_locations_update,
        crate::surfaces::admin::stock_locations_destroy,
        crate::surfaces::admin::stock_levels_index,
        crate::surfaces::admin::stock_levels_bulk_upsert,
        crate::surfaces::admin::stock_levels_show,
        crate::surfaces::admin::stock_levels_update,
        crate::surfaces::admin::stock_levels_destroy,
        crate::surfaces::admin::stock_movements_index,
        crate::surfaces::admin::stock_reservations_index,
        crate::surfaces::admin::stock_levels_recount,
        crate::surfaces::admin::stock_reservations_destroy,
        crate::surfaces::admin::stock_transfers_index,
        crate::surfaces::admin::stock_transfers_create,
        crate::surfaces::admin::stock_transfers_show,
        crate::surfaces::admin::stock_transfers_update,
        crate::surfaces::admin::stock_transfers_destroy,
        crate::surfaces::admin::stock_transfers_mark_in_transit,
        crate::surfaces::admin::stock_transfers_receive,
        crate::surfaces::admin::stock_transfers_close,
        crate::surfaces::admin::stock_transfers_cancel,
        crate::surfaces::admin::pricing::prices_index,
        crate::surfaces::admin::pricing::prices_bulk_upsert,
        crate::surfaces::admin::pricing::promotions_index,
        crate::surfaces::admin::pricing::promotions_create,
        crate::surfaces::admin::pricing::promotions_show,
        crate::surfaces::admin::pricing::promotions_update,
        crate::surfaces::admin::pricing::promotions_destroy,
        crate::surfaces::admin::pricing::tax_rates_index,
        crate::surfaces::admin::pricing::tax_rates_create,
        crate::surfaces::admin::pricing::tax_rates_show,
        crate::surfaces::admin::pricing::tax_rates_update,
        crate::surfaces::admin::pricing::tax_rates_destroy,
        crate::surfaces::admin::pricing::tax_categories_index,
        crate::surfaces::admin::pricing::tax_categories_create,
        crate::surfaces::admin::pricing::tax_categories_show,
        crate::surfaces::admin::pricing::tax_categories_update,
        crate::surfaces::admin::pricing::tax_categories_destroy,
        crate::surfaces::admin::pricing::fees_index,
        crate::surfaces::admin::pricing::fees_create,
        crate::surfaces::admin::pricing::fees_show,
        crate::surfaces::admin::pricing::fees_update,
        crate::surfaces::admin::pricing::fees_destroy,
    )
)]
struct AdminApiDoc;

pub fn store_document() -> utoipa::openapi::OpenApi {
    let (_, api) = OpenApiRouter::<crate::state::AppState>::new()
        .routes(routes!(crate::surfaces::store::store_get))
        .split_for_parts();
    let mut doc = StoreApiDoc::openapi();
    doc.merge(api);
    doc
}

pub fn admin_document() -> utoipa::openapi::OpenApi {
    let (_, api) = OpenApiRouter::<crate::state::AppState>::new()
        .routes(routes!(crate::surfaces::admin::admin_get))
        .split_for_parts();
    let mut doc = AdminApiDoc::openapi();
    doc.merge(api);
    doc
}

pub async fn store_openapi() -> Response {
    openapi_response(store_document())
}

pub async fn admin_openapi() -> Response {
    openapi_response(admin_document())
}

fn openapi_response(doc: utoipa::openapi::OpenApi) -> Response {
    let mut response = Json(doc).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}
