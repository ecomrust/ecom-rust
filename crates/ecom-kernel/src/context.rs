use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct TenantContext {
    store_id: Uuid,
    actor: String,
}

impl TenantContext {
    pub fn new(store_id: Uuid, actor: impl Into<String>) -> Self {
        Self {
            store_id,
            actor: actor.into(),
        }
    }

    pub fn store_id(&self) -> Uuid {
        self.store_id
    }

    pub fn actor(&self) -> &str {
        &self.actor
    }
}
