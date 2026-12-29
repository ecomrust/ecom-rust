use std::sync::{Arc, Mutex};

use ecom_db::Dialect;
use ecom_kernel::ports::dto::RefundPlan;
use ecom_kernel::ports::{PaymentPort, Ports};
use ecom_kernel::{Db, PluginHost, PluginInvokeError, PluginSnapshot, Plugins, TenantContext, Tx};
use ecom_payments::Payments;
use ecom_test_support::{TestDb, seed_two_stores};
use sea_orm::{ConnectionTrait, DatabaseBackend, QueryResult, Statement, Value};
use serde_json::{Value as Json, json};
use uuid::Uuid;

/// SQL whose `$n` binds are ids. `M(10)` is a whole money amount.
fn stmt(tx: &Tx, sql: &str, ids: &[Uuid]) -> Statement {
    let mut text = sql.to_string();
    let (backend, values): (_, Vec<Value>) = match tx.dialect() {
        Dialect::Postgres => {
            for n in (1..=ids.len()).rev() {
                text = text.replace(&format!("${n}"), &format!("${n}::uuid"));
            }
            (DatabaseBackend::Postgres, ids.iter().map(|id| id.to_string().into()).collect())
        }
        Dialect::Sqlite => {
            text = text.replace('$', "?").replace("now()", "datetime('now')").replace("BYTES", "X'aa'");
            (DatabaseBackend::Sqlite, ids.iter().map(|id| id.as_bytes().to_vec().into()).collect())
        }
    };
    text = text.replace("BYTES", "decode('aa', 'hex')");
    while let Some(start) = text.find("M(") {
        let end = start + text[start..].find(')').unwrap();
        let whole: i64 = text[start + 2..end].parse().unwrap();
        let stored = match tx.dialect() {
            Dialect::Postgres => whole,
            Dialect::Sqlite => whole * 10_000,
        };
        text.replace_range(start..=end, &stored.to_string());
    }
    Statement::from_sql_and_values(backend, text, values)
}

struct Fixture {
    _test: TestDb,
    db: Db,
    ctx: TenantContext,
    other: TenantContext,
    provider: Arc<Provider>,
    payments: Payments,
}

/// Answers every call with `answer` and records the operations it saw.
struct Provider {
    db: Db,
    ctx: TenantContext,
    answer: Mutex<Json>,
    calls: Mutex<Vec<String>>,
    /// SQL run against the payment while the call is in flight.
    during: Mutex<Option<String>>,
    keys: Mutex<Vec<String>>,
    delay: Mutex<u64>,
}

impl Provider {
    fn provider_key(&self, key: &str) {
        self.keys.lock().unwrap().push(key.to_string());
    }

    async fn answer(&self, operation: &str) -> Json {
        self.calls.lock().unwrap().push(operation.to_string());
        let during = self.during.lock().unwrap().take();
        // Opening a transaction here proves the caller holds none.
        let tx = tokio::time::timeout(std::time::Duration::from_secs(5), self.db.begin(&self.ctx))
            .await
            .expect("no transaction is held during the provider call")
            .unwrap();
        if let Some(sql) = during {
            tx.conn().execute_raw(stmt(&tx, &sql, &[self.ctx.store_id(), Uuid::now_v7()])).await.unwrap();
        }
        tx.commit().await.unwrap();
        let delay = *self.delay.lock().unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        self.answer.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl PluginHost for Provider {
    fn snapshot(&self) -> PluginSnapshot {
        PluginSnapshot::default()
    }

    async fn invoke_payment_provider(
        &self,
        _provider: &str,
        operation: &str,
        _input: &str,
    ) -> Result<String, PluginInvokeError> {
        Ok(self.answer(operation).await.to_string())
    }

    async fn invoke_provider(
        &self,
        _tenant: &TenantContext,
        call: ecom_kernel::ProviderCall,
    ) -> Result<Json, PluginInvokeError> {
        let id = call.payload["operation_id"].as_str().unwrap();
        assert!(call.idempotency_key.ends_with(&format!("-{}-{id}", call.operation)));
        self.provider_key(&call.idempotency_key);
        let answer = self.answer(&call.operation).await;
        match answer["error"].as_str() {
            Some("refused") => Err(PluginInvokeError { code: "refused", message: "no".into() }),
            Some("rate_limited") => Err(PluginInvokeError { code: "rate_limited", message: "slow".into() }),
            Some("ambiguous") => Err(PluginInvokeError { code: "ambiguous", message: "?".into() }),
            Some(_) => Err(PluginInvokeError::unavailable()),
            None => Ok(answer),
        }
    }
}

async fn fixture() -> Fixture {
    let test = TestDb::new().await;
    let stores = seed_two_stores(test.db()).await.unwrap();
    let db = Db::new(test.db().clone());
    let ctx = TenantContext::new(stores.store_a, "test");
    let provider = Arc::new(Provider {
        db: db.clone(),
        ctx: ctx.clone(),
        answer: Mutex::new(json!({
            "outcome": "succeeded",
            "reference": " ref-1 ",
            "test": true,
            "provider_data": "{\"secret\":1}",
        })),
        calls: Mutex::default(),
        during: Mutex::default(),
        keys: Mutex::default(),
        delay: Mutex::default(),
    });
    let payments = Payments::new(db.clone(), Arc::new(Plugins::new(provider.clone())));
    Fixture {
        _test: test,
        db,
        ctx,
        other: TenantContext::new(stores.store_b, "test"),
        provider,
        payments,
    }
}

impl Fixture {
    async fn exec(&self, sql: &str, ids: &[Uuid]) {
        let tx = self.db.begin(&self.ctx).await.unwrap();
        let ids: Vec<Uuid> = std::iter::once(self.ctx.store_id()).chain(ids.iter().copied()).collect();
        tx.conn().execute_raw(stmt(&tx, sql, &ids)).await.expect(sql);
        tx.commit().await.unwrap();
    }

    async fn rows(&self, sql: &str, ids: &[Uuid]) -> Vec<QueryResult> {
        let tx = self.db.begin_read(&self.ctx).await.unwrap();
        let ids: Vec<Uuid> = std::iter::once(self.ctx.store_id()).chain(ids.iter().copied()).collect();
        let rows = tx.conn().query_all_raw(stmt(&tx, sql, &ids)).await.expect(sql);
        tx.commit().await.unwrap();
        rows
    }

    async fn text(&self, sql: &str, ids: &[Uuid]) -> Option<String> {
        self.rows(sql, ids).await[0].try_get("", "v").unwrap()
    }

    /// A placed order holding one payment of 10.
    async fn order(&self, provider: &str, status: &str, currency: &str) -> (Uuid, Uuid) {
        let (order, method, payment) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        self.exec(
            &format!(
                "INSERT INTO orders (id, store_id, channel_id, market_id, token_hash, currency, number, status, total, created_at, updated_at) \
                 VALUES ($2, $1, $2, $2, BYTES, '{currency}', '{order}', 'placed', M(10), now(), now())"
            ),
            &[order],
        )
        .await;
        self.exec(
            &format!(
                "INSERT INTO payment_methods (id, store_id, name, provider, created_at, updated_at) \
                 VALUES ($2, $1, 'Method', '{provider}', now(), now())"
            ),
            &[method],
        )
        .await;
        self.exec(
            &format!(
                "INSERT INTO payments (id, store_id, order_id, payment_method_id, amount, currency, status, created_at, updated_at) \
                 VALUES ($2, $1, $3, $4, M(10), '{currency}', '{status}', now(), now())"
            ),
            &[payment, order, method],
        )
        .await;
        (order, payment)
    }
}

#[tokio::test]
async fn provider_reference_persisted() {
    let f = fixture().await;
    let (order, payment) = f.order("ecom.payments", "checkout", "USD").await;
    let outcome = f.payments.process(&f.ctx, order).await.unwrap();
    assert_eq!(outcome.status, "pending");
    let reference = f
        .text("SELECT provider_reference AS v FROM payments WHERE store_id = $1 AND id = $2", &[payment])
        .await;
    assert_eq!(reference.as_deref(), Some("ref-1"));
    let stamped = f
        .rows(
            "SELECT id FROM payments WHERE store_id = $1 AND id = $2 AND authorized_at IS NOT NULL AND test",
            &[payment],
        )
        .await;
    assert_eq!(stamped.len(), 1);
}

#[tokio::test]
async fn late_result_of_a_replaced_operation_is_ignored() {
    let f = fixture().await;
    let (order, payment) = f.order("ecom.payments", "checkout", "USD").await;
    *f.provider.during.lock().unwrap() =
        Some("UPDATE payments SET operation_id = $2 WHERE store_id = $1".into());
    let outcome = f.payments.process(&f.ctx, order).await.unwrap();
    assert_eq!(outcome.status, "processing");
    let reference = f
        .text("SELECT provider_reference AS v FROM payments WHERE store_id = $1 AND id = $2", &[payment])
        .await;
    assert_eq!(reference, None);
    let status = f.text("SELECT status AS v FROM payments WHERE store_id = $1 AND id = $2", &[payment]).await;
    assert_eq!(status.as_deref(), Some("processing"));
}

#[tokio::test]
async fn declined_payment_records_its_failure() {
    let f = fixture().await;
    let (order, payment) = f.order("ecom.payments", "checkout", "USD").await;
    *f.provider.answer.lock().unwrap() = json!({
        "outcome": "failed",
        "failure": {"kind": "incorrect-details", "reason_code": "cvc", "message": " Check the code "},
    });
    assert_eq!(f.payments.process(&f.ctx, order).await.unwrap_err().code, "payment_failed");
    let kind = f.text("SELECT failure_kind AS v FROM payments WHERE store_id = $1 AND id = $2", &[payment]).await;
    assert_eq!(kind.as_deref(), Some("incorrect_details"));
    let message = f.text("SELECT failure_message AS v FROM payments WHERE store_id = $1 AND id = $2", &[payment]).await;
    assert_eq!(message.as_deref(), Some("Check the code"));
}

#[tokio::test]
async fn zero_total_owner_needs_no_payment() {
    let f = fixture().await;
    let order = Uuid::now_v7();
    f.exec(
        "INSERT INTO orders (id, store_id, channel_id, market_id, token_hash, currency, number, created_at, updated_at) \
         VALUES ($2, $1, $2, $2, BYTES, 'USD', 'R0', now(), now())",
        &[order],
    )
    .await;
    assert_eq!(f.payments.process(&f.ctx, order).await.unwrap().status, "not_required");
    assert_eq!(f.payments.process(&f.ctx, Uuid::now_v7()).await.unwrap_err().code, "no_payment_found");
}

fn plan(order: Uuid, payment: Option<Uuid>, amount: &str) -> RefundPlan {
    RefundPlan { order, amount: amount.into(), tax: None, payment, reason: None, return_id: None }
}

impl Fixture {
    async fn status(&self, payment: Uuid) -> String {
        self.text("SELECT status AS v FROM payments WHERE store_id = $1 AND id = $2", &[payment]).await.unwrap()
    }

    async fn count(&self, table: &str, filter: &str) -> usize {
        self.rows(&format!("SELECT id FROM {table} WHERE store_id = $1 AND {filter}"), &[]).await.len()
    }

    fn calls(&self) -> Vec<String> {
        self.provider.calls.lock().unwrap().clone()
    }

    fn answer(&self, answer: Json) {
        *self.provider.answer.lock().unwrap() = answer;
    }

    async fn reserve(&self, plan: &RefundPlan) -> Result<Vec<Uuid>, &'static str> {
        let mut tx = self.db.begin(&self.ctx).await.unwrap();
        let ids = self.payments.reserve_refunds(&mut tx, plan).await.map_err(|e| e.code)?;
        tx.commit().await.unwrap();
        Ok(ids)
    }
}

#[tokio::test]
async fn capture_replay() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    // A legacy offline payment has no stored reference.
    let (_, payment) = f.order("ecom.payments", "pending", "USD").await;
    let partial = f.payments.capture(&f.ctx, &ports, payment, Some("5.00")).await.unwrap_err();
    assert_eq!(partial.code, "partial_capture_unsupported");
    let over = f.payments.capture(&f.ctx, &ports, payment, Some("11")).await.unwrap_err();
    assert_eq!(over.code, "capture_exceeds_payment_amount");

    let first = f.payments.capture(&f.ctx, &ports, payment, Some("10.00")).await.unwrap();
    assert_eq!(first.status, "completed");
    let again = f.payments.capture(&f.ctx, &ports, payment, None).await.unwrap();
    assert_eq!(again.status, "completed");
    assert_eq!(f.calls(), ["capture"]);
    assert_eq!(f.count("payment_captures", "status = 'completed'").await, 1);
    assert_eq!(f.count("payments", "captured_at IS NOT NULL").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_captures_call_the_provider_once() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (_, payment) = f.order("ecom.payments", "pending", "USD").await;
    let (a, b) = tokio::join!(
        f.payments.capture(&f.ctx, &ports, payment, None),
        f.payments.capture(&f.ctx, &ports, payment, None)
    );
    assert!(a.is_ok() || b.is_ok());
    for result in [a, b] {
        if let Err(e) = result {
            assert_eq!(e.code, "payment_in_progress");
        }
    }
    assert_eq!(f.calls(), ["capture"]);
    assert_eq!(f.status(payment).await, "completed");
}

#[tokio::test]
async fn void_replay() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (_, payment) = f.order("ecom.payments", "pending", "USD").await;
    assert_eq!(f.payments.void(&f.ctx, &ports, payment).await.unwrap().status, "void");
    assert_eq!(f.payments.void(&f.ctx, &ports, payment).await.unwrap().status, "void");
    assert_eq!(f.calls(), ["void"]);
    assert_eq!(f.count("payments", "voided_at IS NOT NULL").await, 1);
    let refused = f.payments.capture(&f.ctx, &ports, payment, None).await.unwrap_err();
    assert_eq!(refused.code, "payment_not_capturable");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_refund_cap() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (order, payment) = f.order("ecom.payments", "completed", "USD").await;
    let wanted = plan(order, Some(payment), "6.00");
    let (a, b) = tokio::join!(f.reserve(&wanted), f.reserve(&wanted));
    let (won, lost) = if a.is_ok() { (a, b) } else { (b, a) };
    assert_eq!(lost.unwrap_err(), "refund_amount_exceeds_balance");
    let ids = won.unwrap();

    let (x, y) = tokio::join!(
        f.payments.execute_refunds(&f.ctx, &ports, &ids),
        f.payments.execute_refunds(&f.ctx, &ports, &ids)
    );
    x.unwrap();
    y.unwrap();
    let again = f.payments.execute_refunds(&f.ctx, &ports, &ids).await.unwrap();
    assert_eq!(again.completed, "6.00");
    assert_eq!(f.calls(), ["refund"]);
    assert_eq!(f.count("refunds", "status = 'completed'").await, 1);
    assert_eq!(f.reserve(&plan(order, None, "4.01")).await.unwrap_err(), "refund_amount_exceeds_balance");
    f.reserve(&plan(order, None, "4")).await.unwrap();
}

#[tokio::test]
async fn failed_refund_frees_its_amount() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (order, payment) = f.order("ecom.payments", "completed", "JPY").await;
    assert_eq!(f.reserve(&plan(order, Some(payment), "1.5")).await.unwrap_err(), "validation_error");
    let ids = f.reserve(&plan(order, Some(payment), "10")).await.unwrap();
    f.answer(json!({"error": "refused"}));
    let out = f.payments.execute_refunds(&f.ctx, &ports, &ids).await.unwrap();
    assert_eq!(out.failed, ids);
    assert_eq!(out.completed, "0");
    let retry = f.reserve(&plan(order, Some(payment), "10")).await.unwrap();
    f.answer(json!({"outcome": "succeeded", "operation_reference": "r-2"}));
    assert_eq!(f.payments.execute_refunds(&f.ctx, &ports, &retry).await.unwrap().completed, "10");
    let void = f.payments.void(&f.ctx, &ports, payment).await.unwrap_err();
    assert_eq!(void.code, "payment_not_voidable");
}

#[tokio::test]
async fn refund_plan_draws_across_payments() {
    let f = fixture().await;
    let (order, first) = f.order("ecom.payments", "completed", "USD").await;
    let second = Uuid::now_v7();
    f.exec(
        "INSERT INTO payments (id, store_id, order_id, payment_method_id, amount, currency, status, created_at, updated_at) \
         SELECT $3, store_id, order_id, payment_method_id, amount, currency, status, now(), now() FROM payments \
         WHERE store_id = $1 AND id = $2",
        &[first, second],
    )
    .await;
    let mut wanted = plan(order, None, "15");
    wanted.tax = Some("3".into());
    wanted.return_id = Some(Uuid::now_v7());
    assert_eq!(f.reserve(&wanted).await.unwrap().len(), 2);
    let tx = f.db.begin_read(&f.ctx).await.unwrap();
    let rows = ecom_payments::lifecycle::refunds(&tx, order).await.unwrap();
    tx.commit().await.unwrap();
    let mut seen: Vec<_> = rows.iter().map(|r| (r.amount.as_str(), r.tax_amount.as_str())).collect();
    seen.sort();
    assert_eq!(seen, [("10.00", "2.00"), ("5.00", "1.00")]);
    assert_eq!(f.count("refunds", "originator_type = 'return'").await, 2);
}

#[tokio::test]
async fn provider_failures_leave_payments_recoverable() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (_, payment) = f.order("ecom.payments", "pending", "USD").await;
    f.answer(json!({"error": "down"}));
    let down = f.payments.capture(&f.ctx, &ports, payment, None).await.unwrap_err();
    assert_eq!(down.code, "provider_unavailable");
    assert_eq!(f.status(payment).await, "pending");

    f.answer(json!({"outcome": "failed"}));
    assert_eq!(f.payments.void(&f.ctx, &ports, payment).await.unwrap_err().code, "payment_failed");
    assert_eq!(f.status(payment).await, "pending");
    assert_eq!(f.payments.capture(&f.ctx, &ports, payment, None).await.unwrap_err().code, "payment_failed");
    assert_eq!(f.status(payment).await, "failed");

    f.answer(json!({"outcome": "unknown"}));
    let unknown = f.payments.capture(&f.ctx, &ports, payment, None).await.unwrap_err();
    assert_eq!(unknown.code, "provider_outcome_unknown");
    assert_eq!(f.count("payments", "status = 'processing' AND outcome_unknown").await, 1);
    assert_eq!(f.payments.void(&f.ctx, &ports, payment).await.unwrap_err().code, "payment_in_progress");
}

#[tokio::test]
async fn late_capture_result_is_ignored() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (_, payment) = f.order("ecom.payments", "pending", "USD").await;
    *f.provider.during.lock().unwrap() =
        Some("UPDATE payments SET operation_id = $2 WHERE store_id = $1".into());
    assert_eq!(f.payments.capture(&f.ctx, &ports, payment, None).await.unwrap().status, "processing");
    assert_eq!(f.count("payment_captures", "status = 'completed'").await, 0);
}

#[tokio::test]
async fn cancellation_settlement_voids_gateway_payments() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (order, payment) = f.order("gateway:card", "pending", "USD").await;
    let unreachable = f.payments.void(&f.ctx, &ports, payment).await.unwrap_err();
    assert_eq!(unreachable.code, "payment_not_voidable");
    f.exec("UPDATE payments SET provider_reference = 'pi_1' WHERE store_id = $1", &[]).await;
    let mut tx = f.db.begin(&f.ctx).await.unwrap();
    f.payments.void_pending(&mut tx, order).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(f.status(payment).await, "pending");
    f.exec("UPDATE orders SET status = 'canceled' WHERE store_id = $1 AND id = $2", &[order]).await;
    f.payments.settle_cancellation(&f.ctx, &ports, order).await.unwrap();
    f.payments.settle_cancellation(&f.ctx, &ports, order).await.unwrap();
    assert_eq!(f.status(payment).await, "void");
    assert_eq!(f.calls(), ["void"]);
}

#[tokio::test]
async fn other_stores_cannot_reach_payments_or_refunds() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (order, payment) = f.order("ecom.payments", "completed", "USD").await;
    let ids = f.reserve(&plan(order, Some(payment), "2")).await.unwrap();
    let tx = f.db.begin_read(&f.other).await.unwrap();
    assert!(ecom_payments::lifecycle::refunds(&tx, order).await.unwrap().is_empty());
    tx.commit().await.unwrap();
    assert_eq!(f.payments.void(&f.other, &ports, payment).await.unwrap_err().code, "not_found");
    assert_eq!(f.payments.execute_refunds(&f.other, &ports, &ids).await.unwrap_err().code, "not_found");
    let mut tx = f.db.begin(&f.other).await.unwrap();
    let err = f.payments.reserve_refunds(&mut tx, &plan(order, None, "1")).await.unwrap_err();
    assert_eq!(err.code, "not_found");
}

impl Fixture {
    async fn age_claims(&self) {
        let tx = self.db.begin(&self.ctx).await.unwrap();
        let old = match tx.dialect() {
            Dialect::Postgres => "now() - interval '5 minutes'",
            Dialect::Sqlite => "datetime('now', '-5 minutes')",
        };
        let sql = format!("UPDATE payments SET operation_started_at = {old} WHERE store_id = $1");
        tx.conn().execute_raw(stmt(&tx, &sql, &[self.ctx.store_id()])).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn operation(&self, payment: Uuid) -> Option<String> {
        self.text("SELECT operation AS v FROM payments WHERE store_id = $1 AND id = $2", &[payment]).await
    }
}

#[tokio::test]
async fn failed_void_after_failed_capture_stays_actionable() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (_, payment) = f.order("ecom.payments", "pending", "USD").await;
    f.answer(json!({"outcome": "failed"}));
    f.payments.capture(&f.ctx, &ports, payment, None).await.unwrap_err();
    assert_eq!(f.payments.void(&f.ctx, &ports, payment).await.unwrap_err().code, "payment_failed");
    assert_eq!(f.operation(payment).await.as_deref(), Some("capture"));
    f.answer(json!({"error": "down"}));
    assert_eq!(f.payments.void(&f.ctx, &ports, payment).await.unwrap_err().code, "provider_unavailable");
    assert_eq!(f.operation(payment).await.as_deref(), Some("capture"));
    f.answer(json!({"outcome": "succeeded"}));
    assert_eq!(f.payments.void(&f.ctx, &ports, payment).await.unwrap().status, "void");
}

#[tokio::test]
async fn settlement_voids_a_failed_capture() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (order, payment) = f.order("gateway:card", "pending", "USD").await;
    f.exec("UPDATE payments SET provider_reference = 'pi_1' WHERE store_id = $1", &[]).await;
    f.answer(json!({"outcome": "failed"}));
    f.payments.capture(&f.ctx, &ports, payment, None).await.unwrap_err();
    f.exec("UPDATE orders SET status = 'canceled' WHERE store_id = $1 AND id = $2", &[order]).await;
    f.answer(json!({"outcome": "succeeded"}));
    f.payments.settle_cancellation(&f.ctx, &ports, order).await.unwrap();
    assert_eq!(f.status(payment).await, "void");
    assert_eq!(f.calls(), ["capture", "void"]);
}

#[tokio::test]
async fn abandoned_unsent_claim_is_released_and_fenced() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (order, payment) = f.order("ecom.payments", "pending", "USD").await;
    let mut tx = f.db.begin(&f.ctx).await.unwrap();
    let stale = ecom_payments::lifecycle::claim_capture(&mut tx, payment, None).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(f.payments.void(&f.ctx, &ports, payment).await.unwrap_err().code, "payment_in_progress");

    f.age_claims().await;
    let tx = f.db.begin_read(&f.ctx).await.unwrap();
    assert!(ecom_payments::lifecycle::actions(&tx, order, "placed").await.unwrap()[0].can_capture);
    tx.commit().await.unwrap();
    let mut tx = f.db.begin(&f.ctx).await.unwrap();
    f.payments.release_stale_claims(&mut tx, order).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(f.status(payment).await, "pending");
    assert_eq!(f.count("payment_captures", "status = 'failed'").await, 1);

    let resumed = f.payments.run(&f.ctx, &ports, stale).await.unwrap_err();
    assert_eq!(resumed.code, "concurrent_update");
    assert!(f.calls().is_empty());
    assert_eq!(f.payments.capture(&f.ctx, &ports, payment, None).await.unwrap().status, "completed");
}

#[tokio::test]
async fn sent_claim_is_not_released() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (_, payment) = f.order("ecom.payments", "pending", "USD").await;
    f.answer(json!({"outcome": "requested"}));
    assert_eq!(f.payments.capture(&f.ctx, &ports, payment, None).await.unwrap().status, "processing");
    f.age_claims().await;
    assert_eq!(f.payments.void(&f.ctx, &ports, payment).await.unwrap_err().code, "payment_in_progress");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_refund_runner_waits_for_the_first() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (order, payment) = f.order("ecom.payments", "completed", "USD").await;
    let ids = f.reserve(&plan(order, Some(payment), "3")).await.unwrap();
    let tx = f.db.begin_read(&f.ctx).await.unwrap();
    let now = if tx.dialect() == Dialect::Postgres { "now()" } else { "datetime('now')" };
    let later = tx
        .conn()
        .query_all_raw(stmt(&tx, &format!("SELECT id FROM outbox_events WHERE store_id = $1 AND available_at > {now}"), &[f.ctx.store_id()]))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(later.len(), 1);

    *f.provider.delay.lock().unwrap() = 300;
    let first = f.payments.execute_refunds(&f.ctx, &ports, &ids);
    let second = async {
        while f.calls().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        f.payments.execute_refunds(&f.ctx, &ports, &ids).await
    };
    let (a, b) = tokio::join!(first, second);
    assert_eq!(a.unwrap().completed, "3.00");
    assert_eq!(b.unwrap().completed, "3.00");
    assert_eq!(f.calls(), ["refund"]);
}

#[tokio::test]
async fn unsent_refund_retries_with_the_same_id_until_the_limit() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (order, payment) = f.order("ecom.payments", "completed", "USD").await;
    let ids = f.reserve(&plan(order, Some(payment), "4")).await.unwrap();
    f.answer(json!({"error": "rate_limited"}));
    assert_eq!(f.payments.execute_refunds(&f.ctx, &ports, &ids).await.unwrap().requested, "4.00");
    f.answer(json!({"outcome": "succeeded"}));
    // A second job right after the failed attempt waits for the retry delay.
    assert_eq!(f.payments.execute_refunds(&f.ctx, &ports, &ids).await.unwrap().requested, "4.00");
    assert_eq!(f.calls(), ["refund"]);
    f.age("refunds", "updated_at").await;
    assert_eq!(f.payments.execute_refunds(&f.ctx, &ports, &ids).await.unwrap().completed, "4.00");
    let keys = f.provider.keys.lock().unwrap().clone();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0], keys[1]);
    assert!(keys[0].ends_with(&ids[0].to_string()));

    let stuck = f.reserve(&plan(order, Some(payment), "2")).await.unwrap();
    f.answer(json!({"error": "down"}));
    for _ in 0..4 {
        assert_eq!(f.payments.execute_refunds(&f.ctx, &ports, &stuck).await.unwrap().requested, "2.00");
        f.age("refunds", "updated_at").await;
    }
    assert_eq!(f.payments.execute_refunds(&f.ctx, &ports, &stuck).await.unwrap().failed, stuck);
    assert_eq!(f.calls().len(), 7);
}

#[tokio::test]
async fn requested_capture_keeps_its_reference_and_data() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (_, payment) = f.order("ecom.payments", "pending", "USD").await;
    f.answer(json!({"outcome": "requested", "operation_reference": "op-9", "provider_data": {"k": "v"}}));
    assert_eq!(f.payments.capture(&f.ctx, &ports, payment, None).await.unwrap().status, "processing");
    let reference = f.text("SELECT provider_reference AS v FROM payment_captures WHERE store_id = $1", &[]).await;
    assert_eq!(reference.as_deref(), Some("op-9"));
    let tx = f.db.begin_read(&f.ctx).await.unwrap();
    let cast = if tx.dialect() == Dialect::Postgres { "provider_data::text" } else { "provider_data" };
    let row = tx
        .conn()
        .query_one_raw(stmt(&tx, &format!("SELECT {cast} AS v FROM payments WHERE store_id = $1"), &[f.ctx.store_id()]))
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    let data: Json = serde_json::from_str(&row.try_get::<String>("", "v").unwrap()).unwrap();
    assert_eq!(data, json!({"k": "v"}));
}

#[tokio::test]
async fn nul_characters_in_provider_data_are_dropped() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (order, payment) = f.order("ecom.payments", "checkout", "USD").await;
    f.answer(json!({"outcome": "succeeded", "reference": "r", "provider_data": {"a\u{0}": ["b\u{0}c"]}}));
    assert_eq!(f.payments.process(&f.ctx, order).await.unwrap().status, "pending");
    assert_eq!(f.payments.capture(&f.ctx, &ports, payment, None).await.unwrap().status, "completed");
}

#[tokio::test]
async fn unknown_refund_keeps_its_amount_reserved() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (order, payment) = f.order("ecom.payments", "completed", "USD").await;
    let ids = f.reserve(&plan(order, Some(payment), "7")).await.unwrap();
    f.answer(json!({"error": "ambiguous"}));
    let out = f.payments.execute_refunds(&f.ctx, &ports, &ids).await.unwrap();
    assert!(out.unknown);
    assert_eq!(out.requested, "7.00");
    assert!(f.payments.execute_refunds(&f.ctx, &ports, &ids).await.unwrap().unknown);
    assert_eq!(f.calls(), ["refund"]);
    assert_eq!(f.reserve(&plan(order, Some(payment), "4")).await.unwrap_err(), "refund_amount_exceeds_balance");
}

#[tokio::test]
async fn checkout_charge_records_a_capture() {
    let f = fixture().await;
    let (order, _) = f.order("ecom.payments", "checkout", "USD").await;
    f.exec("UPDATE payment_methods SET capture_method = 'checkout' WHERE store_id = $1", &[]).await;
    assert_eq!(f.payments.process(&f.ctx, order).await.unwrap().status, "completed");
    assert_eq!(f.calls(), ["charge"]);
    assert_eq!(f.count("payment_captures", "status = 'completed' AND provider_reference = 'ref-1'").await, 1);
}

#[tokio::test]
async fn capture_cannot_exceed_the_amount_owed() {
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (order, payment) = f.order("ecom.payments", "pending", "USD").await;
    f.exec("UPDATE orders SET total = M(5) WHERE store_id = $1 AND id = $2", &[order]).await;
    let err = f.payments.capture(&f.ctx, &ports, payment, None).await.unwrap_err();
    assert_eq!(err.code, "capture_exceeds_amount_owed");
    assert!(f.calls().is_empty());
}

#[tokio::test]
async fn stale_checkout_result_on_a_voided_payment_fails() {
    let f = fixture().await;
    let (order, _) = f.order("ecom.payments", "checkout", "USD").await;
    *f.provider.during.lock().unwrap() =
        Some("UPDATE payments SET status = 'void', operation_id = $2 WHERE store_id = $1".into());
    assert_eq!(f.payments.process(&f.ctx, order).await.unwrap_err().code, "payment_failed");
}

impl Fixture {
    async fn age(&self, table: &str, column: &str) {
        let tx = self.db.begin(&self.ctx).await.unwrap();
        let old = match tx.dialect() {
            Dialect::Postgres => "now() - interval '20 minutes'",
            Dialect::Sqlite => "datetime('now', '-20 minutes')",
        };
        let sql = format!("UPDATE {table} SET {column} = {old} WHERE store_id = $1");
        tx.conn().execute_raw(stmt(&tx, &sql, &[self.ctx.store_id()])).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn session(&self, status: &str, expiry: &str) -> Uuid {
        let (cart, session) = (Uuid::now_v7(), Uuid::now_v7());
        let tx = self.db.begin(&self.ctx).await.unwrap();
        let hex = cart.simple().to_string();
        let token = match tx.dialect() {
            Dialect::Postgres => format!("decode('{hex}', 'hex')"),
            Dialect::Sqlite => format!("X'{hex}'"),
        };
        let sql = format!(
            "INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, created_at, updated_at) \
             VALUES ($2, $1, $2, $2, {token}, now(), now())"
        );
        tx.conn().execute_raw(stmt(&tx, &sql, &[self.ctx.store_id(), cart])).await.unwrap();
        let at = match (tx.dialect(), expiry) {
            (Dialect::Postgres, "past") => "now() - interval '1 minute'",
            (Dialect::Postgres, _) => "now() + interval '1 hour'",
            (Dialect::Sqlite, "past") => "datetime('now', '-1 minute')",
            (Dialect::Sqlite, _) => "datetime('now', '+1 hour')",
        };
        let sql = format!(
            "INSERT INTO payment_sessions (id, store_id, cart_id, payment_method_id, amount, currency, status, external_id, \
             capture_immediately, expires_at, created_at, updated_at) \
             SELECT $2, store_id, $3, id, M(10), 'USD', '{status}', 'cs_{session}', TRUE, {at}, now(), now() \
             FROM payment_methods WHERE store_id = $1 LIMIT 1"
        );
        tx.conn().execute_raw(stmt(&tx, &sql, &[self.ctx.store_id(), session, cart])).await.unwrap();
        tx.commit().await.unwrap();
        session
    }

    async fn session_status(&self, session: Uuid) -> String {
        self.text("SELECT status AS v FROM payment_sessions WHERE store_id = $1 AND id = $2", &[session]).await.unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expire_sessions_once() {
    use ecom_payments::sessions::expire_sessions;
    let f = fixture().await;
    f.order("gateway:card", "pending", "USD").await;
    let pending = f.session("pending", "past").await;
    let processing = f.session("processing", "past").await;
    let completed = f.session("completed", "past").await;
    let fresh = f.session("pending", "later").await;
    assert_eq!(expire_sessions(&f.db, &f.other).await.unwrap(), 0);
    let (a, b) = tokio::join!(expire_sessions(&f.db, &f.ctx), expire_sessions(&f.db, &f.ctx));
    assert_eq!(a.unwrap() + b.unwrap(), 2);
    assert_eq!(expire_sessions(&f.db, &f.ctx).await.unwrap(), 0);
    assert_eq!(f.session_status(pending).await, "expired");
    assert_eq!(f.session_status(processing).await, "expired");
    assert_eq!(f.session_status(completed).await, "completed");
    assert_eq!(f.session_status(fresh).await, "pending");
    assert_eq!(f.count("outbox_events", "name = 'payments.cancel_sessions'").await, 2);
}

#[tokio::test]
async fn stale_operations_stay_processing() {
    use ecom_payments::lifecycle::{actions, claim_capture, flag_stale_operations};
    let f = fixture().await;
    let ports = Ports::unimplemented();
    let (_, sent) = f.order("ecom.payments", "pending", "USD").await;
    f.answer(json!({"outcome": "requested"}));
    f.payments.capture(&f.ctx, &ports, sent, None).await.unwrap();
    flag_stale_operations(&f.db, &f.ctx, &ports).await.unwrap();
    assert_eq!(f.count("payments", "outcome_unknown").await, 0);

    f.age("payments", "operation_started_at").await;
    let (order, abandoned) = f.order("ecom.payments", "pending", "USD").await;
    let mut tx = f.db.begin(&f.ctx).await.unwrap();
    claim_capture(&mut tx, abandoned, None).await.unwrap();
    tx.commit().await.unwrap();
    f.age_claims_of(abandoned).await;
    let tx = f.db.begin_read(&f.ctx).await.unwrap();
    assert_eq!(actions(&tx, order, "placed").await.unwrap()[0].status, "pending");
    tx.commit().await.unwrap();

    flag_stale_operations(&f.db, &f.other, &ports).await.unwrap();
    assert_eq!(f.status(abandoned).await, "processing");
    flag_stale_operations(&f.db, &f.ctx, &ports).await.unwrap();
    flag_stale_operations(&f.db, &f.ctx, &ports).await.unwrap();
    assert_eq!(f.status(abandoned).await, "pending");
    assert_eq!(f.status(sent).await, "processing");
    assert_eq!(f.count("payments", "outcome_unknown AND needs_review").await, 1);
    assert_eq!(f.calls(), ["capture"]);
}

impl Fixture {
    async fn age_claims_of(&self, payment: Uuid) {
        let tx = self.db.begin(&self.ctx).await.unwrap();
        let old = match tx.dialect() {
            Dialect::Postgres => "now() - interval '5 minutes'",
            Dialect::Sqlite => "datetime('now', '-5 minutes')",
        };
        let sql = format!("UPDATE payments SET operation_started_at = {old} WHERE store_id = $1 AND id = $2");
        tx.conn().execute_raw(stmt(&tx, &sql, &[self.ctx.store_id(), payment])).await.unwrap();
        tx.commit().await.unwrap();
    }
}
