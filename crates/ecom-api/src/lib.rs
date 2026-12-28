mod error;
mod idempotency;
mod middleware;
mod openapi;
mod routing;
mod state;
mod surfaces;

use crate::middleware::Group;
use crate::routing::{Access, Surface, SurfaceRouter};
use axum::Router;
use ecom_kernel::permissions::PermissionKey;

pub use error::ApiError;
pub use state::AppState;

pub fn build_router(state: AppState) -> Router {
    let store = SurfaceRouter::new(Surface::Store, state.clone())
        .layer_group(Group::Public)
        .get("/openapi.json", Access::Public, openapi::store_openapi)
        .layer_group(Group::Tenant)
        .get("/", Access::Storefront, surfaces::store::store_get)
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
        .post("/carts", Access::Storefront, surfaces::store::cart_create)
        .patch(
            "/carts/{id}",
            Access::Storefront,
            surfaces::store::cart_touch,
        )
        .finish();
    let admin = SurfaceRouter::new(Surface::Admin, state)
        .layer_group(Group::Public)
        .get("/openapi.json", Access::Public, openapi::admin_openapi)
        .post("/auth/login", Access::Public, surfaces::admin::login)
        .layer_group(Group::Tenant)
        .get(
            "/",
            Access::Permission(PermissionKey::from_static("read_settings")),
            surfaces::admin::admin_get,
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
        .post(
            "/products/{id}/variants",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::variants_create,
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
        .post(
            "/products/{id}/media",
            Access::Permission(PermissionKey::from_static("write_products")),
            surfaces::admin::media_create,
        )
        .get(
            "/media/{id}",
            Access::Permission(PermissionKey::from_static("read_media")),
            surfaces::admin::media_show,
        )
        .finish();
    Router::new()
        .nest("/api/v1/store", store)
        .nest("/api/v1/admin", admin)
}
