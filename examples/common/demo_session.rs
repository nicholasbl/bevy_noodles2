#[path = "network_args.rs"]
mod network_args;
#[path = "transport.rs"]
mod transport;

use bevy_noodles2::prelude::*;

pub fn from_args() -> Result<Option<(N2SessionRole, N2TransportPlugin)>, String> {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.next_if(|arg| arg == "--join").is_some() {
        let (address, _) = network_args::parse_client(args, false)?;
        Ok(address.map(|address| {
            (
                N2SessionRole::Join {
                    parent: N2ParentEndpoint::Tcp { address },
                },
                N2TransportPlugin::default(),
            )
        }))
    } else {
        let (transport, _) = transport::from_args(args, false).map_err(|error| {
            format!("{error}; to join, pass --join [--connect-host HOST --connect-port PORT | --discover NAME]")
        })?;
        Ok(Some((N2SessionRole::Bookkeeper, transport)))
    }
}
