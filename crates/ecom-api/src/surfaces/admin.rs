use axum::Json;
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct AdminSkeleton {
    pub ok: bool,
}

#[utoipa::path(
    get,
    path = "/api/v1/admin",
    responses((status = 200, description = "Admin skeleton", body = AdminSkeleton)),
    tag = "admin"
)]
pub async fn admin_get() -> Json<AdminSkeleton> {
    Json(AdminSkeleton { ok: true })
}
