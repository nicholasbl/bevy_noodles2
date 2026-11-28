#[path = "../../examples/common/global_spacing.rs"]
mod global_spacing;
#[allow(dead_code)]
#[path = "../../examples/common/interaction_demo.rs"]
mod interaction_demo;
#[allow(dead_code)]
#[path = "../../examples/common/network_args.rs"]
mod network_args;
#[path = "../../examples/common/proposal_authority.rs"]
mod proposal_authority;

use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bevy::{asset::AssetPlugin, prelude::*};
use bevy_noodles2::prelude::*;
use bevy_noodles2_agent::{AgentPlugin, dispatch_line};
use serde_json::{Value, json};

struct OutputDirectory(PathBuf);

impl OutputDirectory {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("n2-agent-test-{}", uuid::Uuid::new_v4())))
    }
}

impl Drop for OutputDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn app(role: N2SessionRole, transport: N2TransportPlugin) -> App {
    let mut app = App::new();
    app.insert_resource(role).add_plugins((
        MinimalPlugins,
        AssetPlugin::default(),
        N2Plugin,
        transport,
    ));
    app
}

fn host() -> (App, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    drop(listener);
    let mut host = app(
        N2SessionRole::Bookkeeper,
        N2TransportPlugin::default().with_tcp(address.clone(), "127.0.0.1:0"),
    );
    host.init_resource::<ButtonInput<KeyCode>>();
    interaction_demo::install(&mut host);
    global_spacing::install(&mut host);
    host.update();
    (host, address)
}

fn drive_until_done(
    host: &mut App,
    mut client: Option<&mut App>,
    task: &thread::JoinHandle<()>,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(25);
    while !task.is_finished() && Instant::now() < deadline {
        host.update();
        if let Some(client) = client.as_deref_mut() {
            client.update();
        }
        thread::sleep(Duration::from_millis(5));
    }
    task.is_finished()
}

fn exercise(mut transact: impl FnMut(Value) -> Value, capture: bool) {
    let mut id = 0;
    let mut call = |method: &str, params: Value| {
        id += 1;
        let reply = transact(json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}));
        assert_eq!(reply["id"], id);
        assert!(reply.get("error").is_none(), "{reply}");
        reply["result"].clone()
    };

    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let status = call("session.status", json!({}));
        if status["phase"] == "live" {
            break;
        }
        assert!(Instant::now() < deadline, "{status}");
        thread::sleep(Duration::from_millis(50));
    }
    let roots = call("scene.find", json!({"parameter_roots_only":true}));
    let root = &roots["entities"][0];
    assert_eq!(root["name"], "Scene settings");
    assert_eq!(root["global"], true);
    let scene = call("scene.inspect", json!({"entity_id": root["id"]}));
    let parameter = &scene["parameter_tree"]["nodes"][1];
    assert_eq!(parameter["label"], "Scene spacing");
    assert_eq!(parameter["definition"]["unit"], "m");
    assert_eq!(parameter["value"]["value"], 1.0);

    let take = |call: &mut dyn FnMut(&str, Value) -> Value| {
        let capture = call("view.capture", json!({"width":320, "height":240}));
        let path = Path::new(capture["path"].as_str().unwrap());
        let image = image::open(path).unwrap().into_rgb8();
        assert_eq!(image.dimensions(), (320, 240));
        assert!(
            image.pixels().any(|p| p[0] > p[1].saturating_add(20)),
            "Expected visible red sphere"
        );
        (capture["id"].clone(), image)
    };
    let before = capture.then(|| take(&mut call));

    let applied = call(
        "parameter.propose",
        json!({
            "parameter_id":parameter["id"], "value":{"type":"f64","value":1.5},
        }),
    );
    assert_eq!(applied["outcome"], "observed");
    assert_eq!(applied["previous"]["value"], 1.0);
    assert_eq!(applied["last_observed"]["value"], 1.5);
    let repeated = call(
        "parameter.propose",
        json!({
            "parameter_id":parameter["id"], "value":{"type":"f64","value":1.5},
        }),
    );
    assert_eq!(repeated["outcome"], "already_current");

    let captures = if let Some((before_id, before_image)) = before {
        let (after_id, after_image) = take(&mut call);
        assert_ne!(before_image, after_image);
        vec![before_id, after_id]
    } else {
        vec![]
    };
    let note = call(
        "record.note",
        json!({
            "text":"Verified spacing at 1.5 m", "entity_ids":[parameter["id"]], "capture_ids":captures,
        }),
    );
    let saved: Value =
        serde_json::from_reader(std::fs::File::open(note["path"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(saved["capture_ids"], json!(captures));
    assert_eq!(saved["text"], "Verified spacing at 1.5 m");
}

#[test]
fn spacing_agent_verifies_parameter_and_records_note() {
    let (mut host, address) = host();
    let output = OutputDirectory::new();
    let plugin = AgentPlugin::new(&output.0).unwrap();
    let client = plugin.client();
    let mut peer = app(
        N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp { address },
        },
        N2TransportPlugin::default(),
    );
    peer.add_plugins(plugin);

    let script = thread::spawn(move || {
        exercise(
            |request| {
                dispatch_line(&request.to_string(), |request| {
                    client.request_blocking(request)
                })
                .unwrap()
            },
            false,
        );
    });
    let finished = drive_until_done(&mut host, Some(&mut peer), &script);
    drop(peer);
    script.join().unwrap();
    assert!(finished);
}

#[test]
#[ignore = "requires a working GPU backend for offscreen Bevy rendering"]
fn spacing_agent_captures_before_and_after_over_stdio() {
    let (mut host, address) = host();
    let output = OutputDirectory::new();
    let executable = env!("CARGO_BIN_EXE_agent_peer");
    let adapter = std::env::var_os("N2_AGENT_MCP");
    let mut command = if let Some(path) = &adapter {
        let mut command = Command::new(path);
        command.arg("--peer").arg(executable);
        command
    } else {
        Command::new(executable)
    };
    let mut peer = command
        .arg("--connect")
        .arg(address)
        .arg("--output")
        .arg(&output.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = peer.stdin.take().unwrap();
    let mut output_reader = BufReader::new(peer.stdout.take().unwrap());
    let script = thread::spawn(move || {
        if adapter.is_some() {
            let initialized = transact(
                &mut input,
                &mut output_reader,
                json!({
                    "jsonrpc":"2.0", "id":"init", "method":"initialize",
                    "params":{"protocolVersion":"2025-11-25","capabilities":{},
                        "clientInfo":{"name":"spacing-test","version":"1.0"}},
                }),
            );
            assert_eq!(initialized["result"]["serverInfo"]["name"], "n2-agent-mcp");
            writeln!(
                input,
                "{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}}"
            )
            .unwrap();
            exercise_mcp(|request| transact(&mut input, &mut output_reader, request));
        } else {
            exercise(
                |request| transact(&mut input, &mut output_reader, request),
                true,
            );
        }
    });

    let finished = drive_until_done(&mut host, None, &script);
    if !finished {
        let _ = peer.kill();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = peer.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            peer.kill().unwrap();
            break peer.wait().unwrap();
        }
        thread::sleep(Duration::from_millis(10));
    };
    script.join().unwrap();
    assert!(finished && status.success());
}

fn transact(input: &mut impl Write, output: &mut impl BufRead, request: Value) -> Value {
    writeln!(input, "{request}").unwrap();
    let mut line = String::new();
    assert_ne!(output.read_line(&mut line).unwrap(), 0);
    serde_json::from_str(&line).unwrap()
}

fn exercise_mcp(mut transact: impl FnMut(Value) -> Value) {
    let listed = transact(json!({"jsonrpc":"2.0", "id":"list", "method":"tools/list"}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 6);
    assert!(
        tools
            .iter()
            .all(|tool| tool["inputSchema"]["type"] == "object")
    );

    let invalid_target = transact(json!({
        "jsonrpc":"2.0", "id":"invalid", "method":"tools/call",
        "params":{"name":"scene_inspect","arguments":{"entity_id":"18446744073709551615"}},
    }));
    assert_eq!(invalid_target["result"]["isError"], true);

    exercise(
        |request| {
            let name = request["method"].as_str().unwrap().replace('.', "_");
            let reply = transact(json!({
                "jsonrpc":"2.0", "id":request["id"], "method":"tools/call",
                "params":{"name":name,"arguments":request["params"]},
            }));
            let result = &reply["result"];
            assert_eq!(result["isError"], false, "{reply}");
            let metadata = &result["structuredContent"];
            if name == "view_capture" {
                let image = result["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|block| block["type"] == "image")
                    .unwrap();
                assert_eq!(image["mimeType"], "image/png");
                let bytes = STANDARD.decode(image["data"].as_str().unwrap()).unwrap();
                assert_eq!(
                    bytes,
                    std::fs::read(metadata["path"].as_str().unwrap()).unwrap()
                );
            }
            json!({"id":reply["id"], "result":metadata})
        },
        true,
    );
}
