use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2, Params, Version};
use std::sync::OnceLock;

const MEMORY_KIB: u32 = 19 * 1024;
const ITERATIONS: u32 = 2;
const PARALLELISM: u32 = 1;
const MIN_PASSWORD: usize = 10;
const MAX_PASSWORD: usize = 128;

fn hasher() -> Argon2<'static> {
    let params = Params::new(MEMORY_KIB, ITERATIONS, PARALLELISM, None).expect("argon2 params");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

pub fn validate_password(password: &str) -> Result<(), String> {
    let len = password.chars().count();
    if len < MIN_PASSWORD || len > MAX_PASSWORD {
        return Err("password must be 10 to 128 characters".into());
    }
    Ok(())
}

pub fn hash_password(password: &str) -> Result<String, String> {
    validate_password(password)?;
    hasher()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    hasher()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub async fn login(
    _db: &ecom_kernel::Db,
    _keys: &crate::tokens::AuthKeys,
    _email: &str,
    _password: &str,
) -> Result<LoginResult, crate::setup::IdentityError> {
    Err(crate::setup::IdentityError::new(
        "invalid_credentials",
        "invalid credentials",
    ))
}

#[derive(Debug)]
pub struct LoginResult {
    pub access_token: String,
    pub refresh_token: String,
    pub user_id: uuid::Uuid,
    pub session_id: uuid::Uuid,
}

/// Keep unknown-email timing close to a real verify.
pub fn dummy_verify(password: &str) {
    static DUMMY: OnceLock<String> = OnceLock::new();
    let hash = DUMMY.get_or_init(|| {
        hash_password("dummy-password-value").unwrap_or_else(|_| {
            "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .into()
        })
    });
    let _ = verify_password(password, hash);
}
