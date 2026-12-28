use ecom_db::Dialect;
use ecom_kernel::permissions::{admin_role_permissions, PermissionSet};
use ecom_kernel::Tx;
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

/// Effective store permissions for a staff user in the current tenant.
pub async fn effective_permissions(tx: &Tx, user_id: Uuid) -> Result<PermissionSet, String> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT r.permissions, r.is_owner FROM roles r \
             JOIN role_assignments a ON a.store_id = r.store_id AND a.role_id = r.id \
             WHERE a.store_id = $1::uuid AND a.user_id = $2::uuid AND r.audience = 'store'"
        }
        Dialect::Sqlite => {
            "SELECT r.permissions, r.is_owner FROM roles r \
             JOIN role_assignments a ON a.store_id = r.store_id AND a.role_id = r.id \
             WHERE a.store_id = ? AND a.user_id = ? AND r.audience = 'store'"
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            crate::sql::backend(tx.dialect()),
            sql,
            [
                crate::sql::uuid_val(tx.dialect(), tx.store_id()),
                crate::sql::uuid_val(tx.dialect(), user_id),
            ],
        ))
        .await
        .map_err(|e| e.to_string())?;
    let mut set = PermissionSet::new();
    for row in rows {
        let owner = role_is_owner(tx.dialect(), &row)?;
        if owner {
            set = set_union(set, admin_role_permissions());
            continue;
        }
        let raw: String = row.try_get("", "permissions").map_err(|e| e.to_string())?;
        let keys: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
        set = set_union(set, PermissionSet::from_keys(keys));
    }
    Ok(set)
}

fn set_union(mut left: PermissionSet, right: PermissionSet) -> PermissionSet {
    // PermissionSet has no public union helper yet; rebuild from require checks on known keys.
    for key in ecom_kernel::permissions::FOUNDATION_ADMIN_KEYS {
        if right
            .contains(&ecom_kernel::permissions::PermissionKey::from_static(key))
        {
            left.insert(key);
        }
    }
    left
}

fn role_is_owner(dialect: Dialect, row: &sea_orm::QueryResult) -> Result<bool, String> {
    match dialect {
        Dialect::Postgres => row.try_get("", "is_owner").map_err(|e| e.to_string()),
        Dialect::Sqlite => {
            let n: i32 = row.try_get("", "is_owner").map_err(|e| e.to_string())?;
            Ok(n != 0)
        }
    }
}
