use axum::Json;
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct StoreSkeleton {
    pub ok: bool,
}

#[utoipa::path(
    get,
    path = "/api/v1/store",
    responses((status = 200, description = "Store skeleton", body = StoreSkeleton)),
    tag = "store"
)]
pub async fn store_get() -> Json<StoreSkeleton> {
    Json(StoreSkeleton { ok: true })
}
