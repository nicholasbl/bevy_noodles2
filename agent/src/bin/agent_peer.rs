use std::{
    ffi::OsString,
    io::{self, BufRead, Read, Write},
    path::PathBuf,
    time::Duration,
};

use bevy::{
    app::ScheduleRunnerPlugin, prelude::*, render::RenderPlugin, window::ExitCondition,
    winit::WinitPlugin,
};
use bevy_noodles2::{peer_transport::N2_TCP_PORT, prelude::*};
use bevy_noodles2_agent::{AgentClient, AgentPlugin, dispatch_line};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (parent, output) = arguments(std::env::args_os().skip(1))?;
    let agent = AgentPlugin::new(output)?;
    let client = agent.client();
    let (done, closed) = async_channel::bounded::<()>(1);
    std::thread::Builder::new()
        .name("agent-stdio".into())
        .spawn(move || {
            if let Err(error) = serve(client) {
                eprintln!("Agent stdio: {error}");
            }
            drop(done);
        })?;

    App::new()
        .insert_resource(N2SessionRole::Join { parent })
        .insert_resource(N2PeerIdentity {
            name: "NOODLES2 agent".into(),
            ..default()
        })
        .add_plugins(
            DefaultPlugins
                .set(WindowPlugin {
                    primary_window: None,
                    exit_condition: ExitCondition::DontExit,
                    ..default()
                })
                .set(RenderPlugin {
                    synchronous_pipeline_compilation: true,
                    ..default()
                })
                .disable::<WinitPlugin>(),
        )
        .add_plugins((
            ScheduleRunnerPlugin::run_loop(Duration::from_millis(16)),
            N2Plugin,
            N2TransportPlugin::default(),
            agent,
        ))
        .add_systems(Startup, spawn_lights)
        .add_systems(Update, move |mut exit: MessageWriter<AppExit>| {
            if closed.is_closed() {
                exit.write(AppExit::Success);
            }
        })
        .run();
    Ok(())
}

fn arguments(args: impl IntoIterator<Item = OsString>) -> io::Result<(N2ParentEndpoint, PathBuf)> {
    let mut args = args.into_iter();
    let mut address = None;
    let mut discover = None;
    let mut output = None;
    while let Some(argument) = args.next() {
        match argument.to_str() {
            Some(flag @ ("--connect" | "--discover"))
                if address.is_none() && discover.is_none() =>
            {
                let value = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .filter(|value| !value.is_empty() && !value.starts_with('-'))
                    .ok_or_else(usage)?;
                if flag == "--discover" {
                    discover = Some(value);
                } else {
                    address = Some(value);
                }
            }
            Some("--output") if output.is_none() => {
                output = Some(PathBuf::from(args.next().ok_or_else(usage)?));
            }
            _ => return Err(usage()),
        }
    }
    let address = address.unwrap_or_else(|| format!("127.0.0.1:{N2_TCP_PORT}"));
    let parent = if let Some(name) = discover {
        N2ParentEndpoint::Tcp {
            address: resolve_tcp_peer(&name, Duration::from_secs(3))?.to_string(),
        }
    } else if address.starts_with("ws://") {
        N2ParentEndpoint::WebSocket { url: address }
    } else if address.contains("://") {
        return Err(usage());
    } else {
        N2ParentEndpoint::Tcp { address }
    };
    Ok((
        parent,
        output.unwrap_or_else(|| std::env::temp_dir().join("noodles2-agent")),
    ))
}

fn usage() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "usage: agent_peer [--connect HOST:PORT|ws://HOST:PORT/PATH | --discover NAME] [--output DIRECTORY]",
    )
}

fn serve(client: AgentClient) -> io::Result<()> {
    const MAX_REQUEST_BYTES: u64 = 64 * 1024;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut input)
            .take(MAX_REQUEST_BYTES + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            return Ok(());
        }
        if line.len() as u64 > MAX_REQUEST_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Agent request exceeds 64 KiB",
            ));
        }
        let input = std::str::from_utf8(&line).unwrap_or("");
        if let Some(reply) = dispatch_line(input, |request| client.request_blocking(request)) {
            serde_json::to_writer(&mut output, &reply)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

fn spawn_lights(mut commands: Commands) {
    for (position, illuminance) in [
        (Vec3::new(3.0, 5.0, 4.0), 12_000.0),
        (Vec3::new(-4.0, 2.0, -1.0), 3_000.0),
    ] {
        commands.spawn((
            DirectionalLight {
                illuminance,
                ..default()
            },
            Transform::from_translation(position).looking_at(Vec3::ZERO, Vec3::Y),
            NoN2Publish,
        ));
    }
}
