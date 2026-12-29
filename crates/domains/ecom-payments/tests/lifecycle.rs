use std::sync::{Arc, Mutex};

use ecom_db::Dialect;
use ecom_kernel::ports::PaymentPort;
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
}

impl Provider {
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
    let _ = &f.other;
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
