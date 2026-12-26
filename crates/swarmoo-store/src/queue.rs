use swarmoo_core::ScheduledEvent;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventNew {
    pub dedup_key: String,
    pub kind: String,
    pub target_bot_id: Option<String>,
    pub priority: i32,
    pub payload_json: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnqueueResult {
    pub event: ScheduledEvent,
    pub inserted: bool,
}
