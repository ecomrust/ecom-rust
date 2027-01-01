use ecom_kernel::{Db, TenantContext};
use uuid::Uuid;

use crate::secrets::{ResolvedSecrets, resolve_secrets};

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Publishable,
    Secret,
}

#[derive(Debug)]
pub struct NewApiKey {
    pub name: String,
    pub kind: KeyKind,
    pub scopes: Vec<String>,
    pub channel: Option<String>,
    pub server_side: bool,
    pub store: Option<String>,
}

async fn connect() -> Result<(Db, ResolvedSecrets), Error> {
    let config = crate::load_config()?;
    let pool = crate::prepare_data_plane(&config)
        .await?
        .ok_or("ECOM_DATABASE__URL is required for operator commands")?;
    let secrets = resolve_secrets(&config, &std::env::current_dir()?)?;
    Ok((Db::new(pool), secrets))
}

/// Issues a fresh setup token and prints the URL that redeems it.
pub(crate) async fn print_setup_url(db: &Db, secrets: &ResolvedSecrets) -> Result<(), Error> {
    let token = ecom_identity::issue_setup_token(db, &secrets.keys).await?;
    let base = &secrets.settings.public_url;
    println!("Setup URL: {base}/admin/setup?token={token}");
    Ok(())
}

pub async fn setup_token() -> Result<(), Error> {
    let (db, secrets) = connect().await?;
    print_setup_url(&db, &secrets).await
}

async fn choose_store(db: &Db, requested: Option<&str>) -> Result<Uuid, Error> {
    if let Some(raw) = requested {
        let id = Uuid::parse_str(raw.trim()).map_err(|_| "--store must be a store id")?;
        let tx = db
            .begin_read(&TenantContext::new(id, "system:operator"))
            .await?;
        let found = ecom_stores::store_name(&tx).await?;
        tx.rollback().await?;
        return found
            .map(|_| id)
            .ok_or_else(|| format!("store {id} was not found").into());
    }
    let ids =
        ecom_db::system::list_store_ids(db.pool().conn(), db.pool().dialect(), None, 2).await?;
    match ids.as_slice() {
        [id] => Ok(*id),
        [] => Err("no store exists; finish setup first".into()),
        _ => Err("several stores exist; pass --store ID".into()),
    }
}

pub async fn create_api_key(key: NewApiKey) -> Result<(), Error> {
    match key.kind {
        KeyKind::Publishable if !key.scopes.is_empty() => {
            return Err("--scopes applies only to secret keys".into());
        }
        KeyKind::Secret if key.channel.is_some() || key.server_side => {
            return Err("--channel and --server-side apply only to publishable keys".into());
        }
        _ => {}
    }
    let (db, secrets) = connect().await?;
    let store_id = choose_store(&db, key.store.as_deref()).await?;
    let created = match key.kind {
        KeyKind::Publishable => {
            ecom_identity::create_publishable_key(
                &db,
                &secrets.keys,
                store_id,
                &key.name,
                key.channel.as_deref(),
                key.server_side,
            )
            .await?
        }
        KeyKind::Secret => {
            let scopes = if key.scopes.is_empty() {
                ecom_kernel::permissions::FOUNDATION_ADMIN_KEYS
                    .iter()
                    .filter(|scope| scope.starts_with("read_"))
                    .map(|scope| scope.to_string())
                    .collect()
            } else {
                key.scopes
            };
            ecom_identity::create_secret_key(&db, &secrets.keys, store_id, &key.name, &scopes)
                .await?
        }
    };
    eprintln!("Store: {store_id}");
    println!("{}", created.plaintext_token);
    Ok(())
}
