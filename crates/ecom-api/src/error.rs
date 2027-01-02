use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: &'static str,
    pub details: Map<String, Value>,
    pub fields: BTreeMap<String, Vec<String>>,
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
    fields: BTreeMap<String, Vec<String>>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
            details: Map::new(),
            fields: BTreeMap::new(),
        }
    }

    pub fn with_field(mut self, field: &str, message: impl Into<String>) -> Self {
        self.fields
            .entry(field.into())
            .or_default()
            .push(message.into());
        self
    }

    pub fn store_required() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "store_required",
            "X-Ecom-Store-Id is required",
        )
    }

    pub fn seller_required() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "seller_required",
            "X-Ecom-Seller-Id is required",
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

    pub fn request_too_large() -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_too_large",
            "Request body is too large",
        )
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
            .with_field("slug", "is already used")
    }

    pub fn from_workflow(err: ecom_kernel::ports::dto::WorkflowError) -> Self {
        match err.code {
            "not_found" => Self::not_found(),
            "slug_taken" => Self::slug_taken(),
            "sku_taken" => Self::new(StatusCode::CONFLICT, "sku_taken", "SKU is already used")
                .with_field("sku", "is already used"),
            "last_variant" => Self::new(
                StatusCode::CONFLICT,
                "last_variant",
                "A product keeps at least one variant",
            ),
            "option_value_in_use" => Self::new(
                StatusCode::CONFLICT,
                "option_value_in_use",
                "A variant uses this option value",
            ),
            "file_too_large" => Self::request_too_large(),
            "invalid_csv" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_csv",
                "This file is not a readable CSV. Save it as UTF-8 CSV with one header row.",
            )
            .with_field("file", err.message),
            "import_in_progress" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "import_in_progress",
                "This import is still running",
            ),
            "missing_required_fields" => {
                let mut out = Self::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "missing_required_fields",
                    "Map every required field",
                );
                let fields: Vec<&str> = err.message.split(',').collect();
                out.details
                    .insert("fields".into(), serde_json::json!(fields));
                fields
                    .into_iter()
                    .fold(out, |out, field| out.with_field(field, "must be mapped"))
            }
            code @ ("duplicate_column" | "unknown_column") => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                "The column mapping is invalid",
            )
            .with_field("mappings", err.message),
            code @ ("import_not_mapping" | "import_not_completed" | "no_failed_rows") => {
                Self::new(StatusCode::CONFLICT, code, "This import cannot do that now")
            }
            "upload_not_found" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "upload_not_found",
                "Uploaded file was not found",
            ),
            "attachment_must_be_private" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "attachment_must_be_private",
                "The file must be uploaded privately",
            ),
            "invalid_name" => Self::validation().with_field("name", err.message),
            "invalid_price" => Self::validation().with_field("price", err.message),
            "invalid_stock" => Self::validation().with_field("stock", err.message),
            "validation_error" => match err.field {
                Some(field) => Self::validation().with_field(field, err.message),
                None => Self::validation(),
            },
            "unsupported_file_type" => Self::validation(),
            "conflict" => Self::new(
                StatusCode::CONFLICT,
                "conflict",
                "Request conflicts with the current state",
            ),
            "invalid_transition" => Self::new(
                StatusCode::CONFLICT,
                "invalid_transition",
                "That status change is not allowed",
            ),
            "concurrent_update" => Self::new(
                StatusCode::CONFLICT,
                "concurrent_update",
                "The record is being changed",
            ),
            "access_denied" => Self::access_denied(),
            code @ ("invalid_webhook_url" | "blocked_address") => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                "Enter a public HTTPS address",
            )
            .with_field("url", err.message),
            "invalid_subscription" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_subscription",
                "One of the events is not valid",
            )
            .with_field("subscriptions", "contains an invalid event"),
            "url_taken" => Self::new(
                StatusCode::CONFLICT,
                "url_taken",
                "Another webhook uses this URL",
            )
            .with_field("url", "is already used"),
            "endpoint_disabled" => Self::new(
                StatusCode::CONFLICT,
                "endpoint_disabled",
                "Turn this webhook on first",
            ),
            "authentication_required" => Self::authentication_required(),
            "rate_limit_exceeded" => Self::rate_limit_exceeded(),
            "provider_refused" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "provider_refused",
                "Provider refused the request",
            ),
            "provider_unavailable" => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "provider_unavailable",
                "Provider is unavailable",
            ),
            "plugin_unavailable" => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "plugin_unavailable",
                "Plugin is unavailable",
            ),
            "not_orderable" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "not_orderable",
                "Variant is not orderable",
            ),
            "quantity_below_catalog_rule" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "quantity_below_catalog_rule",
                "Quantity is below the catalog rule",
            ),
            "company_too_deep" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "company_too_deep",
                "A company tree is at most 5 levels",
            ),
            "company_cycle" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "company_cycle",
                "A company cannot move under its descendant",
            ),
            "company_not_purchasable" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "company_not_purchasable",
                "Company is no longer purchasable",
            ),
            "root_must_be_company" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "root_must_be_company",
                "A root company cannot be a division",
            ),
            "audience_required" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "audience_required",
                "Activate a catalog after assigning it",
            ),
            "too_many_breaks" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "too_many_breaks",
                "A price ladder holds at most 10 breaks",
            ),
            "rising_ladder" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "rising_ladder",
                "A higher quantity cannot cost more",
            ),
            "already_member" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "already_member",
                "Customer is already a member",
            ),
            "invalid_role" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_role",
                "Role must be admin or buyer",
            ),
            "must_be_legal_entity" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "must_be_legal_entity",
                "Tax records attach to a legal-entity company",
            ),
            "reason_not_offered" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "reason_not_offered",
                "Exemption reason is not offered",
            ),
            "invitation_invalid" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invitation_invalid",
                "Invitation is not valid",
            ),
            "customer_anonymized" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "customer_anonymized",
                "Customer is anonymized",
            ),
            "negative_stock" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "negative_stock",
                "On-hand stock cannot go below zero",
            ),
            "conflicting_correction" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "conflicting_correction",
                "Send adjustment or count_on_hand, not both",
            ),
            "quantity_overflow" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "quantity_overflow",
                "Stock quantity is too large",
            ),
            "name_taken" => Self::new(StatusCode::CONFLICT, "name_taken", "Name is already used")
                .with_field("name", "is already used"),
            "default_location" => Self::new(
                StatusCode::CONFLICT,
                "default_location",
                "The default stock location must stay",
            ),
            "inactive_default_location" => Self::new(
                StatusCode::CONFLICT,
                "inactive_default_location",
                "The default stock location must be active",
            )
            .with_field("active", "the default stock location must be active"),
            "incoming_stock" => Self::new(
                StatusCode::CONFLICT,
                "incoming_stock",
                "This stock level still has units in transit",
            ),
            "not_editable" => Self::new(
                StatusCode::CONFLICT,
                "not_editable",
                "This record can no longer be edited",
            ),
            code @ ("same_location"
            | "items_required"
            | "duplicate_variant"
            | "location_deleted"
            | "in_transit_resolution_required"
            | "no_items_received"
            | "repeated_item"
            | "item_not_on_document"
            | "invalid_receipt_quantity"
            | "rejection_reason_required") => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                "The stock transfer request is invalid",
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
            "delivery_method_required" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "delivery_method_required",
                "Delivery method is unavailable",
            )
            .with_field("delivery_method_id", "is unavailable"),
            "delivery_unavailable" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "delivery_unavailable",
                "Delivery is unavailable",
            ),
            "rate_not_on_fulfillment" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "rate_not_on_fulfillment",
                "Rate is not on this fulfillment",
            )
            .with_field("selected_delivery_rate_id", "is not on this fulfillment"),
            "order_not_paid" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "order_not_paid",
                "Order is not paid",
            ),
            "backordered_units" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "backordered_units",
                "Some units are backordered",
            ),
            "dispatch_in_progress" => Self::new(
                StatusCode::CONFLICT,
                "dispatch_in_progress",
                "Fulfillment is being dispatched",
            ),
            "order_not_placed" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "order_not_placed",
                "Order is not placed",
            ),
            "cannot_fulfill" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "cannot_fulfill",
                "Fulfillment cannot be fulfilled",
            ),
            "not_in_fulfillment" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "not_in_fulfillment",
                "Item is not in this fulfillment",
            )
            .with_field("items", "names an item outside this fulfillment"),
            "insufficient_quantity" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "insufficient_quantity",
                "More units than the fulfillment holds",
            )
            .with_field("items", "exceeds the fulfillment quantity"),
            "checkout_incomplete" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "checkout_incomplete",
                "Checkout requirements are unmet",
            ),
            "provider_outcome_unknown" => Self::new(
                StatusCode::CONFLICT,
                "provider_outcome_unknown",
                "Payment outcome is unknown",
            ),
            "payment_failed" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "payment_failed",
                "Payment failed",
            ),
            "payment_in_flight" => Self::new(
                StatusCode::CONFLICT,
                "payment_in_flight",
                "Payment is still processing",
            ),
            code @ ("payment_in_progress" | "capture_in_flight") => {
                Self::new(StatusCode::CONFLICT, code, "Payment is still processing")
            }
            "refund_amount_exceeds_balance" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "refund_amount_exceeds_balance",
                "The refund is more than the remaining balance",
            )
            .with_field("amount", "is more than the remaining balance"),
            code @ ("payment_not_capturable"
            | "payment_not_voidable"
            | "payment_not_refundable"
            | "capture_exceeds_payment_amount"
            | "capture_exceeds_amount_owed"
            | "partial_capture_unsupported") => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                "The payment action is not allowed",
            ),
            "not_cancellable" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "not_cancellable",
                "Order cannot be canceled",
            ),
            "cart_completed" => {
                Self::new(StatusCode::CONFLICT, "cart_completed", "Cart is completed")
            }
            "completion_in_progress" => Self::new(
                StatusCode::CONFLICT,
                "completion_in_progress",
                "Checkout is in progress",
            ),
            "cart_locked_by_payment" => Self::new(
                StatusCode::CONFLICT,
                "cart_locked_by_payment",
                "Cart is locked by its payment",
            ),
            "cart_changed" => Self::new(StatusCode::CONFLICT, "cart_changed", "Cart changed"),
            "invalid_return_url" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_return_url",
                "Return URL is not on an allowed origin",
            )
            .with_field("return_url", "is not on an allowed origin"),
            code @ ("sessions_unsupported" | "session_required") => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                "The payment method cannot be used this way",
            ),
            "payment_method_in_use" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "payment_method_in_use",
                "Payments are still open on this method",
            ),
            "unknown_provider" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown_provider",
                "Payment provider is not installed",
            )
            .with_field("provider", "is not installed"),
            "bad_signature" => Self::new(
                StatusCode::UNAUTHORIZED,
                "bad_signature",
                "Webhook signature is invalid",
            ),
            "invalid_webhook" => Self::new(
                StatusCode::BAD_REQUEST,
                "invalid_webhook",
                "Webhook was refused",
            ),
            "session_not_open" => Self::new(
                StatusCode::CONFLICT,
                "session_not_open",
                "Payment session is not open",
            ),
            "payment_method_unavailable" | "nothing_owed" | "no_payment_found" => {
                Self::validation()
            }
            "invalid_credentials" => Self::invalid_credentials(),
            "stale_object" => Self::new(
                StatusCode::CONFLICT,
                "stale_object",
                "The record was changed",
            ),
            "code_taken" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "code_taken",
                "Code is already used",
            )
            .with_field("code", "is already used"),
            "label_taken" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "label_taken",
                "Label is already used",
            )
            .with_field("label", "is already used"),
            "customer_has_orders" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "customer_has_orders",
                "Customer has orders",
            ),
            "promotion_already_used" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "promotion_already_used",
                "Promotion has been used on an order",
            ),
            code @ ("unknown_kind"
            | "calculator_not_allowed"
            | "duplicate_rule"
            | "coupon_code_not_found"
            | "coupon_code_expired"
            | "coupon_code_max_usage"
            | "coupon_code_unavailable"
            | "coupon_code_already_applied"
            | "coupon_code_used"
            | "coupon_code_better_exists"
            | "promotion_limit_reached") => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                "The promotion request is invalid",
            ),
            code @ ("cannot_change_once_used"
            | "cannot_destroy_used_gift_card"
            | "store_credit_in_use"
            | "gift_card_expired"
            | "gift_card_canceled"
            | "gift_card_already_redeemed"
            | "gift_card_no_amount_remaining"
            | "gift_card_customer_not_logged_in"
            | "gift_card_mismatched_customer"
            | "gift_card_mismatched_currency"
            | "gift_card_using_store_credit"
            | "gift_card_held_by_another_order"
            | "gift_card_already_applied"
            | "store_credit_using_gift_card"
            | "no_store_credit"
            | "insufficient_store_credit") => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                "The gift card or store credit request is invalid",
            ),
            "cannot_delete_default_tax_category" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "cannot_delete_default_tax_category",
                "The default tax category cannot be deleted",
            ),
            "tax_category_default_required" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "tax_category_default_required",
                "A store keeps one default tax category",
            )
            .with_field("is_default", "cannot be unset"),
            "tax_calculation_refused" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "tax_calculation_refused",
                "Tax could not be calculated",
            ),
            "currency_mismatch" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "currency_mismatch",
                "Currency does not match",
            ),
            code @ ("quantity_exceeds_returnable"
            | "outside_return_window"
            | "not_shipped"
            | "item_not_on_order"
            | "no_items_to_return"
            | "not_approved"
            | "not_received"
            | "not_approvable"
            | "not_cancelable"
            | "already_received"
            | "invalid_quantity"
            | "item_not_on_record"
            | "refund_amount_required"
            | "refund_exceeds_balance"
            | "refund_exceeds_paid"
            | "no_refundable_payments"
            | "customer_required"
            | "order_canceled") => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                "The return request is invalid",
            ),
            "plugin_fee_not_editable" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "plugin_fee_not_editable",
                "This fee cannot be edited",
            ),
            "invalid_timezone" => Self::validation().with_field("timezone", err.message),
            "invalid_sender_email" => Self::validation().with_field("sender_email", err.message),
            "invalid_support_email" => Self::validation().with_field("support_email", err.message),
            "feature_disabled" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "feature_disabled",
                "Marketplace is not enabled",
            ),
            code @ ("requirements_incomplete"
            | "already_submitted"
            | "already_approved"
            | "not_submittable"
            | "not_reopenable"
            | "not_rejectable"
            | "not_suspendable"
            | "already_suspended"
            | "cannot_reject_approved"
            | "not_invitable"
            | "payout_in_flight"
            | "duplicate_requirement"
            | "unknown_requirement_kind"
            | "submissions_not_accepted"
            | "requirement_inactive"
            | "file_required"
            | "already_accepted"
            | "already_rejected"
            | "already_waived") => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                "The seller request is invalid",
            ),
            _ => Self::internal(),
        }
    }

    pub fn from_identity(err: ecom_identity::IdentityError) -> Self {
        match err.code {
            "invalid_credentials" => Self::invalid_credentials(),
            "invalid_token" => Self::invalid_token(),
            "validation_error" => {
                let field = [
                    "email",
                    "password",
                    "first_name",
                    "last_name",
                    "phone",
                    "store_name",
                    "country_code",
                ]
                .into_iter()
                .find(|field| err.message.contains(field));
                match field {
                    Some(field) => Self::validation().with_field(field, err.message),
                    None => Self::validation(),
                }
            }
            "setup_unavailable" => Self::new(
                StatusCode::NOT_FOUND,
                "setup_unavailable",
                "Setup is unavailable",
            ),
            "invalid_refresh_token" => Self::invalid_refresh_token(),
            "invalid_reset_token" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_reset_token",
                "Reset token is invalid or expired",
            ),
            "refresh_in_progress" => Self::new(
                StatusCode::CONFLICT,
                "refresh_in_progress",
                "Refresh is already in progress",
            ),
            "not_found" => Self::new(
                StatusCode::NOT_FOUND,
                "record_not_found",
                "Record was not found",
            ),
            "invitation_invalid" => Self::new(
                StatusCode::CONFLICT,
                "invitation_invalid",
                "Invitation is invalid",
            ),
            "already_member" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "already_member",
                "Already a member",
            ),
            "invalid_role" => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_role",
                "Role is invalid",
            ),
            _ => Self::internal(),
        }
    }

    pub fn invalid_refresh_token() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "invalid_refresh_token",
            "Refresh token is invalid",
        )
    }

    pub fn origin_not_allowed() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
            "Origin is not allowed",
        )
    }

    pub fn rate_limit_exceeded() -> Self {
        Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_exceeded",
            "Too many requests",
        )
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

    pub fn trade_access_required() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "trade_access_required",
            "Trade access is required",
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
                    details: self.details,
                    fields: self.fields,
                },
            }),
        )
            .into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        if matches!(
            self.code,
            "idempotency_key_in_progress" | "concurrent_update"
        ) {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}
