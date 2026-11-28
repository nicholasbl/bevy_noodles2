# NOODLES2 agent peer

The companion crate exposes a replicated scene to a local tool runner. Install
`AgentPlugin` after the Bevy plugins and `N2Plugin` to use its typed
`AgentClient` from a worker thread. The `agent_peer` binary joins a NOODLES2
session, renders captures offscreen, and serves private JSON-RPC over stdio.

## Run locally

Start an example host from the repository root.

```sh
cargo run --example global_spacing
```

Start the agent peer in a second terminal or launch it as a child process.

```sh
cargo run -p bevy_noodles2_agent --bin agent_peer -- --connect 127.0.0.1:51000 --output target/agent-runs
```

`--connect` defaults to `127.0.0.1:51000` and also accepts a WebSocket URL such as `ws://127.0.0.1:53000/main`.
For a host advertising on the LAN, pass `--discover "Demo scene"` in place of
`--connect`. Use the example scene client's `--list-peers` to see the available
names.
Output defaults to the system temporary directory under `noodles2-agent`. Each
process creates its own run directory. Offscreen capture requires a working
Bevy graphics backend.

Send one JSON-RPC request per line to stdin and read one response per request
from stdout. Logs use stderr. Close stdin to stop the peer. Requests are
limited to 64 KiB. Check `session.status` until the response reports
`"phase":"live"` before inspecting or changing the scene.

```json
{"jsonrpc":"2.0","id":1,"method":"session.status"}
{"jsonrpc":"2.0","id":2,"method":"scene.find","params":{"parameter_roots_only":true}}
```

| Method | Parameters | Result |
| --- | --- | --- |
| `session.status` | Empty | Connection phase, local peer ID, estimated session time in seconds, and the latest transport error. |
| `scene.find` | Optional `query`, `parameter_roots_only`, `cursor`, and `limit` | Entity summaries and an optional next cursor. |
| `scene.inspect` | `entity_id` | Name, local transform, hierarchy references, and the parameter graph on a root. The graph lists nodes and their child IDs. |
| `view.capture` | Optional `focus_entity_id`, `width`, and `height` | PNG ID, absolute path, dimensions, local camera pose, and estimated session time. |
| `parameter.propose` | `parameter_id` and typed `value` | Outcome, previous value, and last observed value. |
| `record.note` | `text`, optional `entity_ids` and `capture_ids` | ID and absolute path of the saved JSON note. |

Entity IDs and `i64` values use decimal strings. Proposals support range,
number, toggle, select, and mode controls. Examples of typed values include
`{"type":"f64","value":1.5}`, `{"type":"i64","value":"42"}`,
`{"type":"bool","value":true}`, and `{"type":"option_id","value":0}`.
The peer withdraws each proposal after observing the requested state or timing
out. Outcomes are `already_current`, `observed`, and `not_confirmed`.
`observed` describes replicated state. Owner policy determines which proposals
take effect.

## Verify the workflow

```sh
cargo test -p bevy_noodles2_agent
cargo test -p bevy_noodles2_agent --test spacing -- --ignored
```

The first command tests discovery, the proposal, and a saved note against the
`global_spacing` host. The second runs the full scripted workflow through the
binary’s pipes and verifies the before-and-after PNGs.

## Connect an MCP host

Build the peer and the optional MCP adapter, then start the scene publisher.

```sh
cargo build -p bevy_noodles2_agent --bin agent_peer -p n2-agent-mcp --bin n2-agent-mcp
cargo run --example global_spacing
```

Register `n2-agent-mcp` as a local stdio MCP server. Use absolute paths in the
host configuration. For example, in a host that accepts `mcpServers` JSON:

```json
{
  "mcpServers": {
    "noodles2": {
      "command": "/path/to/bevy_noodles2/target/debug/n2-agent-mcp",
      "args": ["--connect", "127.0.0.1:51000", "--output", "/path/to/agent-runs"]
    }
  }
}
```

The adapter launches `agent_peer` from the same directory by default. Pass
`--peer /absolute/path/to/agent_peer` to select another binary. The adapter
also accepts `--discover NAME` in place of `--connect ADDRESS`.
It exposes the six methods above as MCP tools with underscores in their names,
such as `scene_inspect` and `view_capture`. Captures are returned as MCP PNG
image content with structured metadata. Try asking the agent to set scene
spacing to 1.5 m and show before-and-after captures.

Run the scripted GPU test through the MCP adapter with the following command.

```sh
N2_AGENT_MCP="$PWD/target/debug/n2-agent-mcp" cargo test -p bevy_noodles2_agent --test spacing -- --ignored
```
