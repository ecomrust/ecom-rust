#![allow(unexpected_cfgs)]

macro_rules! world {
    ($world:literal, $cfg:meta) => {
        #[cfg($cfg)]
        wit_bindgen::generate!({
            world: $world,
            path: "../../wit/v1",
            pub_export_macro: true,
        });
    };
}

world!(
    "tax",
    not(any(
        ecom_plugin_payment,
        feature = "payment",
        feature = "delivery-rate",
        feature = "email-delivery",
        feature = "pricing",
        feature = "inventory",
        feature = "search",
        feature = "extension",
        feature = "extension-hook",
        feature = "extension-route",
        feature = "extension-job",
        feature = "extension-calculator",
        feature = "extension-checkout"
    ))
);
world!("payment", any(ecom_plugin_payment, feature = "payment"));
world!(
    "delivery-rate",
    all(
        feature = "delivery-rate",
        not(any(ecom_plugin_payment, feature = "payment"))
    )
);
world!(
    "email-delivery",
    all(
        feature = "email-delivery",
        not(any(
            ecom_plugin_payment,
            feature = "payment",
            feature = "delivery-rate"
        ))
    )
);
world!(
    "pricing",
    all(
        feature = "pricing",
        not(any(
            ecom_plugin_payment,
            feature = "payment",
            feature = "delivery-rate",
            feature = "email-delivery"
        ))
    )
);
world!(
    "inventory",
    all(
        feature = "inventory",
        not(any(
            ecom_plugin_payment,
            feature = "payment",
            feature = "delivery-rate",
            feature = "email-delivery",
            feature = "pricing"
        ))
    )
);
world!(
    "search",
    all(
        feature = "search",
        not(any(
            ecom_plugin_payment,
            feature = "payment",
            feature = "delivery-rate",
            feature = "email-delivery",
            feature = "pricing",
            feature = "inventory"
        ))
    )
);
world!(
    "extension",
    all(
        feature = "extension",
        not(any(
            ecom_plugin_payment,
            feature = "payment",
            feature = "delivery-rate",
            feature = "email-delivery",
            feature = "pricing",
            feature = "inventory",
            feature = "search"
        ))
    )
);

macro_rules! extension_world {
    ($world:literal, $feature:literal) => {
        world!(
            $world,
            all(
                feature = $feature,
                not(any(
                    ecom_plugin_payment,
                    feature = "payment",
                    feature = "delivery-rate",
                    feature = "email-delivery",
                    feature = "pricing",
                    feature = "inventory",
                    feature = "search",
                    feature = "extension"
                ))
            )
        );
    };
}

extension_world!("extension-hook", "extension-hook");
extension_world!("extension-route", "extension-route");
extension_world!("extension-job", "extension-job");
extension_world!("extension-calculator", "extension-calculator");
extension_world!("extension-checkout", "extension-checkout");

pub mod prelude {
    pub use crate::Plugin;
    pub use crate::ecom::plugin::types::{Address, CallContext, HostError, Money, PluginError};
    #[cfg(all(
        any(feature = "extension", feature = "extension-calculator"),
        not(any(
            ecom_plugin_payment,
            feature = "payment",
            feature = "delivery-rate",
            feature = "email-delivery",
            feature = "pricing",
            feature = "inventory",
            feature = "search"
        ))
    ))]
    pub use crate::exports::ecom::plugin::calculator::{
        Binding, CalcRequest, CalcResult, Guest as Calculator, Target,
    };
    #[cfg(all(
        any(feature = "extension", feature = "extension-checkout"),
        not(any(
            ecom_plugin_payment,
            feature = "payment",
            feature = "delivery-rate",
            feature = "email-delivery",
            feature = "pricing",
            feature = "inventory",
            feature = "search"
        ))
    ))]
    pub use crate::exports::ecom::plugin::checkout_requirement::{
        Binding as RequirementBinding, Guest as CheckoutRequirement, Requirement,
    };
    #[cfg(all(
        feature = "delivery-rate",
        not(any(ecom_plugin_payment, feature = "payment"))
    ))]
    pub use crate::exports::ecom::plugin::delivery_rate_provider::{
        Binding, Estimate, Guest as DeliveryRateProvider, RateRequest, Service, ServiceCatalog,
    };
    #[cfg(all(
        feature = "email-delivery",
        not(any(ecom_plugin_payment, feature = "payment", feature = "delivery-rate"))
    ))]
    pub use crate::exports::ecom::plugin::email_delivery_provider::{
        Attachment, Binding, Guest as EmailDeliveryProvider, Mailbox, Message, Receipt,
    };
    #[cfg(all(
        any(feature = "extension", feature = "extension-hook"),
        not(any(
            ecom_plugin_payment,
            feature = "payment",
            feature = "delivery-rate",
            feature = "email-delivery",
            feature = "pricing",
            feature = "inventory",
            feature = "search"
        ))
    ))]
    pub use crate::exports::ecom::plugin::hook::{Guest as Hook, HookInput, HookKind, HookOutput};
    #[cfg(all(
        feature = "inventory",
        not(any(
            ecom_plugin_payment,
            feature = "payment",
            feature = "delivery-rate",
            feature = "email-delivery",
            feature = "pricing"
        ))
    ))]
    pub use crate::exports::ecom::plugin::inventory_provider::{
        Binding, Guest as InventoryProvider, StockLevel,
    };
    #[cfg(all(
        any(feature = "extension", feature = "extension-job"),
        not(any(
            ecom_plugin_payment,
            feature = "payment",
            feature = "delivery-rate",
            feature = "email-delivery",
            feature = "pricing",
            feature = "inventory",
            feature = "search"
        ))
    ))]
    pub use crate::exports::ecom::plugin::job_runner::{Guest as JobRunner, Job, JobResult};
    pub use crate::exports::ecom::plugin::lifecycle::{Guest as Lifecycle, SetupIssue};
    #[cfg(any(ecom_plugin_payment, feature = "payment"))]
    pub use crate::exports::ecom::plugin::payment_provider::{
        Binding, ChargeRequest, Guest as PaymentProvider, ModifyRequest, Outcome, PaymentResult,
        Purchase,
    };
    #[cfg(all(
        feature = "pricing",
        not(any(
            ecom_plugin_payment,
            feature = "payment",
            feature = "delivery-rate",
            feature = "email-delivery"
        ))
    ))]
    pub use crate::exports::ecom::plugin::pricing_provider::{
        Binding, Guest as PricingProvider, Price, PriceAnswer, PriceQuery, PricingContext,
    };
    #[cfg(all(
        any(feature = "extension", feature = "extension-route"),
        not(any(
            ecom_plugin_payment,
            feature = "payment",
            feature = "delivery-rate",
            feature = "email-delivery",
            feature = "pricing",
            feature = "inventory",
            feature = "search"
        ))
    ))]
    pub use crate::exports::ecom::plugin::route_handler::{
        Guest as RouteHandler, RouteRequest, RouteResponse,
    };
    #[cfg(all(
        feature = "search",
        not(any(
            ecom_plugin_payment,
            feature = "payment",
            feature = "delivery-rate",
            feature = "email-delivery",
            feature = "pricing",
            feature = "inventory"
        ))
    ))]
    pub use crate::exports::ecom::plugin::search_provider::{
        Binding, CustomFieldDef, FacetsResult, Guest as SearchProvider, IndexDocument,
        SearchRequest, SearchResult,
    };
    #[cfg(not(any(
        ecom_plugin_payment,
        feature = "payment",
        feature = "delivery-rate",
        feature = "email-delivery",
        feature = "pricing",
        feature = "inventory",
        feature = "search",
        feature = "extension",
        feature = "extension-hook",
        feature = "extension-route",
        feature = "extension-job",
        feature = "extension-calculator",
        feature = "extension-checkout"
    )))]
    pub use crate::exports::ecom::plugin::tax_provider::{
        Binding, Filing, Guest as TaxProvider, ItemTax, RecordedLine, TaxCode, TaxRequest,
    };
}

pub use exports::ecom::plugin::lifecycle::Guest as Lifecycle;
#[cfg(any(ecom_plugin_payment, feature = "payment"))]
pub use exports::ecom::plugin::payment_provider::Guest as PaymentProvider;
#[cfg(not(any(
    ecom_plugin_payment,
    feature = "payment",
    feature = "delivery-rate",
    feature = "email-delivery",
    feature = "pricing",
    feature = "inventory",
    feature = "search",
    feature = "extension",
    feature = "extension-hook",
    feature = "extension-route",
    feature = "extension-job",
    feature = "extension-calculator",
    feature = "extension-checkout"
)))]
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

/// Native test harness. The fake host denies an import that was not granted.
#[cfg(all(feature = "test", not(target_arch = "wasm32")))]
pub mod test {
    /// In-memory host used by plugin unit tests.
    #[derive(Clone, Debug, Default)]
    pub struct FakeHost {
        grants: Vec<(String, String)>,
    }

    impl FakeHost {
        pub fn grant(mut self, kind: &str, value: &str) -> Self {
            self.grants.push((kind.to_string(), value.to_string()));
            self
        }

        pub fn http_send(&self, host: &str) -> Result<(), &'static str> {
            if self
                .grants
                .iter()
                .any(|(kind, value)| kind == "http" && value == host)
            {
                Ok(())
            } else {
                Err("capability_denied")
            }
        }
    }
}
