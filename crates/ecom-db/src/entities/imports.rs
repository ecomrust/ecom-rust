use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "imports")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub number: String,
    pub kind: String,
    pub status: String,
    pub file_id: Uuid,
    pub headers: Json,
    pub sample_row: Json,
    pub mappings: Json,
    pub rows_count: i32,
    pub completed_rows_count: i32,
    pub failed_rows_count: i32,
    pub run: i32,
    pub rows_loaded: i32,
    pub recoveries: i32,
    pub error_message: Option<String>,
    pub created_by_type: String,
    pub created_by_id: Option<Uuid>,
    pub completed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
