use ecom_plugin_sdk::exports::ecom::plugin::payment_provider::{
    Guest as PaymentProvider, PaymentResult, PaymentSource, Session, SessionRequest, SessionState,
    Settlement, SetupSession, WebhookResult,
};
use ecom_plugin_sdk::prelude::*;

struct TrapPayment;

impl Plugin for TrapPayment {}

const FIXTURE_BUILD: u8 = if cfg!(ecom_plugin_payment_alt) { 2 } else { 1 };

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

impl PaymentProvider for TrapPayment {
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
        _request: ChargeRequest,
    ) -> Result<PaymentResult, PluginError> {
        panic!("plugin trap");
    }

    fn capture(
        _ctx: CallContext,
        _binding: Binding,
        request: ModifyRequest,
    ) -> Result<PaymentResult, PluginError> {
        Err(PluginError::Refused(
            ecom_plugin_sdk::ecom::plugin::types::Refusal {
                code: "declined".into(),
                message: request.reference,
                details: "{}".into(),
            },
        ))
    }

    fn void(
        _ctx: CallContext,
        _binding: Binding,
        request: ModifyRequest,
    ) -> Result<PaymentResult, PluginError> {
        Err(PluginError::Ambiguous(request.reference))
    }

    fn refund(
        _ctx: CallContext,
        _binding: Binding,
        _request: ModifyRequest,
    ) -> Result<PaymentResult, PluginError> {
        let secret = ecom_plugin_sdk::ecom::plugin::config::binding_secret("secret_key")
            .ok()
            .flatten()
            .unwrap_or_default();
        Err(PluginError::Internal(format!("leaked {secret}")))
    }

    fn dashboard_url(ctx: CallContext, binding: Binding, reference: String) -> Option<String> {
        let _ = std::hint::black_box(FIXTURE_BUILD);
        probe::run(ctx, binding, &reference)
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
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<WebhookResult, PluginError> {
        use ecom_plugin_sdk::exports::ecom::plugin::payment_provider::{
            ModificationAction, ModificationEvent, PaymentEvent, WebhookBatch,
        };
        Ok(WebhookResult::Accepted(WebhookBatch {
            event_id: headers
                .into_iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect(),
            events: vec![PaymentEvent::Modification(ModificationEvent {
                action: ModificationAction::RefundSucceeded,
                reference: String::from_utf8_lossy(&body).into_owned(),
                payment_reference: None,
                provider_data: "{}".into(),
            })],
        }))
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

ecom_plugin_sdk::export_plugin!(TrapPayment);

mod probe {
    use ecom_plugin_sdk::ecom::plugin::core_services::{self, SmtpMessage};
    use ecom_plugin_sdk::ecom::plugin::{config, context, crypto, data, http, storage};
    use ecom_plugin_sdk::prelude::*;

    fn show<T: core::fmt::Debug>(result: Result<T, HostError>) -> String {
        match result {
            Ok(value) => format!("ok:{value:?}"),
            Err(HostError::Denied(_)) => "denied".into(),
            Err(HostError::Unavailable(message)) => format!("unavailable:{message}"),
            Err(other) => format!("{other:?}"),
        }
    }

    pub fn run(ctx: CallContext, binding: Binding, command: &str) -> Option<String> {
        let (name, arg) = command.split_once(' ').unwrap_or((command, ""));
        Some(match name {
            "http" => show(
                http::send(&http::Request {
                    method: "GET".into(),
                    url: arg.into(),
                    headers: vec![("authorization".into(), "Bearer sk_test".into())],
                    body: None,
                    timeout_ms: None,
                })
                .map(|r| format!("{} {}", r.status, String::from_utf8_lossy(&r.body))),
            ),
            "secret" => show(config::binding_secret(arg)),
            "context" => {
                let current = context::current();
                format!(
                    "{} {} {} {}",
                    current.store_id == ctx.store_id,
                    current.idempotency_key,
                    binding.owner_id.unwrap_or_default(),
                    context::now() > 0
                )
            }
            "hmac" => {
                let mac = crypto::hmac(crypto::Digest::Sha256, b"key", arg.as_bytes());
                let same = crypto::constant_time_eq(&mac, &mac.clone());
                format!("{}:{same}", mac.len())
            }
            "tax" => show(
                core_services::tax_rates(
                    &Address {
                        first_name: None,
                        last_name: None,
                        company: None,
                        line1: "1 Main".into(),
                        line2: None,
                        city: "Town".into(),
                        region: None,
                        postal_code: None,
                        country: arg.into(),
                        phone: None,
                    },
                    &[],
                )
                .map(|rows| rows.into_iter().map(|r| r.rate).collect::<Vec<_>>()),
            ),
            "smtp" => show(core_services::smtp_send(&SmtpMessage {
                host: String::new(),
                port: 0,
                username: None,
                password_secret: None,
                from: "a@example.com".into(),
                to: vec!["b@example.com".into()],
                mime: b"Subject: hi\r\n\r\nhi".to_vec(),
            })),
            "data" => show(data::get("orders", "1")),
            "config" => show(config::secret("secret_key")),
            "storage-insert" => show(storage::insert(
                "reviews",
                &[vec![("body".into(), storage::Value::Text(arg.into()))]],
            )),
            "storage-select" => show(storage::select(&storage::SelectQuery {
                table: arg.into(),
                columns: vec!["body".into()],
                filter: vec![],
                order: vec![],
                limit: 20,
                cursor: None,
            })),
            "custom-set" => {
                let (id, value) = arg.split_once(' ').unwrap_or((arg, ""));
                let encoded = format!("\"{value}\"");
                show(data::set_custom_field(
                    "product",
                    id,
                    "note",
                    Some(&encoded),
                ))
            }
            "custom-get" => show(data::get_custom_fields("product", &[arg.into()])),
            "storage-upsert" => show(storage::upsert(&storage::UpsertQuery {
                table: "reviews".into(),
                conflict: vec!["body".into()],
                rows: vec![vec![("body".into(), storage::Value::Text(arg.into()))]],
                update: vec!["body".into()],
            })),
            "storage-count" => show(storage::aggregate_rows(&storage::AggregateQuery {
                table: "reviews".into(),
                filter: vec![],
                group_by: vec![],
                aggregates: vec![storage::Aggregate {
                    function: storage::AggregateFn::Count,
                    column: None,
                    alias: "n".into(),
                }],
                limit: 10,
            })),
            "storage-batch-fail" => show(storage::batch(&[
                storage::Statement::Insert((
                    "reviews".into(),
                    vec![vec![(
                        "body".into(),
                        storage::Value::Text("leftover".into()),
                    )]],
                )),
                storage::Statement::Update(storage::UpdateQuery {
                    table: "reviews".into(),
                    filter: vec![],
                    set: vec![storage::Assignment {
                        column: "body".into(),
                        value: storage::Value::Text("x".into()),
                    }],
                    add: vec![],
                    limit: 1,
                }),
            ])),
            "storage-update-limit" => show(storage::update(&storage::UpdateQuery {
                table: "reviews".into(),
                filter: vec![vec![storage::Condition {
                    column: "body".into(),
                    op: storage::Op::Eq,
                    value: storage::Value::Text(arg.into()),
                    values: vec![],
                }]],
                set: vec![storage::Assignment {
                    column: "body".into(),
                    value: storage::Value::Text("updated".into()),
                }],
                add: vec![],
                limit: 1,
            })),
            "storage-delete-limit" => show(storage::delete(
                "reviews",
                &[vec![storage::Condition {
                    column: "body".into(),
                    op: storage::Op::Eq,
                    value: storage::Value::Text(arg.into()),
                    values: vec![],
                }]],
                1,
            )),
            "storage-alias" => show(storage::aggregate_rows(&storage::AggregateQuery {
                table: "reviews".into(),
                filter: vec![],
                group_by: vec![],
                aggregates: vec![storage::Aggregate {
                    function: storage::AggregateFn::Count,
                    column: None,
                    alias: arg.into(),
                }],
                limit: 10,
            })),
            "storage-add" => show(storage::update(&storage::UpdateQuery {
                table: "reviews".into(),
                filter: vec![vec![storage::Condition {
                    column: "body".into(),
                    op: storage::Op::Eq,
                    value: storage::Value::Text(arg.into()),
                    values: vec![],
                }]],
                set: vec![],
                add: vec![storage::Increment {
                    column: "rating".into(),
                    by: storage::Value::Integer(2),
                }],
                limit: 1,
            })),
            "storage-insert-rating" => show(storage::insert(
                "reviews",
                &[vec![
                    ("body".into(), storage::Value::Text(arg.into())),
                    ("rating".into(), storage::Value::Integer(1)),
                ]],
            )),
            "storage-select-rating" => show(storage::select(&storage::SelectQuery {
                table: "reviews".into(),
                columns: vec!["rating".into()],
                filter: vec![],
                order: vec![],
                limit: 20,
                cursor: None,
            })),
            "storage-page" => {
                let (limit, cursor) = arg.split_once(' ').unwrap_or((arg, ""));
                show(storage::select(&storage::SelectQuery {
                    table: "reviews".into(),
                    columns: vec!["body".into()],
                    filter: vec![],
                    order: vec![],
                    limit: limit.parse().unwrap_or(1),
                    cursor: if cursor.is_empty() {
                        None
                    } else {
                        Some(cursor.into())
                    },
                }))
            }
            "storage-order-desc" => show(storage::select(&storage::SelectQuery {
                table: "reviews".into(),
                columns: vec!["body".into()],
                filter: vec![],
                order: vec![storage::OrderBy {
                    column: "body".into(),
                    descending: true,
                }],
                limit: 20,
                cursor: None,
            })),
            "storage-sum" => show(storage::aggregate_rows(&storage::AggregateQuery {
                table: "reviews".into(),
                filter: vec![],
                group_by: vec![],
                aggregates: vec![storage::Aggregate {
                    function: storage::AggregateFn::Sum,
                    column: Some("rating".into()),
                    alias: "total".into(),
                }],
                limit: 10,
            })),
            "storage-avg" => show(storage::aggregate_rows(&storage::AggregateQuery {
                table: "reviews".into(),
                filter: vec![],
                group_by: vec![],
                aggregates: vec![storage::Aggregate {
                    function: storage::AggregateFn::Avg,
                    column: Some("rating".into()),
                    alias: "mean".into(),
                }],
                limit: 10,
            })),
            "storage-insert-typed" => show(storage::insert(
                "items",
                &[vec![
                    ("product_id".into(), storage::Value::Id(arg.into())),
                    ("amount".into(), storage::Value::Decimal("1.5".into())),
                    ("payload".into(), storage::Value::Json("{\"a\":1}".into())),
                ]],
            )),
            "storage-select-typed" => show(storage::select(&storage::SelectQuery {
                table: "items".into(),
                columns: vec!["product_id".into(), "amount".into(), "payload".into()],
                filter: vec![],
                order: vec![],
                limit: 20,
                cursor: None,
            })),
            "storage-prefix" => show(storage::select(&storage::SelectQuery {
                table: "reviews".into(),
                columns: vec!["body".into()],
                filter: vec![vec![storage::Condition {
                    column: "body".into(),
                    op: storage::Op::StartsWith,
                    value: storage::Value::Text(arg.into()),
                    values: vec![],
                }]],
                order: vec![],
                limit: 20,
                cursor: None,
            })),
            _ => return None,
        })
    }
}
