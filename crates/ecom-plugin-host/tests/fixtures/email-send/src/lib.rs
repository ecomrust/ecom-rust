use ecom_plugin_sdk::ecom::plugin::core_services::{SmtpMessage, smtp_send};
use ecom_plugin_sdk::prelude::*;

struct FixtureEmail;

impl Plugin for FixtureEmail {}

impl EmailDeliveryProvider for FixtureEmail {
    fn send(
        _ctx: CallContext,
        _binding: Binding,
        message: Message,
    ) -> Result<Receipt, PluginError> {
        let sends = message.attachments.len().max(1);
        let smtp = SmtpMessage {
            host: message.text.unwrap_or_default(),
            port: 587,
            username: None,
            password_secret: None,
            from: message.from.address,
            to: message.to.into_iter().map(|to| to.address).collect(),
            mime: message.subject.into_bytes(),
        };
        let mut message_id = String::new();
        for _ in 0..sends {
            message_id = smtp_send(&smtp).map_err(|err| match err {
                HostError::Denied(reason) => PluginError::Internal(format!("denied {reason}")),
                other => PluginError::Unavailable(format!("{other:?}")),
            })?;
        }
        Ok(Receipt { message_id })
    }
}

ecom_plugin_sdk::export_plugin!(FixtureEmail);
