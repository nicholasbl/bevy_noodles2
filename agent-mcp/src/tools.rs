use std::path::{Path, PathBuf};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use crate::peer::Peer;

struct Route {
    method: &'static str,
    tool: Tool,
}

pub(crate) struct AgentTools {
    peer: Peer,
    artifact_root: PathBuf,
    routes: Vec<Route>,
}

impl AgentTools {
    pub(crate) fn new(peer: Peer, artifact_root: PathBuf) -> Self {
        Self {
            peer,
            artifact_root,
            routes: catalog(),
        }
    }

    async fn capture_result(&self, result: Value) -> Result<CallToolResult, String> {
        const MAX_PNG_BYTES: u64 = 20 * 1024 * 1024;
        let path = result["path"]
            .as_str()
            .ok_or("Agent peer returned no capture path")?;
        let id = result["id"]
            .as_str()
            .ok_or("Agent peer returned no capture ID")?;
        let path = tokio::fs::canonicalize(path)
            .await
            .map_err(|error| format!("Capture unavailable: {error}"))?;
        if path.parent().and_then(Path::parent) != Some(&self.artifact_root)
            || !path
                .file_name()
                .is_some_and(|name| name == std::ffi::OsStr::new(&format!("{id}.png")))
        {
            return Err("Agent peer returned a capture outside its run directory".into());
        }
        let open_error = |error| format!("Capture unavailable: {error}");
        let file = tokio::fs::File::open(path).await.map_err(open_error)?;
        let mut bytes = Vec::new();
        file.take(MAX_PNG_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(open_error)?;
        if bytes.len() as u64 > MAX_PNG_BYTES || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err("Agent peer capture is not a PNG within the 20 MiB limit".into());
        }
        let mut reply = CallToolResult::structured(result);
        reply
            .content
            .push(ContentBlock::image(STANDARD.encode(bytes), "image/png"));
        Ok(reply)
    }
}

impl ServerHandler for AgentTools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("n2-agent-mcp", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Call session_status to check that the NOODLES2 peer is live. Use scene_find and scene_inspect to discover entity and parameter IDs. For parameter edits, report the value actually observed in the session.",
            )
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            self.routes.iter().map(|route| route.tool.clone()).collect(),
        ))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.routes
            .iter()
            .find(|route| route.tool.name == name)
            .map(|route| route.tool.clone())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let route = self
            .routes
            .iter()
            .find(|route| route.tool.name == request.name)
            .ok_or_else(|| {
                ErrorData::invalid_params(format!("Unknown tool {}", request.name), None)
            })?;
        let result = match self
            .peer
            .call(route.method, request.arguments.unwrap_or_default())
            .await
        {
            Ok(result) if route.method == "view.capture" => self.capture_result(result).await,
            Ok(result) => Ok(CallToolResult::structured(result)),
            Err(error) => Err(error),
        };
        Ok(result
            .unwrap_or_else(|error| CallToolResult::error(vec![ContentBlock::text(error)]))
            .into())
    }
}

fn catalog() -> Vec<Route> {
    let entity_id = json!({"type":"string","pattern":"^[0-9]+$","description":"NOODLES2 entity ID as a decimal string."});
    vec![
        route(
            "session_status",
            "session.status",
            "Read the NOODLES2 connection phase and estimated session time.",
            json!({}),
            &[],
        ),
        route(
            "scene_find",
            "scene.find",
            "Find replicated entities or parameter roots by name. Pass next_cursor back as cursor for the next page.",
            json!({
                "query":{"type":"string"},
                "parameter_roots_only":{"type":"boolean"},
                "cursor":entity_id,
                "limit":{"type":"integer","minimum":1,"maximum":100},
            }),
            &[],
        ),
        route(
            "scene_inspect",
            "scene.inspect",
            "Read an entity's transform, hierarchy, or parameter graph. A parameter root can expose child control IDs, values, and limits.",
            json!({"entity_id":entity_id}),
            &["entity_id"],
        ),
        route(
            "view_capture",
            "view.capture",
            "Render a PNG from the agent camera. Optionally focus on a scene entity.",
            json!({
                "focus_entity_id":entity_id,
                "width":{"type":"integer","minimum":64,"maximum":2048},
                "height":{"type":"integer","minimum":64,"maximum":2048},
            }),
            &[],
        ),
        route(
            "parameter_propose",
            "parameter.propose",
            "Propose a parameter value and wait briefly for it to appear in replicated state. Returns the last observed value and outcome.",
            json!({
                "parameter_id":entity_id,
                "value":{
                    "type":"object", "required":["type","value"], "additionalProperties":false,
                    "properties":{"type":{"type":"string"},"value":{}},
                    "oneOf":[
                        {"properties":{"type":{"const":"f64"},"value":{"type":"number"}}},
                        {"properties":{"type":{"const":"i64"},"value":{"type":"string","pattern":"^-?[0-9]+$"}}},
                        {"properties":{"type":{"const":"bool"},"value":{"type":"boolean"}}},
                        {"properties":{"type":{"const":"option_id"},"value":{"type":"integer"}}},
                    ],
                },
            }),
            &["parameter_id", "value"],
        ),
        route(
            "record_note",
            "record.note",
            "Save a note in the agent run directory, with optional entity and capture references.",
            json!({
                "text":{"type":"string","minLength":1,"maxLength":16384},
                "entity_ids":{"type":"array","items":entity_id,"maxItems":256},
                "capture_ids":{"type":"array","items":{"type":"string","format":"uuid"},"maxItems":32},
            }),
            &["text"],
        ),
    ]
}

fn route(
    name: &'static str,
    method: &'static str,
    description: &'static str,
    properties: Value,
    required: &[&str],
) -> Route {
    let schema = json!({
        "type":"object","properties":properties,"required":required,"additionalProperties":false,
    })
    .as_object()
    .expect("schema is an object")
    .clone();
    Route {
        method,
        tool: Tool::new(name, description, schema),
    }
}
