use crate::middleware::LocaleContext;
use axum::extract::Request;
use axum::Json;
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct StoreSkeleton {
    pub ok: bool,
    pub channel: String,
}

#[utoipa::path(
    get,
    path = "/api/v1/store",
    responses((status = 200, description = "Store skeleton", body = StoreSkeleton)),
    tag = "store"
)]
pub async fn store_get(req: Request) -> Json<StoreSkeleton> {
    let channel = req
        .extensions()
        .get::<LocaleContext>()
        .map(|locale| locale.channel_code.clone())
        .unwrap_or_default();
    Json(StoreSkeleton { ok: true, channel })
}
