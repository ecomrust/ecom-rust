//! Company tree, Admin and Buyer memberships, and invitations.

use base64::Engine;
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::{CompanyInfo, WorkflowError};
use ecom_kernel::ports::CompanyPort;
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::sql::{self, Res, args, exec, one};

const BUYER_KEYS: &str = r#"["read_company_profile","read_company_addresses","write_company_carts"]"#;

#[derive(Clone, Debug, Serialize)]
pub struct Company {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    pub parent_id: Option<Uuid>,
    pub root_id: Uuid,
    pub depth: i32,
    pub po_number_required: bool,
    pub children_count: i32,
    pub legal_entity_id: Uuid,
}

#[derive(Clone, Debug, Serialize)]
pub struct CompanyMember {
    pub id: Uuid,
    pub company_id: Uuid,
    pub customer_id: Uuid,
    pub email: String,
    pub role: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct CompanyInvitation {
    pub id: Uuid,
    pub company_id: Uuid,
    pub email: String,
    pub role: String,
    pub status: String,
    pub token: Option<String>,
}

#[derive(Clone)]
pub struct Companies;

fn missing() -> WorkflowError {
    WorkflowError::new("not_found", "company was not found")
}

fn refused(code: &'static str, message: &'static str) -> WorkflowError {
    WorkflowError::new(code, message)
}

fn name_of(raw: &str) -> Res<String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 255 {
        return Err(WorkflowError::invalid("name", "is invalid"));
    }
    Ok(name.to_string())
}

fn kind_of(raw: Option<&str>, parent: bool) -> Res<&'static str> {
    match raw.unwrap_or(if parent { "division" } else { "company" }) {
        "company" => Ok("company"),
        "division" if parent => Ok("division"),
        "division" => Err(refused("root_must_be_company", "a root company cannot be a division")),
        _ => Err(WorkflowError::invalid("kind", "is invalid")),
    }
}

fn role_of(raw: Option<&str>) -> Res<&'static str> {
    match raw.unwrap_or("buyer") {
        "admin" => Ok("admin"),
        "buyer" => Ok("buyer"),
        _ => Err(refused("invalid_role", "role must be admin or buyer")),
    }
}

fn email_of(raw: &str) -> Res<String> {
    crate::normalize_email(raw)
}

async fn emit(tx: &mut Tx, action: &str, id: Uuid) -> Res<()> {
    tx.emit(
        &format!("company.{action}"),
        &json!({"company_id": id}).to_string(),
    )
    .await
    .map_err(sql::internal)?;
    Ok(())
}

fn read_company(tx: &Tx, row: &sea_orm::QueryResult) -> Res<Company> {
    let id = sql::id(tx, row, "id")?;
    Ok(Company {
        id,
        name: sql::get(row, "name")?,
        kind: sql::get(row, "kind")?,
        parent_id: sql::opt_id(tx, row, "parent_id")?,
        root_id: sql::id(tx, row, "root_id")?,
        depth: sql::get(row, "depth")?,
        po_number_required: sql::flag(row, "po_number_required")?,
        children_count: sql::get(row, "children_count")?,
        legal_entity_id: id,
    })
}

async fn load(tx: &Tx, id: Uuid) -> Res<Company> {
    let row = one(
        tx,
        "SELECT id, name, kind, parent_id, root_id, depth, po_number_required, children_count \
         FROM companies WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?
    .ok_or_else(missing)?;
    let mut company = read_company(tx, &row)?;
    company.legal_entity_id = legal_entity_id(tx, id).await?;
    Ok(company)
}

pub async fn list(tx: &Tx) -> Res<Vec<Company>> {
    let rows = sql::all(
        tx,
        "SELECT id, name, kind, parent_id, root_id, depth, po_number_required, children_count \
         FROM companies WHERE store_id = $1 ORDER BY name, id",
        vec![],
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        let mut company = read_company(tx, &row)?;
        company.legal_entity_id = legal_entity_id(tx, company.id).await?;
        out.push(company);
    }
    Ok(out)
}

pub async fn show(tx: &Tx, id: Uuid) -> Res<Company> {
    load(tx, id).await
}

async fn parent_of(tx: &Tx, id: Uuid) -> Res<Option<Uuid>> {
    let row = one(
        tx,
        "SELECT parent_id FROM companies WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?
    .ok_or_else(missing)?;
    sql::opt_id(tx, &row, "parent_id")
}

async fn ancestors_nearest(tx: &Tx, id: Uuid) -> Res<Vec<Uuid>> {
    let mut out = Vec::new();
    let mut current = parent_of(tx, id).await?;
    for _ in 0..5 {
        let Some(node) = current else { break };
        out.push(node);
        current = parent_of(tx, node).await?;
    }
    Ok(out)
}

async fn legal_entity_id(tx: &Tx, id: Uuid) -> Res<Uuid> {
    let mut current = id;
    for _ in 0..5 {
        let row = one(
            tx,
            "SELECT kind, parent_id FROM companies WHERE store_id = $1 AND id = $2",
            args![current],
        )
        .await?
        .ok_or_else(missing)?;
        let kind: String = sql::get(&row, "kind")?;
        if kind == "company" {
            return Ok(current);
        }
        current = sql::opt_id(tx, &row, "parent_id")?.ok_or_else(missing)?;
    }
    Err(missing())
}

async fn lock_root(tx: &mut Tx, id: Uuid) -> Res<Uuid> {
    sql::begin_write(tx, "companies").await?;
    let company = load(tx, id).await?;
    one(
        tx,
        "SELECT id FROM companies WHERE store_id = $1 AND id = $2 FOR UPDATE",
        args![company.root_id],
    )
    .await?
    .ok_or_else(missing)?;
    Ok(company.root_id)
}

async fn write_self_path(tx: &Tx, id: Uuid) -> Res<()> {
    exec(
        tx,
        "INSERT INTO company_paths (id, store_id, ancestor_id, descendant_id, distance, created_at, updated_at) \
         VALUES ($2, $1, $3, $3, 0, now(), now())",
        args![Uuid::now_v7(), id],
    )
    .await?;
    Ok(())
}

async fn copy_parent_paths(tx: &Tx, parent: Uuid, child: Uuid) -> Res<()> {
    let rows = sql::all(
        tx,
        "SELECT ancestor_id, distance FROM company_paths WHERE store_id = $1 AND descendant_id = $2",
        args![parent],
    )
    .await?;
    if rows.is_empty() {
        // Catalog tests insert companies without closure rows. Rebuild from parent_id.
        write_self_path(tx, parent).await.ok();
        let mut current = Some(parent);
        let mut distance = 1;
        while let Some(node) = current {
            exec(
                tx,
                "INSERT INTO company_paths (id, store_id, ancestor_id, descendant_id, distance, created_at, updated_at) \
                 VALUES ($2, $1, $3, $4, $5, now(), now())",
                args![Uuid::now_v7(), node, child, distance],
            )
            .await?;
            current = parent_of(tx, node).await?;
            distance += 1;
        }
        return Ok(());
    }
    for row in rows {
        let ancestor = sql::id(tx, &row, "ancestor_id")?;
        let distance: i32 = sql::get(&row, "distance")?;
        exec(
            tx,
            "INSERT INTO company_paths (id, store_id, ancestor_id, descendant_id, distance, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, now(), now())",
            args![Uuid::now_v7(), ancestor, child, distance + 1],
        )
        .await?;
    }
    Ok(())
}

async fn seed_roles(tx: &Tx, company: Uuid) -> Res<()> {
    for (name, owner, keys) in [
        ("admin", true, "[]"),
        ("buyer", false, BUYER_KEYS),
    ] {
        let existing = one(
            tx,
            "SELECT id FROM roles WHERE store_id = $1 AND company_id = $2 AND audience = 'company' AND lower(name) = $3",
            args![company, name],
        )
        .await?;
        if existing.is_some() {
            continue;
        }
        exec(
            tx,
            "INSERT INTO roles (id, store_id, audience, company_id, name, permissions, is_owner, mutable, created_at, updated_at) \
             VALUES ($2, $1, 'company', $3, $4, $5, $6, $7, now(), now())",
            args![
                Uuid::now_v7(),
                company,
                name,
                &serde_json::from_str::<serde_json::Value>(keys).unwrap_or(json!([])),
                owner,
                false
            ],
        )
        .await?;
    }
    Ok(())
}

async fn role_id(tx: &Tx, company: Uuid, name: &str) -> Res<Uuid> {
    seed_roles(tx, company).await?;
    let row = one(
        tx,
        "SELECT id FROM roles WHERE store_id = $1 AND company_id = $2 AND audience = 'company' AND lower(name) = $3",
        args![company, name],
    )
    .await?
    .ok_or_else(|| refused("invalid_role", "role must be admin or buyer"))?;
    sql::id(tx, &row, "id")
}

pub async fn create(
    tx: &mut Tx,
    name: &str,
    kind: Option<&str>,
    parent_id: Option<Uuid>,
    po_number_required: bool,
) -> Res<Company> {
    let name = name_of(name)?;
    let kind = kind_of(kind, parent_id.is_some())?;
    let id = Uuid::now_v7();
    let (root_id, depth) = if let Some(parent_id) = parent_id {
        lock_root(tx, parent_id).await?;
        let parent = load(tx, parent_id).await?;
        if parent.depth >= 5 {
            return Err(refused("company_too_deep", "a company tree is at most 5 levels"));
        }
        (parent.root_id, parent.depth + 1)
    } else {
        sql::begin_write(tx, "companies").await?;
        if kind != "company" {
            return Err(refused("root_must_be_company", "a root company cannot be a division"));
        }
        (id, 1)
    };
    exec(
        tx,
        "INSERT INTO companies (id, store_id, parent_id, root_id, depth, name, kind, po_number_required, children_count, metadata, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, $7, $8, 0, '{}', now(), now())",
        args![id, parent_id, root_id, depth, name, kind, po_number_required],
    )
    .await?;
    write_self_path(tx, id).await?;
    if let Some(parent_id) = parent_id {
        copy_parent_paths(tx, parent_id, id).await?;
        exec(
            tx,
            "UPDATE companies SET children_count = children_count + 1, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![parent_id],
        )
        .await?;
    }
    seed_roles(tx, id).await?;
    emit(tx, "created", id).await?;
    load(tx, id).await
}

fn subtree_height(node_depth: i32, subtree_max_depth: i32) -> i32 {
    subtree_max_depth - node_depth
}

/// Deepest node in this company and its descendants only.
async fn subtree_max_depth(tx: &Tx, id: Uuid) -> Res<i32> {
    let nodes = descendants(tx, id).await?;
    Ok(nodes.into_iter().map(|(_, depth)| depth).max().unwrap_or(1))
}

async fn is_descendant(tx: &Tx, ancestor: Uuid, node: Uuid) -> Res<bool> {
    if ancestor == node {
        return Ok(true);
    }
    let mut current = Some(node);
    for _ in 0..5 {
        let Some(id) = current else { break };
        if id == ancestor {
            return Ok(true);
        }
        current = parent_of(tx, id).await.ok().flatten();
    }
    Ok(false)
}

pub async fn update(
    tx: &mut Tx,
    id: Uuid,
    name: Option<&str>,
    kind: Option<&str>,
    parent_id: Option<Option<Uuid>>,
    po_number_required: Option<bool>,
) -> Res<Company> {
    lock_root(tx, id).await?;
    let current = load(tx, id).await?;
    if let Some(Some(new_parent)) = parent_id {
        if is_descendant(tx, id, new_parent).await? {
            return Err(refused("company_cycle", "a company cannot move under its descendant"));
        }
        lock_root(tx, new_parent).await?;
        let parent = load(tx, new_parent).await?;
        let height = subtree_height(current.depth, subtree_max_depth(tx, id).await?);
        if parent.depth + 1 + height > 5 {
            return Err(refused("company_too_deep", "a company tree is at most 5 levels"));
        }
        if let Some(old) = current.parent_id {
            exec(
                tx,
                "UPDATE companies SET children_count = CASE WHEN children_count > 0 THEN children_count - 1 ELSE 0 END, updated_at = now() WHERE store_id = $1 AND id = $2",
                args![old],
            )
            .await?;
        }
        exec(
            tx,
            "UPDATE companies SET children_count = children_count + 1, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![new_parent],
        )
        .await?;
        rewrite_move(tx, id, new_parent, parent.root_id, parent.depth + 1, current.depth).await?;
    } else if parent_id == Some(None) {
        // A detached node becomes a root, and a root is kind company.
        if let Some(old) = current.parent_id {
            exec(
                tx,
                "UPDATE companies SET children_count = CASE WHEN children_count > 0 THEN children_count - 1 ELSE 0 END, updated_at = now() WHERE store_id = $1 AND id = $2",
                args![old],
            )
            .await?;
        }
        rewrite_detach(tx, id, current.depth).await?;
    }
    if let Some(kind) = kind {
        let parented = match parent_id {
            Some(None) => false,
            Some(Some(_)) => true,
            None => current.parent_id.is_some(),
        };
        kind_of(Some(kind), parented)?;
        exec(
            tx,
            "UPDATE companies SET kind = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![id, kind],
        )
        .await?;
    }
    if let Some(name) = name {
        let name = name_of(name)?;
        exec(
            tx,
            "UPDATE companies SET name = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![id, name],
        )
        .await?;
    }
    if let Some(required) = po_number_required {
        exec(
            tx,
            "UPDATE companies SET po_number_required = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![id, required],
        )
        .await?;
    }
    emit(tx, "updated", id).await?;
    load(tx, id).await
}

async fn descendants(tx: &Tx, id: Uuid) -> Res<Vec<(Uuid, i32)>> {
    let rows = sql::all(
        tx,
        "SELECT id, depth FROM companies WHERE store_id = $1 AND (id = $2 OR parent_id = $2)",
        args![id],
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        out.push((sql::id(tx, &row, "id")?, sql::get(&row, "depth")?));
    }
    // Walk remaining levels by parent.
    let mut frontier = vec![id];
    let mut seen = std::collections::HashSet::from([id]);
    while let Some(node) = frontier.pop() {
        let kids = sql::all(
            tx,
            "SELECT id, depth FROM companies WHERE store_id = $1 AND parent_id = $2",
            args![node],
        )
        .await?;
        for kid in kids {
            let kid_id = sql::id(tx, &kid, "id")?;
            if seen.insert(kid_id) {
                out.push((kid_id, sql::get(&kid, "depth")?));
                frontier.push(kid_id);
            }
        }
    }
    if !out.iter().any(|(node, _)| *node == id) {
        let company = load(tx, id).await?;
        out.push((id, company.depth));
    }
    Ok(out)
}

async fn rewrite_move(
    tx: &Tx,
    id: Uuid,
    new_parent: Uuid,
    new_root: Uuid,
    new_depth: i32,
    old_depth: i32,
) -> Res<()> {
    let delta = new_depth - old_depth;
    let nodes = descendants(tx, id).await?;
    exec(
        tx,
        "UPDATE companies SET parent_id = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id, new_parent],
    )
    .await?;
    for (node, depth) in &nodes {
        exec(
            tx,
            "UPDATE companies SET root_id = $3, depth = $4, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![*node, new_root, depth + delta],
        )
        .await?;
        exec(
            tx,
            "DELETE FROM company_paths WHERE store_id = $1 AND descendant_id = $2",
            args![*node],
        )
        .await?;
        write_self_path(tx, *node).await?;
    }
    for (node, _) in nodes {
        if let Some(parent) = parent_of(tx, node).await? {
            copy_parent_paths(tx, parent, node).await?;
        }
    }
    Ok(())
}

async fn rewrite_detach(tx: &Tx, id: Uuid, old_depth: i32) -> Res<()> {
    rewrite_move_root(tx, id, old_depth).await
}

async fn rewrite_move_root(tx: &Tx, id: Uuid, old_depth: i32) -> Res<()> {
    let delta = 1 - old_depth;
    let nodes = descendants(tx, id).await?;
    // Root CHECK requires parent null, kind company, depth 1, and root_id = id together.
    exec(
        tx,
        "UPDATE companies SET parent_id = NULL, kind = 'company', root_id = $2, depth = 1, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    for (node, depth) in &nodes {
        if *node == id {
            continue;
        }
        exec(
            tx,
            "UPDATE companies SET root_id = $3, depth = $4, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![*node, id, depth + delta],
        )
        .await?;
    }
    for (node, _) in &nodes {
        exec(
            tx,
            "DELETE FROM company_paths WHERE store_id = $1 AND descendant_id = $2",
            args![*node],
        )
        .await?;
        write_self_path(tx, *node).await?;
    }
    for (node, _) in nodes {
        if let Some(parent) = parent_of(tx, node).await? {
            copy_parent_paths(tx, parent, node).await?;
        }
    }
    Ok(())
}

pub async fn delete(tx: &mut Tx, ports: &ecom_kernel::Ports, id: Uuid) -> Res<()> {
    lock_root(tx, id).await?;
    let nodes = descendants(tx, id).await?;
    let ids: Vec<Uuid> = nodes.iter().map(|(node, _)| *node).collect();
    let _ = (ports, ids);
    for (node, _) in nodes.iter().rev() {
        exec(
            tx,
            "DELETE FROM tax_exemption_certificates WHERE store_id = $1 AND company_id = $2",
            args![*node],
        )
        .await
        .ok();
        exec(
            tx,
            "DELETE FROM tax_identifiers WHERE store_id = $1 AND company_id = $2",
            args![*node],
        )
        .await
        .ok();
        exec(
            tx,
            "DELETE FROM invitations WHERE store_id = $1 AND company_id = $2",
            args![*node],
        )
        .await?;
        exec(
            tx,
            "DELETE FROM role_assignments WHERE store_id = $1 AND company_id = $2",
            args![*node],
        )
        .await?;
        exec(
            tx,
            "DELETE FROM roles WHERE store_id = $1 AND company_id = $2",
            args![*node],
        )
        .await?;
        exec(
            tx,
            "DELETE FROM company_paths WHERE store_id = $1 AND (ancestor_id = $2 OR descendant_id = $2)",
            args![*node],
        )
        .await?;
        exec(
            tx,
            "UPDATE carts SET company_id = NULL, updated_at = now() WHERE store_id = $1 AND company_id = $2",
            args![*node],
        )
        .await?;
        exec(
            tx,
            "DELETE FROM companies WHERE store_id = $1 AND id = $2",
            args![*node],
        )
        .await?;
        emit(tx, "deleted", *node).await?;
    }
    Ok(())
}

fn digest_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn mint_token() -> String {
    let mut bytes = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

async fn customer_email(tx: &Tx, customer: Uuid) -> Res<String> {
    let row = one(
        tx,
        "SELECT email, status FROM customers WHERE store_id = $1 AND id = $2",
        args![customer],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("not_found", "customer was not found"))?;
    let status: String = sql::get(&row, "status")?;
    if status != "active" {
        return Err(refused("customer_anonymized", "customer is anonymized"));
    }
    sql::get(&row, "email")
}

async fn find_customer(tx: &Tx, email: &str) -> Res<Option<Uuid>> {
    let row = one(
        tx,
        "SELECT id FROM customers WHERE store_id = $1 AND email = $2 AND status = 'active'",
        args![email],
    )
    .await?;
    row.map(|r| sql::id(tx, &r, "id")).transpose()
}

async fn already_member(tx: &Tx, company: Uuid, customer: Uuid) -> Res<bool> {
    Ok(one(
        tx,
        "SELECT id FROM role_assignments WHERE store_id = $1 AND company_id = $2 AND customer_id = $3",
        args![company, customer],
    )
    .await?
    .is_some())
}

pub async fn add_member(
    tx: &mut Tx,
    company: Uuid,
    customer_id: Option<Uuid>,
    email: Option<&str>,
    role: Option<&str>,
) -> Res<Result<CompanyMember, CompanyInvitation>> {
    lock_root(tx, company).await?;
    load(tx, company).await?;
    let role = role_of(role)?;
    let customer = if let Some(id) = customer_id {
        customer_email(tx, id).await?;
        Some(id)
    } else if let Some(email) = email {
        find_customer(tx, &email_of(email)?).await?
    } else {
        return Err(WorkflowError::invalid("customer_id", "customer or email is required"));
    };
    if let Some(customer) = customer {
        if already_member(tx, company, customer).await? {
            return Err(refused("already_member", "customer is already a member"));
        }
        let assignment = insert_member(tx, company, customer, role).await?;
        return Ok(Ok(assignment));
    }
    let email = email_of(email.unwrap())?;
    Ok(Err(invite(tx, company, &email, role).await?))
}

async fn insert_member(tx: &Tx, company: Uuid, customer: Uuid, role: &str) -> Res<CompanyMember> {
    let role_id = role_id(tx, company, role).await?;
    let id = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO role_assignments (id, store_id, role_id, customer_id, company_id, granted_by_type, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, 'system', now(), now())",
        args![id, role_id, customer, company],
    )
    .await?;
    member_row(tx, id).await
}

async fn member_row(tx: &Tx, id: Uuid) -> Res<CompanyMember> {
    let row = one(
        tx,
        "SELECT a.id, a.company_id, a.customer_id, c.email, r.name AS role \
         FROM role_assignments a \
         JOIN customers c ON c.store_id = a.store_id AND c.id = a.customer_id \
         JOIN roles r ON r.store_id = a.store_id AND r.id = a.role_id \
         WHERE a.store_id = $1 AND a.id = $2",
        args![id],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("not_found", "member was not found"))?;
    Ok(CompanyMember {
        id: sql::id(tx, &row, "id")?,
        company_id: sql::id(tx, &row, "company_id")?,
        customer_id: sql::id(tx, &row, "customer_id")?,
        email: sql::get(&row, "email")?,
        role: sql::get(&row, "role")?,
    })
}

pub async fn list_members(tx: &Tx, company: Uuid) -> Res<Vec<CompanyMember>> {
    load(tx, company).await?;
    let rows = sql::all(
        tx,
        "SELECT a.id FROM role_assignments a WHERE a.store_id = $1 AND a.company_id = $2 AND a.customer_id IS NOT NULL ORDER BY a.id",
        args![company],
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        out.push(member_row(tx, sql::id(tx, &row, "id")?).await?);
    }
    Ok(out)
}

pub async fn change_member_role(tx: &mut Tx, company: Uuid, member: Uuid, role: &str) -> Res<CompanyMember> {
    lock_root(tx, company).await?;
    let role = role_of(Some(role))?;
    let current = member_row(tx, member).await?;
    if current.company_id != company {
        return Err(WorkflowError::new("not_found", "member was not found"));
    }
    let role_id = role_id(tx, company, role).await?;
    exec(
        tx,
        "UPDATE role_assignments SET role_id = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![member, role_id],
    )
    .await?;
    member_row(tx, member).await
}

pub async fn remove_member(tx: &mut Tx, company: Uuid, member: Uuid) -> Res<()> {
    lock_root(tx, company).await?;
    let current = member_row(tx, member).await?;
    if current.company_id != company {
        return Err(WorkflowError::new("not_found", "member was not found"));
    }
    exec(
        tx,
        "DELETE FROM role_assignments WHERE store_id = $1 AND id = $2",
        args![member],
    )
    .await?;
    Ok(())
}

async fn invite(tx: &Tx, company: Uuid, email: &str, role: &str) -> Res<CompanyInvitation> {
    if one(
        tx,
        "SELECT id FROM invitations WHERE store_id = $1 AND company_id = $2 AND lower(email) = $3 AND status = 'pending'",
        args![company, email],
    )
    .await?
    .is_some()
    {
        return Err(refused("already_member", "an invitation is already pending"));
    }
    let role_id = role_id(tx, company, role).await?;
    let token = mint_token();
    let id = Uuid::now_v7();
    let expires = match tx.dialect() {
        ecom_db::Dialect::Postgres => "now() + interval '30 days'",
        ecom_db::Dialect::Sqlite => "datetime('now', '+30 days')",
    };
    exec(
        tx,
        &format!(
            "INSERT INTO invitations (id, store_id, audience, company_id, role_id, email, token_digest, status, expires_at, inviter_type, send_count, created_at, updated_at) \
             VALUES ($2, $1, 'company', $3, $4, $5, $6, 'pending', {expires}, 'system', 1, now(), now())"
        ),
        args![id, company, role_id, email, digest_token(&token)],
    )
    .await?;
    Ok(CompanyInvitation {
        id,
        company_id: company,
        email: email.to_string(),
        role: role.to_string(),
        status: "pending".into(),
        token: Some(token),
    })
}

pub async fn list_invitations(tx: &Tx, company: Uuid) -> Res<Vec<CompanyInvitation>> {
    load(tx, company).await?;
    let rows = sql::all(
        tx,
        "SELECT i.id, i.company_id, i.email, r.name AS role, i.status \
         FROM invitations i JOIN roles r ON r.store_id = i.store_id AND r.id = i.role_id \
         WHERE i.store_id = $1 AND i.company_id = $2 AND i.status = 'pending' ORDER BY i.id",
        args![company],
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        out.push(CompanyInvitation {
            id: sql::id(tx, &row, "id")?,
            company_id: sql::id(tx, &row, "company_id")?,
            email: sql::get(&row, "email")?,
            role: sql::get(&row, "role")?,
            status: sql::get(&row, "status")?,
            token: None,
        });
    }
    Ok(out)
}

pub async fn revoke_invitation(tx: &mut Tx, company: Uuid, invitation: Uuid) -> Res<()> {
    lock_root(tx, company).await?;
    let n = exec(
        tx,
        "UPDATE invitations SET status = 'revoked', updated_at = now() WHERE store_id = $1 AND id = $2 AND company_id = $3 AND status = 'pending'",
        args![invitation, company],
    )
    .await?;
    if n == 0 {
        return Err(WorkflowError::new("not_found", "invitation was not found"));
    }
    Ok(())
}

pub async fn resend_invitation(tx: &mut Tx, company: Uuid, invitation: Uuid) -> Res<CompanyInvitation> {
    lock_root(tx, company).await?;
    let token = mint_token();
    let n = exec(
        tx,
        "UPDATE invitations SET token_digest = $4, send_count = send_count + 1, updated_at = now() \
         WHERE store_id = $1 AND id = $2 AND company_id = $3 AND status = 'pending'",
        args![invitation, company, digest_token(&token)],
    )
    .await?;
    if n == 0 {
        return Err(WorkflowError::new("not_found", "invitation was not found"));
    }
    let mut row = list_invitations(tx, company)
        .await?
        .into_iter()
        .find(|item| item.id == invitation)
        .ok_or_else(|| WorkflowError::new("not_found", "invitation was not found"))?;
    row.token = Some(token);
    Ok(row)
}

pub async fn accept_invitation(tx: &mut Tx, token: &str, customer: Uuid) -> Res<CompanyMember> {
    let digest = digest_token(token);
    let row = one(
        tx,
        "SELECT id, company_id, role_id, email, status, CASE WHEN expires_at <= now() THEN 1 ELSE 0 END AS expired \
         FROM invitations WHERE store_id = $1 AND token_digest = $2",
        args![digest],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("not_found", "invitation was not found"))?;
    let status: String = sql::get(&row, "status")?;
    if status != "pending" {
        return Err(refused("invitation_invalid", "invitation is not pending"));
    }
    if sql::flag(&row, "expired").unwrap_or(false) {
        return Err(refused("invitation_invalid", "invitation is not pending"));
    }
    let company = sql::id(tx, &row, "company_id")?;
    let invitation = sql::id(tx, &row, "id")?;
    let email = customer_email(tx, customer).await?;
    let invited: String = sql::get(&row, "email")?;
    if email != invited {
        return Err(refused("invitation_invalid", "invitation email does not match"));
    }
    lock_root(tx, company).await?;
    if already_member(tx, company, customer).await? {
        return Err(refused("already_member", "customer is already a member"));
    }
    let role_id = sql::id(tx, &row, "role_id")?;
    let role_row = one(
        tx,
        "SELECT name FROM roles WHERE store_id = $1 AND id = $2",
        args![role_id],
    )
    .await?
    .ok_or_else(|| refused("invalid_role", "role must be admin or buyer"))?;
    let role: String = sql::get(&role_row, "name")?;
    let member = insert_member(tx, company, customer, &role).await?;
    exec(
        tx,
        "UPDATE invitations SET status = 'accepted', accepted_at = now(), invitee_customer_id = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![invitation, customer],
    )
    .await?;
    Ok(member)
}

async fn memberships(tx: &Tx, customer: Uuid) -> Res<Vec<(Uuid, bool, String)>> {
    let rows = sql::all(
        tx,
        "SELECT a.company_id, r.is_owner, r.permissions::text AS permissions FROM role_assignments a \
         JOIN roles r ON r.store_id = a.store_id AND r.id = a.role_id \
         WHERE a.store_id = $1 AND a.customer_id = $2",
        args![customer],
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        let permissions: String = sql::get(&row, "permissions").unwrap_or_else(|_| "[]".into());
        out.push((
            sql::id(tx, &row, "company_id")?,
            sql::flag(&row, "is_owner").unwrap_or(false),
            permissions,
        ));
    }
    Ok(out)
}

fn can_buy(owner: bool, permissions: &str) -> bool {
    owner || permissions.contains("write_company_carts")
}

async fn covers(tx: &Tx, held: Uuid, target: Uuid) -> Res<bool> {
    if held == target {
        return Ok(true);
    }
    Ok(ancestors_nearest(tx, target).await?.contains(&held))
}

impl Companies {
    pub async fn purchasable_by_read(
        &self,
        tx: &Tx,
        id: Uuid,
        customer: Uuid,
    ) -> Result<bool, WorkflowError> {
        if load(tx, id).await.is_err() {
            return Ok(false);
        }
        for (held, owner, keys) in memberships(tx, customer).await? {
            if can_buy(owner, &keys) && covers(tx, held, id).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[async_trait::async_trait]
impl CompanyPort for Companies {
    async fn company(&self, tx: &Tx, id: Uuid) -> Result<CompanyInfo, WorkflowError> {
        let company = load(tx, id).await?;
        Ok(CompanyInfo {
            id: company.id,
            name: company.name,
            kind: company.kind,
            parent_id: company.parent_id,
            root_id: company.root_id,
            depth: company.depth,
            po_number_required: company.po_number_required,
            legal_entity_id: company.legal_entity_id,
        })
    }

    async fn ancestors(&self, tx: &Tx, id: Uuid) -> Result<Vec<Uuid>, WorkflowError> {
        ancestors_nearest(tx, id).await
    }

    async fn legal_entity(&self, tx: &Tx, id: Uuid) -> Result<Uuid, WorkflowError> {
        legal_entity_id(tx, id).await
    }

    async fn lock_tree(&self, tx: &mut Tx, id: Uuid) -> Result<Uuid, WorkflowError> {
        lock_root(tx, id).await
    }

    async fn sole_standing(&self, tx: &mut Tx, customer: Uuid) -> Result<Option<Uuid>, WorkflowError> {
        let held = memberships(tx, customer).await?;
        let buying: Vec<Uuid> = held
            .into_iter()
            .filter(|(_, owner, keys)| can_buy(*owner, keys))
            .map(|(id, _, _)| id)
            .collect();
        if buying.len() == 1 {
            Ok(Some(buying[0]))
        } else {
            Ok(None)
        }
    }

    async fn purchasable_by(
        &self,
        tx: &mut Tx,
        id: Uuid,
        customer: Uuid,
    ) -> Result<bool, WorkflowError> {
        self.purchasable_by_read(tx, id, customer).await
    }

    async fn purchasable_by_read(
        &self,
        tx: &Tx,
        id: Uuid,
        customer: Uuid,
    ) -> Result<bool, WorkflowError> {
        Companies::purchasable_by_read(self, tx, id, customer).await
    }

    async fn is_member(&self, tx: &Tx, customer: Uuid) -> Result<bool, WorkflowError> {
        Ok(!memberships(tx, customer).await?.is_empty())
    }

    async fn po_number_required(&self, tx: &Tx, id: Uuid) -> Result<bool, WorkflowError> {
        Ok(load(tx, id).await?.po_number_required)
    }
}
