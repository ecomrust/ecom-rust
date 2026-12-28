use ecom_identity::AuthKeys;
use ecom_kernel::Db;

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub keys: AuthKeys,
}
