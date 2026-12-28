use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "idempotency_keys")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub surface: String,
    pub caller_hash: Vec<u8>,
    pub key: String,
    pub fingerprint: Vec<u8>,
    pub status: String,
    pub lease_expires_at: String,
    pub response_status: Option<i16>,
    pub response_headers: Option<Json>,
    pub response_body: Option<Vec<u8>>,
    pub expires_at: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
