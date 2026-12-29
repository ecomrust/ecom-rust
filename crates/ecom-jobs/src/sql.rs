use ecom_db::{DbError, Dialect};
use sea_orm::{ConnectionTrait, DatabaseBackend, QueryResult, Statement, Value};
use uuid::Uuid;

pub fn stmt(dialect: Dialect, postgres: &str, sqlite: &str, values: Vec<Value>) -> Statement {
    match dialect {
        Dialect::Postgres => {
            Statement::from_sql_and_values(DatabaseBackend::Postgres, postgres, values)
        }
        Dialect::Sqlite => Statement::from_sql_and_values(DatabaseBackend::Sqlite, sqlite, values),
    }
}

pub fn id(dialect: Dialect, id: Uuid) -> Value {
    match dialect {
        Dialect::Postgres => id.to_string().into(),
        Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}

pub fn text(value: &str) -> Value {
    value.to_string().into()
}

pub async fn all<C: ConnectionTrait>(
    conn: &C,
    statement: Statement,
) -> Result<Vec<QueryResult>, DbError> {
    Ok(conn.query_all_raw(statement).await?)
}

pub async fn one<C: ConnectionTrait>(
    conn: &C,
    statement: Statement,
) -> Result<Option<QueryResult>, DbError> {
    Ok(conn.query_one_raw(statement).await?)
}

pub async fn exec<C: ConnectionTrait>(conn: &C, statement: Statement) -> Result<u64, DbError> {
    Ok(conn.execute_raw(statement).await?.rows_affected())
}
