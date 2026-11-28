#[path = "network_args.rs"]
mod network_args;
#[path = "transport.rs"]
mod transport;

use bevy_noodles2::{peer_transport::N2_TCP_PORT, prelude::*};

use network_args::NetworkArgs;

pub fn from_args() -> Result<(N2SessionRole, N2TransportPlugin), String> {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.next_if(|arg| arg == "--join").is_some() {
        let (
            NetworkArgs {
                host,
                ports: [port],
            },
            _,
        ) = network_args::parse(
            args,
            "--connect-host",
            [("--connect-port", N2_TCP_PORT)],
            false,
        )?;
        let address = format!("{host}:{port}");
        Ok((
            N2SessionRole::Join {
                parent: N2ParentEndpoint::Tcp { address },
            },
            N2TransportPlugin::default(),
        ))
    } else {
        let (transport, _) = transport::from_args(args, false).map_err(|error| {
            format!("{error}; to join, pass --join [--connect-host HOST] [--connect-port PORT]")
        })?;
        Ok((N2SessionRole::Bookkeeper, transport))
    }
}
