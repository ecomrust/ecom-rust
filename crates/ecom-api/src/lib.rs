mod assembly;
mod error;
mod files;
mod idempotency;
mod middleware;
mod openapi;
mod purchase;
mod query;
mod routing;
mod state;
mod surfaces;

use crate::middleware::Group;
use crate::routing::{Access, Surface, SurfaceRouter};
use axum::Router;
use ecom_kernel::permissions::PermissionKey;

pub use assembly::commerce_ports;
pub use error::ApiError;
pub use middleware::{TrustedProxy, limit_webhook};
pub use state::{AppState, ServerSettings};

pub fn build_router(state: AppState) -> Router {
    let store = SurfaceRouter::new(Surface::Store, state.clone())
        .layer_group(Group::Public)
        .get("/openapi.json", Access::Public, openapi::store_openapi)
        .layer_group(Group::Tenant)
        .get("/", Access::Storefront, surfaces::store::store_get)
        .get("/store", Access::Storefront, surfaces::store::store_show)
        .get(
            "/products/filters",
            Access::Storefront,
            surfaces::store::products_filters,
        )
        .get("/products", Access::Storefront, surfaces::store::products_index)
        .get(
            "/products/{id_or_slug}",
            Access::Storefront,
            surfaces::store::product_show,
        )
        .get(
            "/categories",
            Access::Storefront,
            surfaces::store::categories_index,
        )
        .get(
            "/categories/{id_or_permalink}",
            Access::Storefront,
            surfaces::store::category_show,
        )
        .post("/auth/register", Access::Storefront, surfaces::store::auth_register)
        .post("/auth/login", Access::Storefront, surfaces::store::auth_login)
        .get(
            "/delivery_methods",
            Access::Storefront,
            surfaces::store::delivery_methods_index,
        )
        .post("/carts", Access::Storefront, surfaces::store::cart_create)
        .get("/carts/{id}", Access::Purchase, surfaces::store::cart_show)
        .patch("/carts/{id}", Access::Purchase, surfaces::store::cart_update)
        .post(
            "/carts/{id}/items",
            Access::Purchase,
            surfaces::store::cart_add_item,
        )
        .patch(
            "/carts/{id}/items/{item_id}",
            Access::Purchase,
            surfaces::store::cart_update_item,
        )
        .delete(
            "/carts/{id}/items/{item_id}",
            Access::Purchase,
            surfaces::store::cart_remove_item,
        )
        .patch(
            "/carts/{id}/fulfillments/{fulfillment_id}",
            Access::Purchase,
            surfaces::store::cart_update_fulfillment,
        )
        .post(
            "/carts/{id}/associate",
            Access::Customer,
            surfaces::store::cart_associate,
        )
        .get(
            "/carts/{id}/payment_methods",
            Access::Purchase,
            surfaces::store::cart_payment_methods,
        )
        .post(
            "/carts/{id}/payments",
            Access::Purchase,
            surfaces::store::cart_payment,
        )
        .post(
            "/carts/{id}/complete",
            Access::Purchase,
            surfaces::store::cart_complete,
        )
        .get("/orders/{id}", Access::Purchase, surfaces::store::order_show)
        .post(
            "/orders/{id}/cancel",
            Access::Purchase,
            surfaces::store::order_cancel,
        )
        .finish();
    let admin = SurfaceRouter::new(Surface::Admin, state.clone())
        .layer_group(Group::Public)
        .get("/openapi.json", Access::Public, openapi::admin_openapi)
        .post("/auth/login", Access::Public, surfaces::admin::auth::login)
        .post("/auth/refresh", Access::Public, surfaces::admin::auth::refresh)
        .post("/auth/logout", Access::Public, surfaces::admin::auth::logout)
        .get("/auth/setup", Access::Public, surfaces::admin::auth::setup_status)
        .post("/auth/setup", Access::Public, surfaces::admin::auth::setup)
        .get(
            "/auth/setup/countries",
            Access::Public,
            surfaces::admin::auth::setup_countries,
        )
        .layer_group(Group::Account)
        .get("/me", Access::Authenticated, surfaces::admin::auth::me)
        .layer_group(Group::Tenant)
        .get(
            "/",
            Access::Permission(PermissionKey::from_static("read_settings")),
            surfaces::admin::admin_get,
        )
        .get(
            "/dashboard_context",
            Access::Authenticated,
            surfaces::admin::auth::dashboard_context,
        )
        .get(
            "/store",
            Access::Permission(PermissionKey::from_static("read_settings")),
            surfaces::admin::store_show,
        )
        .patch(
            "/store",
            Access::Permission(PermissionKey::from_static("write_settings")),
            surfaces::admin::store_update,
        )
        .get(
            "/markets",
            Access::Permission(PermissionKey::from_static("read_settings")),
            surfaces::admin::markets_index,
        )
        .patch(
            "/markets/{id}",
            Access::Permission(PermissionKey::from_static("write_settings")),
            surfaces::admin::markets_update,
        )
        .get(
            "/delivery_profiles",
            Access::AnyPermission(&["read_settings", "read_products"]),
            surfaces::admin::delivery::delivery_profiles_index,
        )
        .get(
            "/delivery_zones",
            Access::AnyPermission(&["read_settings", "read_delivery_methods"]),
            surfaces::admin::delivery::delivery_zones_index,
        )
        .post(
            "/delivery_zones",
            Access::Permission(PermissionKey::from_static("write_settings")),
            surfaces::admin::delivery::delivery_zones_create,
        )
        .get(
            "/delivery_zones/{id}",
            Access::AnyPermission(&["read_settings", "read_delivery_methods"]),
            surfaces::admin::delivery::delivery_zones_show,
        )
        .patch(
            "/delivery_zones/{id}",
            Access::Permission(PermissionKey::from_static("write_settings")),
            surfaces::admin::delivery::delivery_zones_update,
        )
        .delete(
            "/delivery_zones/{id}",
            Access::Permission(PermissionKey::from_static("write_settings")),
            surfaces::admin::delivery::delivery_zones_destroy,
        )
        .get(
            "/delivery_methods",
            Access::Permission(PermissionKey::from_static("read_delivery_methods")),
            surfaces::admin::delivery::delivery_methods_index,
        )
        .post(
            "/delivery_methods",
            Access::Permission(PermissionKey::from_static("write_delivery_methods")),
            surfaces::admin::delivery::delivery_methods_create,
        )
        .get(
            "/delivery_methods/{id}",
            Access::Permission(PermissionKey::from_static("read_delivery_methods")),
            surfaces::admin::delivery::delivery_methods_show,
        )
        .patch(
            "/delivery_methods/{id}",
            Access::Permission(PermissionKey::from_static("write_delivery_methods")),
            surfaces::admin::delivery::delivery_methods_update,
        )
        .delete(
            "/delivery_methods/{id}",
            Access::Permission(PermissionKey::from_static("write_delivery_methods")),
            surfaces::admin::delivery::delivery_methods_destroy,
        )
        .get(
            "/products",
            Access::Permission(PermissionKey::from_static("read_products")),
            surfaces::admin::products_index,
        )
        .post(
            "/products",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::products_create,
        )
        .get(
            "/products/{id}",
            Access::Permission(PermissionKey::from_static("read_products")),
            surfaces::admin::products_show,
        )
        .patch(
            "/products/{id}",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::products_update,
        )
        .delete(
            "/products/{id}",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::products_destroy,
        )
        .post(
            "/products/{id}/archive",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::products_archive,
        )
        .post(
            "/products/{id}/draft",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::products_draft,
        )
        .post(
            "/products/{id}/variants",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::variants_create,
        )
        .patch(
            "/products/{id}/variants/{vid}",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::variants_update,
        )
        .delete(
            "/products/{id}/variants/{vid}",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::variants_destroy,
        )
        .post(
            "/products/{id}/activate",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::products_activate,
        )
        .get(
            "/option_types",
            Access::Permission(PermissionKey::from_static("read_products")),
            surfaces::admin::option_types_index,
        )
        .post(
            "/option_types",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::option_types_create,
        )
        .patch(
            "/option_types/{id}",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::option_types_update,
        )
        .get(
            "/categories",
            Access::Permission(PermissionKey::from_static("read_categories")),
            surfaces::admin::categories_index,
        )
        .post(
            "/categories",
            Access::Permission(PermissionKey::from_static("write_categories")),
            surfaces::admin::categories_create,
        )
        .post(
            "/files",
            Access::Permission(PermissionKey::from_static("write_media")),
            surfaces::admin::files_upload,
        )
        .get(
            "/products/{id}/media",
            Access::Permission(PermissionKey::from_static("read_products")),
            surfaces::admin::media_index,
        )
        .patch(
            "/products/{id}/media/{mid}",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::media_update,
        )
        .delete(
            "/products/{id}/media/{mid}",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::media_destroy,
        )
        .post(
            "/products/{id}/media",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::media_create,
        )
        .get(
            "/orders",
            Access::Permission(PermissionKey::from_static("read_orders")),
            surfaces::admin::orders_index,
        )
        .get(
            "/orders/{id}",
            Access::Permission(PermissionKey::from_static("read_orders")),
            surfaces::admin::orders_show,
        )
        .get(
            "/orders/{id}/payments",
            Access::Permission(PermissionKey::from_static("read_payments")),
            surfaces::admin::orders_payments,
        )
        .post(
            "/orders/{id}/cancel",
            Access::Permission(PermissionKey::from_static("write_orders")),
            surfaces::admin::orders_cancel,
        )
        .get(
            "/media/{id}",
            Access::Permission(PermissionKey::from_static("read_media")),
            surfaces::admin::media_show,
        )
        .get(
            "/variants",
            Access::Permission(PermissionKey::from_static("read_products")),
            surfaces::admin::variants_index,
        )
        .get(
            "/stock_locations",
            Access::Permission(PermissionKey::from_static("read_stock")),
            surfaces::admin::stock_locations_index,
        )
        .post(
            "/stock_locations",
            Access::Permission(PermissionKey::from_static("write_settings")),
            surfaces::admin::stock_locations_create,
        )
        .get(
            "/stock_locations/{id}",
            Access::Permission(PermissionKey::from_static("read_stock")),
            surfaces::admin::stock_locations_show,
        )
        .patch(
            "/stock_locations/{id}",
            Access::Permission(PermissionKey::from_static("write_settings")),
            surfaces::admin::stock_locations_update,
        )
        .delete(
            "/stock_locations/{id}",
            Access::Permission(PermissionKey::from_static("write_settings")),
            surfaces::admin::stock_locations_destroy,
        )
        .get(
            "/stock_levels",
            Access::Permission(PermissionKey::from_static("read_stock")),
            surfaces::admin::stock_levels_index,
        )
        .post(
            "/stock_levels/bulk_upsert",
            Access::Permission(PermissionKey::from_static("write_stock")),
            surfaces::admin::stock_levels_bulk_upsert,
        )
        .get(
            "/stock_levels/{id}",
            Access::Permission(PermissionKey::from_static("read_stock")),
            surfaces::admin::stock_levels_show,
        )
        .patch(
            "/stock_levels/{id}",
            Access::Permission(PermissionKey::from_static("write_stock")),
            surfaces::admin::stock_levels_update,
        )
        .delete(
            "/stock_levels/{id}",
            Access::Permission(PermissionKey::from_static("write_stock")),
            surfaces::admin::stock_levels_destroy,
        )
        .get(
            "/stock_movements",
            Access::Permission(PermissionKey::from_static("read_stock")),
            surfaces::admin::stock_movements_index,
        )
        .get(
            "/stock_reservations",
            Access::Permission(PermissionKey::from_static("read_stock")),
            surfaces::admin::stock_reservations_index,
        )
        .post(
            "/stock_levels/recount",
            Access::Permission(PermissionKey::from_static("write_stock")),
            surfaces::admin::stock_levels_recount,
        )
        .delete(
            "/stock_reservations/{id}",
            Access::Permission(PermissionKey::from_static("write_stock")),
            surfaces::admin::stock_reservations_destroy,
        )
        .get(
            "/stock_transfers",
            Access::Permission(PermissionKey::from_static("read_stock")),
            surfaces::admin::stock_transfers_index,
        )
        .post(
            "/stock_transfers",
            Access::Permission(PermissionKey::from_static("write_stock")),
            surfaces::admin::stock_transfers_create,
        )
        .get(
            "/stock_transfers/{id}",
            Access::Permission(PermissionKey::from_static("read_stock")),
            surfaces::admin::stock_transfers_show,
        )
        .patch(
            "/stock_transfers/{id}",
            Access::Permission(PermissionKey::from_static("write_stock")),
            surfaces::admin::stock_transfers_update,
        )
        .delete(
            "/stock_transfers/{id}",
            Access::Permission(PermissionKey::from_static("write_stock")),
            surfaces::admin::stock_transfers_destroy,
        )
        .post(
            "/stock_transfers/{id}/mark_in_transit",
            Access::Permission(PermissionKey::from_static("write_stock")),
            surfaces::admin::stock_transfers_mark_in_transit,
        )
        .post(
            "/stock_transfers/{id}/stock_receipts",
            Access::Permission(PermissionKey::from_static("write_stock")),
            surfaces::admin::stock_transfers_receive,
        )
        .post(
            "/stock_transfers/{id}/close",
            Access::Permission(PermissionKey::from_static("write_stock")),
            surfaces::admin::stock_transfers_close,
        )
        .post(
            "/stock_transfers/{id}/cancel",
            Access::Permission(PermissionKey::from_static("write_stock")),
            surfaces::admin::stock_transfers_cancel,
        )
        .get(
            "/prices",
            Access::Permission(PermissionKey::from_static("read_products")),
            surfaces::admin::pricing::prices_index,
        )
        .post(
            "/prices/bulk_upsert",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::pricing::prices_bulk_upsert,
        )
        .finish();
    Router::new()
        .nest("/api/v1/store", store)
        .nest("/api/v1/admin", admin)
        .merge(files::router(state))
}
