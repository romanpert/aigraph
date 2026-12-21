//! The one error shape every command returns: `{"error": code, "message", ...}` plus
//! the exit code from the contract (2 usage/not_found/ambiguous, 3 stale/rebuild_required/
//! org_mismatch, 1 internal).

use serde_json::{json, Map, Value};

#[derive(Debug)]
pub struct Fail {
    pub code: &'static str,
    pub message: String,
    pub exit: i32,
    pub extra: Map<String, Value>,
}

impl Fail {
    pub fn new(code: &'static str, exit: i32, message: impl Into<String>) -> Fail {
        Fail { code, message: message.into(), exit, extra: Map::new() }
    }
    pub fn usage(message: impl Into<String>) -> Fail {
        Fail::new("usage", 2, message)
    }
    pub fn not_found(message: impl Into<String>) -> Fail {
        Fail::new("not_found", 2, message)
    }
    pub fn internal(message: impl Into<String>) -> Fail {
        Fail::new("internal", 1, message)
    }
    pub fn with(mut self, key: &str, value: Value) -> Fail {
        self.extra.insert(key.to_string(), value);
        self
    }
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("error".into(), json!(self.code));
        m.insert("message".into(), json!(self.message));
        for (k, v) in &self.extra {
            m.insert(k.clone(), v.clone());
        }
        Value::Object(m)
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl From<anyhow::Error> for Fail {
    fn from(e: anyhow::Error) -> Fail {
        Fail::internal(format!("{e:#}"))
    }
}

impl From<rusqlite::Error> for Fail {
    fn from(e: rusqlite::Error) -> Fail {
        Fail::internal(format!("sqlite: {e}"))
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Fail {
        Fail::internal(format!("io: {e}"))
    }
}

pub type Res<T> = Result<T, Fail>;
