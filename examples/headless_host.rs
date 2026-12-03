//! Host an empty NOODLES2 session with `cargo run --example headless_host`.

#[path = "common/network_args.rs"]
mod network_args;
#[path = "common/transport.rs"]
mod transport;

use std::time::Duration;

use bevy::{
    app::{ScheduleRunnerPlugin, TerminalCtrlCHandlerPlugin},
    log::LogPlugin,
    prelude::*,
};
use bevy_noodles2::prelude::*;

fn main() -> Result<(), String> {
    let (transport, _) = transport::from_args(std::env::args_os().skip(1), false)?;
    App::new()
        .insert_resource(N2SessionRole::Bookkeeper)
        .insert_resource(N2PeerIdentity {
            name: "NOODLES2 headless host".into(),
            ..default()
        })
        .add_plugins(MinimalPlugins.set(ScheduleRunnerPlugin::run_loop(Duration::from_millis(16))))
        .add_plugins((
            LogPlugin::default(),
            TerminalCtrlCHandlerPlugin,
            AssetPlugin::default(),
            N2Plugin,
            transport,
        ))
        .run();
    Ok(())
}
