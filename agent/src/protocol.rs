use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
#[serde(tag = "method", content = "params", deny_unknown_fields)]
pub enum AgentRequest {
    #[serde(rename = "session.status")]
    SessionStatus(Empty),
    #[serde(rename = "scene.find")]
    SceneFind(Find),
    #[serde(rename = "scene.inspect")]
    SceneInspect(Inspect),
    #[serde(rename = "view.capture")]
    ViewCapture(Capture),
    #[serde(rename = "parameter.propose")]
    ParameterPropose(Propose),
    #[serde(rename = "record.note")]
    RecordNote(Note),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Find {
    pub query: Option<String>,
    #[serde(default)]
    pub parameter_roots_only: bool,
    pub cursor: Option<EntityId>,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inspect {
    pub entity_id: EntityId,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    pub focus_entity_id: Option<EntityId>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Propose {
    pub parameter_id: EntityId,
    pub value: ParameterValue,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    pub text: String,
    #[serde(default)]
    pub entity_ids: Vec<EntityId>,
    #[serde(default)]
    pub capture_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct EntityId(pub u64);

impl TryFrom<String> for EntityId {
    type Error = std::num::ParseIntError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse().map(Self)
    }
}

impl From<EntityId> for String {
    fn from(value: EntityId) -> Self {
        value.0.to_string()
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum ParameterValue {
    F64(f64),
    I64(String),
    Bool(bool),
    OptionId(i32),
    Text(String),
}

#[derive(Clone, Debug, Serialize)]
pub struct AgentError {
    pub code: i32,
    pub message: String,
}

impl AgentError {
    pub(crate) fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub(crate) fn invalid(message: impl std::fmt::Display) -> Self {
        Self::new(-32602, message.to_string())
    }

    pub(crate) fn unavailable(message: impl Into<String>) -> Self {
        Self::new(-32000, message)
    }

    pub(crate) fn internal(error: impl std::fmt::Display) -> Self {
        Self::new(-32603, error.to_string())
    }
}

pub type AgentResult = Result<Value, AgentError>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    jsonrpc: String,
    method: String,
    #[serde(default, deserialize_with = "present_value")]
    params: Option<Value>,
    #[serde(default, deserialize_with = "present_value")]
    id: Option<Value>,
}

fn present_value<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

/// Handles the request/reply subset used by the private agent pipes.
pub fn dispatch_line(
    line: &str,
    execute: impl FnOnce(AgentRequest) -> AgentResult,
) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(_) => {
            return Some(response(
                Value::Null,
                Err(AgentError::new(-32700, "Parse error")),
            ));
        }
    };
    let envelope: Envelope = match serde_json::from_value(message) {
        Ok(envelope) => envelope,
        Err(_) => return Some(invalid_request()),
    };
    if envelope.jsonrpc != "2.0"
        || envelope
            .id
            .as_ref()
            .is_some_and(|id| !id.is_null() && !id.is_number() && !id.is_string())
    {
        return Some(invalid_request());
    }
    // The private API is request/reply. Notifications never invoke scene tools.
    let id = envelope.id?;
    let result = match envelope.method.as_str() {
        "session.status" | "scene.find" | "scene.inspect" | "view.capture"
        | "parameter.propose" | "record.note" => {
            let params = envelope.params.unwrap_or_else(|| json!({}));
            serde_json::from_value(json!({"method": envelope.method, "params": params}))
                .map_err(AgentError::invalid)
                .and_then(execute)
        }
        _ => Err(AgentError::new(-32601, "Method not found")),
    };
    Some(response(id, result))
}

fn invalid_request() -> Value {
    response(Value::Null, Err(AgentError::new(-32600, "Invalid request")))
}

fn response(id: Value, result: AgentResult) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    }
}
