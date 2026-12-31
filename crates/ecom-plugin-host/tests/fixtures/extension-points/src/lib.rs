use ecom_plugin_sdk::ecom::plugin::types::Money;
use ecom_plugin_sdk::prelude::*;

struct FixtureExtension;

impl Plugin for FixtureExtension {}

impl Hook for FixtureExtension {
    fn run(_ctx: CallContext, input: HookInput) -> Result<HookOutput, PluginError> {
        let _ = input;
        Ok(HookOutput::Proceed)
    }
}

impl RouteHandler for FixtureExtension {
    fn handle(_ctx: CallContext, request: RouteRequest) -> Result<RouteResponse, PluginError> {
        if request.route_id == "enqueue" {
            ecom_plugin_sdk::ecom::plugin::jobs::enqueue(
                &ecom_plugin_sdk::ecom::plugin::jobs::EnqueueRequest {
                    job: "once".into(),
                    payload: "{}".into(),
                    run_at: None,
                    dedupe_key: None,
                },
            )
            .map_err(|_| PluginError::Unavailable("enqueue failed".into()))?;
        }
        Ok(RouteResponse {
            status: 200,
            headers: Vec::new(),
            body: Some(format!("{{\"route\":\"{}\"}}", request.route_id)),
        })
    }
}

impl JobRunner for FixtureExtension {
    fn run(_ctx: CallContext, job: Job) -> Result<JobResult, PluginError> {
        let _ = job;
        Ok(JobResult::Done)
    }
}

impl Calculator for FixtureExtension {
    fn supports_currency(_ctx: CallContext, _binding: Binding, _currency: String) -> bool {
        true
    }

    fn compute(
        _ctx: CallContext,
        requests: Vec<CalcRequest>,
    ) -> Result<Vec<CalcResult>, PluginError> {
        Ok(requests
            .into_iter()
            .map(|request| CalcResult {
                amount: Some(Money {
                    amount: "4.00".into(),
                    currency: match request.target {
                        Target::Purchase(purchase) => purchase.currency,
                        Target::Line((purchase, _)) => purchase.currency,
                        Target::Parcel(parcel) => parcel.currency,
                    },
                }),
                available: true,
            })
            .collect())
    }
}

impl CheckoutRequirement for FixtureExtension {
    fn evaluate(
        _ctx: CallContext,
        _binding: RequirementBinding,
        _cart: ecom_plugin_sdk::ecom::plugin::types::Purchase,
        _completing: bool,
    ) -> Result<Vec<Requirement>, PluginError> {
        Ok(vec![Requirement {
            step: "payment".into(),
            field: "plugin".into(),
            code: "desk_required".into(),
            message: "plugin requirement".into(),
            line_item_id: None,
            satisfied: false,
        }])
    }
}

ecom_plugin_sdk::export_plugin!(FixtureExtension);
