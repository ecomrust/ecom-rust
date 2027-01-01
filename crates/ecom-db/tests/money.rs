use ecom_db::Dialect;
use ecom_db::dialect::DbDecimal;
use ecom_test_support::{TestDb, seed_two_stores, test_dialect};
use ecom_types::{CurrencyCode, Money};
use rust_decimal::Decimal;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait};
use std::str::FromStr;

#[tokio::test]
async fn money_round_trip() {
    let db = TestDb::new().await;
    let seeded = seed_two_stores(db.db()).await.expect("seed");
    let money = Money::new(
        Decimal::from_str("12.50").unwrap(),
        CurrencyCode::parse("USD").unwrap(),
    )
    .unwrap();
    let encoded = DbDecimal::<4>::new(money.amount).expect("scale 4");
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
                 VALUES (gen_random_uuid(), $1::uuid, $2::numeric, $3, now(), now())",
                [
                    seeded.store_a.to_string().into(),
                    encoded.0.to_string().into(),
                    money.currency.as_str().into(),
                ],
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
            let round = Money::new(
                Decimal::from_str(stored.trim()).expect("decimal"),
                CurrencyCode::parse(currency.trim()).unwrap(),
            )
            .unwrap();
            assert_eq!(round.amount, money.amount);
            assert_eq!(round.currency, money.currency);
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
            let stored = encoded.sqlite_integer().expect("sqlite integer");
            assert_eq!(stored, 125000, "SQLite stores 12.50 as 125000");
            db.db()
                .conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "INSERT INTO foundation_money_probes (id, store_id, amount, currency, created_at, updated_at) \
                     VALUES (?, ?, ?, 'USD', datetime('now'), datetime('now'))",
                    [
                        uuid::Uuid::now_v7().as_bytes().to_vec().into(),
                        seeded.store_a.as_bytes().to_vec().into(),
                        stored.into(),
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
            let amount: i64 = row.try_get("", "amount").expect("amount");
            assert_eq!(amount, 125000);
            let round = DbDecimal::<4>::from_sqlite_integer(amount);
            assert_eq!(round.0, money.amount);
        }
    }
}
