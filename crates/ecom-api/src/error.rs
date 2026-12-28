use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{Map, Value};

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: &'static str,
}

#[derive(Serialize)]
struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Serialize)]
struct ErrorDetail {
    code: &'static str,
    message: &'static str,
    details: Map<String, Value>,
    fields: Map<String, Value>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
        }
    }

    pub fn store_required() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "store_required",
            "X-Ecom-Store-Id is required",
        )
    }

    pub fn authentication_required() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "authentication_required",
            "Authentication is required",
        )
    }

    pub fn invalid_api_key() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "invalid_api_key",
            "API key is invalid",
        )
    }

    pub fn invalid_token() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "Token is invalid",
        )
    }

    pub fn access_denied() -> Self {
        Self::new(StatusCode::FORBIDDEN, "access_denied", "Access denied")
    }

    pub fn invalid_credentials() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "Invalid credentials",
        )
    }

    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Resource was not found")
    }

    pub fn validation() -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "Request is invalid",
        )
    }

    pub fn slug_taken() -> Self {
        Self::new(StatusCode::CONFLICT, "slug_taken", "Slug is already used")
    }

    pub fn from_workflow(err: ecom_kernel::ports::dto::WorkflowError) -> Self {
        match err.code {
            "not_found" => Self::not_found(),
            "slug_taken" => Self::slug_taken(),
            "sku_taken" | "validation_error" | "unsupported_file_type" => Self::validation(),
            "not_orderable" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "not_orderable",
                "Variant is not orderable",
            ),
            "out_of_stock" | "insufficient_stock" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "out_of_stock",
                "Variant is out of stock",
            ),
            "cart_already_assigned" => Self::new(
                StatusCode::CONFLICT,
                "cart_already_assigned",
                "Cart already belongs to another customer",
            ),
            "invalid_credentials" => Self::invalid_credentials(),
            _ => Self::internal(),
        }
    }

    pub fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "Internal error",
        )
    }

    pub fn channel_mismatch() -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "channel_mismatch",
            "Channel does not match the API key",
        )
    }

    pub fn channel_not_found() -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "channel_not_found",
            "Channel was not found",
        )
    }

    pub fn channel_inactive() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "channel_inactive",
            "Channel is inactive",
        )
    }

    pub fn invalid_idempotency_key() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "invalid_idempotency_key",
            "Idempotency-Key is invalid",
        )
    }

    pub fn idempotency_unsupported() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "idempotency_unsupported",
            "This write cannot be deduplicated",
        )
    }

    pub fn idempotency_reused() -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "idempotency_key_reused",
            "Idempotency-Key was reused with a different request",
        )
    }

    pub fn idempotency_in_progress() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "idempotency_key_in_progress",
            "Idempotency-Key is already in progress",
        )
    }

    pub fn idempotency_unknown() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "idempotency_outcome_unknown",
            "The previous request committed but the response was lost",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            Json(ErrorBody {
                error: ErrorDetail {
                    code: self.code,
                    message: self.message,
                    details: Map::new(),
                    fields: Map::new(),
                },
            }),
        )
            .into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        if self.code == "idempotency_key_in_progress" {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}
