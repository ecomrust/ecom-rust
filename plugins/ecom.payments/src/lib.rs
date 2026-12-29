use ecom_plugin_sdk::exports::ecom::plugin::payment_provider::{
    AgentHandler, AgentRequirement, Guest as PaymentProvider, PaymentResult, PaymentSource,
    Session, SessionRequest, SessionState, Settlement, SetupSession, WebhookResult,
};
use ecom_plugin_sdk::prelude::*;

struct Payments;

impl Plugin for Payments {}

fn succeeded(reference: String) -> PaymentResult {
    PaymentResult {
        outcome: Outcome::Succeeded,
        reference: Some(reference),
        operation_reference: None,
        failure: None,
        risk: None,
        source: None,
        test: true,
        provider_data: "{}".to_string(),
    }
}

fn outcome_for(request: &ChargeRequest, reference: String) -> PaymentResult {
    // Test hook: provider_data may ask for unknown so the host must not coerce it to failed.
    if request.provider_data.contains("\"outcome\":\"unknown\"")
        || request.provider_data.contains("\"outcome\": \"unknown\"")
    {
        return PaymentResult {
            outcome: Outcome::Unknown,
            reference: Some(reference),
            operation_reference: None,
            failure: None,
            risk: None,
            source: None,
            test: true,
            provider_data: request.provider_data.clone(),
        };
    }
    succeeded(reference)
}

/// Offline changes only record what staff did, so they succeed even without a stored reference.
fn modified(request: ModifyRequest) -> PaymentResult {
    let reference = if request.reference.is_empty() {
        format!("offline-{}", request.payment_id)
    } else {
        request.reference
    };
    PaymentResult {
        operation_reference: Some(format!("offline-{}", request.operation_id)),
        ..succeeded(reference)
    }
}

fn unsupported<T>() -> Result<T, PluginError> {
    Err(PluginError::Unsupported)
}

impl PaymentProvider for Payments {
    fn available(
        _ctx: CallContext,
        _binding: Binding,
        _purchase: Purchase,
    ) -> Result<bool, PluginError> {
        // source_optional: offline checkout does not need a saved source.
        Ok(true)
    }

    fn authorize(
        _ctx: CallContext,
        _binding: Binding,
        request: ChargeRequest,
    ) -> Result<PaymentResult, PluginError> {
        Ok(outcome_for(
            &request,
            format!("offline-{}", request.payment_id),
        ))
    }

    fn charge(
        _ctx: CallContext,
        _binding: Binding,
        request: ChargeRequest,
    ) -> Result<PaymentResult, PluginError> {
        Ok(outcome_for(
            &request,
            format!("offline-{}", request.payment_id),
        ))
    }

    fn capture(
        _ctx: CallContext,
        _binding: Binding,
        request: ModifyRequest,
    ) -> Result<PaymentResult, PluginError> {
        Ok(modified(request))
    }

    fn void(
        _ctx: CallContext,
        _binding: Binding,
        request: ModifyRequest,
    ) -> Result<PaymentResult, PluginError> {
        Ok(modified(request))
    }

    fn refund(
        _ctx: CallContext,
        _binding: Binding,
        request: ModifyRequest,
    ) -> Result<PaymentResult, PluginError> {
        Ok(modified(request))
    }

    fn dashboard_url(_ctx: CallContext, _binding: Binding, _reference: String) -> Option<String> {
        None
    }

    fn create_session(
        _ctx: CallContext,
        _binding: Binding,
        _request: SessionRequest,
    ) -> Result<SessionState, PluginError> {
        unsupported()
    }

    fn update_session(
        _ctx: CallContext,
        _binding: Binding,
        _session: Session,
        _request: SessionRequest,
    ) -> Result<SessionState, PluginError> {
        unsupported()
    }

    fn complete_session(
        _ctx: CallContext,
        _binding: Binding,
        _session: Session,
        _client_data: String,
    ) -> Result<Settlement, PluginError> {
        unsupported()
    }

    fn cancel_session(
        _ctx: CallContext,
        _binding: Binding,
        _session: Session,
    ) -> Result<bool, PluginError> {
        unsupported()
    }

    fn create_setup_session(
        _ctx: CallContext,
        _binding: Binding,
        _setup: SetupSession,
        _client_data: String,
    ) -> Result<SessionState, PluginError> {
        unsupported()
    }

    fn complete_setup_session(
        _ctx: CallContext,
        _binding: Binding,
        _setup: SetupSession,
        _client_data: String,
    ) -> Result<PaymentSource, PluginError> {
        unsupported()
    }

    fn remove_source(
        _ctx: CallContext,
        _binding: Binding,
        _source: PaymentSource,
    ) -> Result<(), PluginError> {
        unsupported()
    }

    fn parse_webhook(
        _ctx: CallContext,
        _binding: Binding,
        _headers: Vec<(String, String)>,
        _body: Vec<u8>,
    ) -> Result<WebhookResult, PluginError> {
        unsupported()
    }

    fn agent_handlers(
        _ctx: CallContext,
        _binding: Binding,
    ) -> Result<Vec<AgentHandler>, PluginError> {
        Ok(Vec::new())
    }

    fn agent_requirements(
        _ctx: CallContext,
        _binding: Binding,
    ) -> Result<Vec<AgentRequirement>, PluginError> {
        Ok(Vec::new())
    }
}

ecom_plugin_sdk::export_plugin!(Payments);
