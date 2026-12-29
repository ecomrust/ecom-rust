use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "email_deliveries")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub key: String,
    pub dedupe_key: String,
    pub subject_type: Option<String>,
    pub subject_id: Option<Uuid>,
    pub customer_id: Option<Uuid>,
    pub recipient: Option<String>,
    pub locale: String,
    pub status: String,
    pub provider: String,
    pub message_id: Option<String>,
    pub attempts: i32,
    pub error_message: Option<String>,
    pub sent_at: Option<String>,
    pub next_attempt_at: Option<String>,
    pub schedule: i32,
    pub recoveries: i32,
    pub retry: Option<Json>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
