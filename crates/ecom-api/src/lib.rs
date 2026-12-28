mod error;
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
        .finish();
    Router::new()
        .nest("/api/v1/store", store)
        .nest("/api/v1/admin", admin)
}
