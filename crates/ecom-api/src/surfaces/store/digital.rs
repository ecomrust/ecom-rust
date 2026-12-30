use axum::Json;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use ecom_kernel::TenantContext;
use ecom_kernel::ports::dto::WorkflowError;
use serde_json::Value;

use super::cart_context;
use crate::error::ApiError;
use crate::purchase::{digital_link_json, list};
use crate::state::AppState;

fn refusal(err: WorkflowError) -> ApiError {
    match err.code {
        "digital_link_unavailable" => ApiError::new(
            StatusCode::FORBIDDEN,
            "digital_link_unavailable",
            "This download link is unavailable",
        ),
        _ => ApiError::from_workflow(err),
    }
}

fn tenant(req: &Request) -> Result<TenantContext, ApiError> {
    let (auth, _, _) = cart_context(req)?;
    let store = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    Ok(TenantContext::new(store, "storefront:download"))
}

fn private(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

#[utoipa::path(head, path = "/api/v1/store/digital_links/{token}", responses((status = 200, description = "The link can be downloaded"), (status = 403, description = "The link is unavailable")), tag = "store")]
pub async fn digital_links_check(
    State(state): State<AppState>,
    token: Result<Path<String>, PathRejection>,
    req: Request,
) -> Response {
    let ctx = tenant(&req);
    drop(req);
    let checked = async {
        let ctx = ctx?;
        let Path(token) = token.map_err(|_| refusal(WorkflowError::new("digital_link_unavailable", "")))?;
        let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
        ecom_fulfillment::check_download(&tx, &state.kernel.ports, &token).await.map_err(refusal)?;
        tx.commit().await.map_err(|_| ApiError::internal())?;
        Ok::<_, ApiError>(StatusCode::OK)
    };
    private(checked.await.into_response())
}

#[utoipa::path(get, path = "/api/v1/store/digital_links/{token}", responses((status = 302, description = "Redirect to a signed file URL"), (status = 403, description = "The link is unavailable")), tag = "store")]
pub async fn digital_links_download(
    State(state): State<AppState>,
    token: Result<Path<String>, PathRejection>,
    req: Request,
) -> Response {
    let ctx = tenant(&req);
    drop(req);
    let used = async {
        let ctx = ctx?;
        let Path(token) = token.map_err(|_| refusal(WorkflowError::new("digital_link_unavailable", "")))?;
        let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
        let file = ecom_fulfillment::use_download(&mut tx, &state.kernel.ports, &token).await.map_err(refusal)?;
        tx.commit().await.map_err(|_| ApiError::internal())?;
        let link = crate::files::private_download(&state, ctx.store_id(), file);
        let url = format!("{}{}", state.settings.public_url.trim_end_matches('/'), link["url"].as_str().unwrap_or_default());
        Ok::<_, ApiError>((StatusCode::FOUND, [(header::LOCATION, url)]))
    };
    private(used.await.into_response())
}

#[utoipa::path(get, path = "/api/v1/store/customers/me/digital_links", responses((status = 200, description = "The customer's downloads")), tag = "store")]
pub async fn customer_me_digital_links(State(state): State<AppState>, req: Request) -> Result<Json<Value>, ApiError> {
    let (auth, _, _) = cart_context(&req)?;
    let store = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let customer = auth.customer_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store, super::actor(&auth));
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    let links = ecom_fulfillment::customer_digital_links(&tx, &state.kernel.ports, customer)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(list(links.iter().map(|l| digital_link_json(&state, l)).collect())))
}
