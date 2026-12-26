use thiserror::Error;

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("invalid namespace '{0}': expected project:<id>, swarm:<id>, or bot:<id>")]
    InvalidNamespace(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("group-commit writer closed")]
    WriterClosed,
}
