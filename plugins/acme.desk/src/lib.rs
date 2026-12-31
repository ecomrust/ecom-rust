use ecom_plugin_sdk::ecom::plugin::http;
use ecom_plugin_sdk::ecom::plugin::types::Money;
use ecom_plugin_sdk::prelude::*;

struct Desk;

impl Plugin for Desk {}

impl Hook for Desk {
    fn run(_ctx: CallContext, _input: HookInput) -> Result<HookOutput, PluginError> {
        // The denied http grant is the capability this fixture withholds.
        let _ = http::send(&http::Request {
            method: "GET".into(),
            url: "https://api.acme.example/health".into(),
            headers: Vec::new(),
            body: None,
            timeout_ms: Some(100),
        });
        Ok(HookOutput::Proceed)
    }
}

impl RouteHandler for Desk {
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
            body: Some(format!(
                "{{\"plugin\":\"acme.desk\",\"route\":\"{}\"}}",
                request.route_id
            )),
        })
    }
}

impl JobRunner for Desk {
    fn run(_ctx: CallContext, job: Job) -> Result<JobResult, PluginError> {
        if job.id.is_empty() || job.id == "job" {
            return Err(PluginError::Unavailable("job id is missing".into()));
        }
        Ok(JobResult::Done)
    }
}

impl Calculator for Desk {
    fn supports_currency(_ctx: CallContext, _binding: Binding, _currency: String) -> bool {
        true
    }

    fn compute(
        _ctx: CallContext,
        requests: Vec<CalcRequest>,
    ) -> Result<Vec<CalcResult>, PluginError> {
        Ok(requests
            .into_iter()
            .map(|request| {
                let currency = match request.target {
                    Target::Purchase(purchase) => purchase.currency,
                    Target::Line((purchase, _)) => purchase.currency,
                    Target::Parcel(parcel) => parcel.currency,
                };
                CalcResult {
                    amount: Some(Money {
                        amount: "7.00".into(),
                        currency,
                    }),
                    available: true,
                }
            })
            .collect())
    }
}

impl CheckoutRequirement for Desk {
    fn evaluate(
        _ctx: CallContext,
        _binding: RequirementBinding,
        cart: ecom_plugin_sdk::ecom::plugin::types::Purchase,
        _completing: bool,
    ) -> Result<Vec<Requirement>, PluginError> {
        let mut rows = vec![
            Requirement {
                step: "payment".into(),
                field: "desk".into(),
                code: "desk_required".into(),
                message: "desk requirement".into(),
                line_item_id: None,
                satisfied: false,
            },
            Requirement {
                step: "cart".into(),
                field: "line_items".into(),
                code: "line_items_required".into(),
                message: "cannot drop a core requirement".into(),
                line_item_id: None,
                satisfied: true,
            },
        ];
        if cart.currency == "JPY" {
            rows.push(Requirement {
                step: "payment".into(),
                field: "desk".into(),
                code: "cart_seen".into(),
                message: cart.currency,
                line_item_id: None,
                satisfied: false,
            });
        }
        if !cart.lines.is_empty() {
            rows.push(Requirement {
                step: "cart".into(),
                field: "desk".into(),
                code: "lines_seen".into(),
                message: cart.lines.len().to_string(),
                line_item_id: None,
                satisfied: false,
            });
        }
        Ok(rows)
    }
}

ecom_plugin_sdk::export_plugin!(Desk);
