use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "webhook_deliveries")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub webhook_endpoint_id: Uuid,
    pub event_id: Option<Uuid>,
    pub event_name: String,
    pub redelivery_of_id: Option<Uuid>,
    pub payload: Json,
    pub status: String,
    pub attempts: i32,
    pub response_code: Option<i32>,
    pub response_body: Option<String>,
    pub duration_ms: Option<i32>,
    pub error_type: Option<String>,
    pub error_message: Option<String>,
    pub delivered_at: Option<String>,
    pub claimed_at: Option<String>,
    pub next_attempt_at: Option<String>,
    pub schedule: i32,
    pub parked: i32,
    pub recoveries: i32,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
