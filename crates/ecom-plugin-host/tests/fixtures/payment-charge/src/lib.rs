use ecom_plugin_sdk::exports::ecom::plugin::payment_provider::{
    Guest as PaymentProvider, PaymentResult, PaymentSource, Session, SessionRequest, SessionState,
    Settlement, SetupSession, WebhookResult,
};
use ecom_plugin_sdk::prelude::*;

struct FixturePayment;

impl Plugin for FixturePayment {}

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

fn unsupported<T>() -> Result<T, PluginError> {
    Err(PluginError::Unsupported)
}

impl PaymentProvider for FixturePayment {
    fn available(
        _ctx: CallContext,
        _binding: Binding,
        _purchase: Purchase,
    ) -> Result<bool, PluginError> {
        Ok(true)
    }

    fn authorize(
        _ctx: CallContext,
        _binding: Binding,
        request: ChargeRequest,
    ) -> Result<PaymentResult, PluginError> {
        Ok(succeeded(format!("fixture-auth-{}", request.payment_id)))
    }

    fn charge(
        _ctx: CallContext,
        _binding: Binding,
        request: ChargeRequest,
    ) -> Result<PaymentResult, PluginError> {
        Ok(succeeded(format!("fixture-charge-{}", request.payment_id)))
    }

    fn capture(
        _ctx: CallContext,
        _binding: Binding,
        _request: ModifyRequest,
    ) -> Result<PaymentResult, PluginError> {
        unsupported()
    }

    fn void(
        _ctx: CallContext,
        _binding: Binding,
        _request: ModifyRequest,
    ) -> Result<PaymentResult, PluginError> {
        unsupported()
    }

    fn refund(
        _ctx: CallContext,
        _binding: Binding,
        _request: ModifyRequest,
    ) -> Result<PaymentResult, PluginError> {
        unsupported()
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
    ) -> Result<
        Vec<ecom_plugin_sdk::exports::ecom::plugin::payment_provider::AgentHandler>,
        PluginError,
    > {
        Ok(Vec::new())
    }

    fn agent_requirements(
        _ctx: CallContext,
        _binding: Binding,
    ) -> Result<
        Vec<ecom_plugin_sdk::exports::ecom::plugin::payment_provider::AgentRequirement>,
        PluginError,
    > {
        Ok(Vec::new())
    }
}

ecom_plugin_sdk::export_plugin!(FixturePayment);
