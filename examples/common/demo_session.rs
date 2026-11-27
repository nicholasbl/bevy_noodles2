#[path = "network_args.rs"]
mod network_args;
#[path = "transport.rs"]
mod transport;

use bevy_noodles2::prelude::*;

pub fn from_args() -> Result<(N2SessionRole, N2TransportPlugin), String> {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.next_if(|arg| arg == "--join").is_some() {
        let (host, _) = network_args::parse(args, "--connect-host", false)?;
        let address = format!("{host}:{}", network_args::TCP_PORT);
        Ok((
            N2SessionRole::Join {
                parent: N2ParentEndpoint::Tcp { address },
            },
            N2TransportPlugin::default(),
        ))
    } else {
        let (host, _) = network_args::parse(args, "--bind-host", false)
            .map_err(|error| format!("{error}; to join, pass --join [--connect-host HOST]"))?;
        Ok((N2SessionRole::Bookkeeper, transport::host_transport(&host)))
    }
}
