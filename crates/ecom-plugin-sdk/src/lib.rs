wit_bindgen::generate!({
    world: "tax",
    path: "../../wit/v1",
    pub_export_macro: true,
});

pub mod prelude {
    pub use crate::ecom::plugin::types::{Address, CallContext, PluginError};
    pub use crate::exports::ecom::plugin::lifecycle::{Guest as Lifecycle, SetupIssue};
    pub use crate::exports::ecom::plugin::tax_provider::{
        Binding, Filing, Guest as TaxProvider, ItemTax, RecordedLine, TaxCode, TaxRequest,
    };
    pub use crate::Plugin;
}

pub use exports::ecom::plugin::lifecycle::Guest as Lifecycle;
pub use exports::ecom::plugin::tax_provider::Guest as TaxProvider;

use ecom::plugin::types::{CallContext, PluginError};
use exports::ecom::plugin::lifecycle::SetupIssue;

pub trait Plugin {
    fn self_test() -> Result<(), PluginError> {
        Ok(())
    }

    fn check_connection(_ctx: CallContext, _candidate: String) -> Result<(), PluginError> {
        Ok(())
    }

    fn setup_issues(_ctx: CallContext) -> Result<Vec<SetupIssue>, PluginError> {
        Ok(Vec::new())
    }

    fn on_enable(_ctx: CallContext) -> Result<(), PluginError> {
        Ok(())
    }

    fn on_disable(_ctx: CallContext) -> Result<(), PluginError> {
        Ok(())
    }

    fn on_config_change(_ctx: CallContext, _changed_keys: Vec<String>) -> Result<(), PluginError> {
        Ok(())
    }
}

#[macro_export]
macro_rules! export_plugin {
    ($ty:ident) => {
        impl $crate::exports::ecom::plugin::lifecycle::Guest for $ty {
            fn self_test() -> Result<(), $crate::ecom::plugin::types::PluginError> {
                <$ty as $crate::Plugin>::self_test()
            }

            fn check_connection(
                ctx: $crate::ecom::plugin::types::CallContext,
                candidate: String,
            ) -> Result<(), $crate::ecom::plugin::types::PluginError> {
                <$ty as $crate::Plugin>::check_connection(ctx, candidate)
            }

            fn setup_issues(
                ctx: $crate::ecom::plugin::types::CallContext,
            ) -> Result<
                Vec<$crate::exports::ecom::plugin::lifecycle::SetupIssue>,
                $crate::ecom::plugin::types::PluginError,
            > {
                <$ty as $crate::Plugin>::setup_issues(ctx)
            }

            fn on_enable(
                ctx: $crate::ecom::plugin::types::CallContext,
            ) -> Result<(), $crate::ecom::plugin::types::PluginError> {
                <$ty as $crate::Plugin>::on_enable(ctx)
            }

            fn on_disable(
                ctx: $crate::ecom::plugin::types::CallContext,
            ) -> Result<(), $crate::ecom::plugin::types::PluginError> {
                <$ty as $crate::Plugin>::on_disable(ctx)
            }

            fn on_config_change(
                ctx: $crate::ecom::plugin::types::CallContext,
                changed_keys: Vec<String>,
            ) -> Result<(), $crate::ecom::plugin::types::PluginError> {
                <$ty as $crate::Plugin>::on_config_change(ctx, changed_keys)
            }
        }

        $crate::export!($ty with_types_in $crate);
    };
}
