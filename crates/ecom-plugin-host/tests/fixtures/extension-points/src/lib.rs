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
    fn handle(ctx: CallContext, request: RouteRequest) -> Result<RouteResponse, PluginError> {
        if request.route_id == "enqueue" || request.route_id == "enqueue_fail" {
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
        if request.route_id == "enqueue_fail" {
            return Err(PluginError::Unavailable("route failed after enqueue".into()));
        }
        Ok(RouteResponse {
            status: 200,
            headers: Vec::new(),
            body: Some(format!(
                "{{\"route\":\"{}\",\"surface\":\"{:?}\",\"actor\":\"{:?}\",\"currency\":\"{}\"}}",
                request.route_id, ctx.surface, ctx.actor.kind, ctx.currency
            )),
        })
    }
}

impl JobRunner for FixtureExtension {
    fn run(_ctx: CallContext, job: Job) -> Result<JobResult, PluginError> {
        if job.id.is_empty() || job.id == "job" {
            return Err(PluginError::Unavailable("job id is missing".into()));
        }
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
        cart: ecom_plugin_sdk::ecom::plugin::types::Purchase,
        _completing: bool,
    ) -> Result<Vec<Requirement>, PluginError> {
        let mut rows = vec![Requirement {
            step: "payment".into(),
            field: "plugin".into(),
            code: "desk_required".into(),
            message: format!("{}:{}", cart.currency, cart.lines.len()),
            line_item_id: None,
            satisfied: false,
        }];
        if cart.currency == "JPY" {
            rows.push(Requirement {
                step: "payment".into(),
                field: "plugin".into(),
                code: "cart_seen".into(),
                message: cart.currency.clone(),
                line_item_id: None,
                satisfied: false,
            });
        }
        if !cart.lines.is_empty() {
            rows.push(Requirement {
                step: "cart".into(),
                field: "plugin".into(),
                code: "lines_seen".into(),
                message: cart.lines.len().to_string(),
                line_item_id: None,
                satisfied: false,
            });
        }
        Ok(rows)
    }
}

ecom_plugin_sdk::export_plugin!(FixtureExtension);
