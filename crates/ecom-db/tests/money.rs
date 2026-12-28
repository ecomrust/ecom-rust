use ecom_db::Dialect;
use ecom_test_support::{TestDb, seed_two_stores, test_dialect};
use rust_decimal::Decimal;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait};
use std::str::FromStr;

#[tokio::test]
async fn money_round_trip() {
    let db = TestDb::new().await;
    let seeded = seed_two_stores(db.db()).await.expect("seed");
    let amount = Decimal::from_str("12.50").unwrap();
    match test_dialect() {
        Dialect::Postgres => {
            let txn = db.db().conn().begin().await.expect("begin");
            txn.execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT set_config('app.store_id', $1, true)",
                [seeded.store_a.to_string().into()],
            ))
            .await
            .expect("set store");
            txn.execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "INSERT INTO foundation_money_probes (id, store_id, amount, currency, created_at, updated_at) \
                 VALUES (gen_random_uuid(), $1::uuid, $2::numeric, 'USD', now(), now())",
                [seeded.store_a.to_string().into(), "12.50".into()],
            ))
            .await
            .expect("insert money");
            let row = txn
                .query_one_raw(Statement::from_string(
                    DatabaseBackend::Postgres,
                    "SELECT amount::text AS amount, currency FROM foundation_money_probes",
                ))
                .await
                .expect("select")
                .expect("row");
            let stored: String = row.try_get("", "amount").expect("amount");
            let currency: String = row.try_get("", "currency").expect("currency");
            txn.commit().await.expect("commit");
            let round = Decimal::from_str(stored.trim()).expect("decimal");
            assert_eq!(round, amount);
            assert_eq!(currency.trim(), "USD");
            let ty = db
                .db()
                .conn()
                .query_one_raw(Statement::from_string(
                    DatabaseBackend::Postgres,
                    "SELECT data_type, numeric_precision, numeric_scale \
                     FROM information_schema.columns \
                     WHERE table_name = 'foundation_money_probes' AND column_name = 'amount'",
                ))
                .await
                .expect("type")
                .expect("type row");
            let data_type: String = ty.try_get("", "data_type").unwrap();
            let precision: i32 = ty.try_get("", "numeric_precision").unwrap();
            let scale: i32 = ty.try_get("", "numeric_scale").unwrap();
            assert_eq!(data_type, "numeric");
            assert_eq!(precision, 19);
            assert_eq!(scale, 4);
        }
        Dialect::Sqlite => {
            db.db()
                .conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "INSERT INTO foundation_money_probes (id, store_id, amount, currency, created_at, updated_at) \
                     VALUES (?, ?, ?, 'USD', datetime('now'), datetime('now'))",
                    [
                        uuid_blob(),
                        seeded.store_a.as_bytes().to_vec().into(),
                        125000i64.into(),
                    ],
                ))
                .await
                .expect("insert sqlite money");
            let row = db
                .db()
                .conn()
                .query_one_raw(Statement::from_string(
                    DatabaseBackend::Sqlite,
                    "SELECT amount, currency FROM foundation_money_probes",
                ))
                .await
                .expect("select")
                .expect("row");
            let stored: i64 = row.try_get("", "amount").expect("amount");
            assert_eq!(stored, 125000, "SQLite stores 12.50 as 125000");
            let round = Decimal::new(stored, 4);
            assert_eq!(round, amount);
        }
    }
}

fn uuid_blob() -> sea_orm::Value {
    uuid::Uuid::now_v7().as_bytes().to_vec().into()
}
