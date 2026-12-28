/// Development/test guard: tenant-table SQL must mention `store_id`.
pub fn tenant_sql_is_scoped(sql: &str) -> bool {
    let lower = sql.to_ascii_lowercase();
    const TABLES: &[&str] = &[
        "stores",
        "channels",
        "markets",
        "foundation_money_probes",
        "outbox_events",
    ];
    let touches_tenant = TABLES.iter().any(|table| {
        lower.contains(&format!(" {table} "))
            || lower.contains(&format!(" {table}\n"))
            || lower.ends_with(&format!(" {table}"))
            || lower.contains(&format!("from {table}"))
            || lower.contains(&format!("into {table}"))
            || lower.contains(&format!("update {table}"))
            || lower.contains(&format!("join {table}"))
    });
    if !touches_tenant {
        return true;
    }
    lower.contains("store_id") || lower.contains("ecom_current_store")
}

pub fn assert_tenant_sql(sql: &str) -> Result<(), String> {
    if tenant_sql_is_scoped(sql) {
        Ok(())
    } else {
        Err(format!(
            "tenant query outside Tx must filter store_id: {sql}"
        ))
    }
}

pub fn development_guard_enabled() -> bool {
    match std::env::var("ECOM_MODE").ok().as_deref() {
        Some("production") => false,
        _ => true,
    }
}
