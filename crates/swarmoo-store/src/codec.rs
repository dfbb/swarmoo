use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::{Result, StoreError};

pub fn enum_to_str<T: Serialize>(value: &T) -> Result<String> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(s) => Ok(s),
        other => Ok(other.to_string()),
    }
}

pub fn str_to_enum<T: DeserializeOwned>(raw: &str) -> Result<T> {
    serde_json::from_value(serde_json::Value::String(raw.to_owned())).map_err(StoreError::from)
}

pub fn opt_enum_to_str<T: Serialize>(value: &Option<T>) -> Result<Option<String>> {
    value.as_ref().map(enum_to_str).transpose()
}

pub fn opt_str_to_enum<T: DeserializeOwned>(raw: Option<String>) -> Result<Option<T>> {
    raw.as_deref().map(str_to_enum).transpose()
}
