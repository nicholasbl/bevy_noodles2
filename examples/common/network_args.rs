use std::{
    ffi::OsString,
    net::{Ipv4Addr, Ipv6Addr},
    path::PathBuf,
    time::Duration,
};

use bevy_noodles2::peer_transport::{
    N2_TCP_PORT, N2DiscoverySettings, discover_tcp_peers, resolve_tcp_peer,
};
use url::Host;

pub struct NetworkArgs<const N: usize> {
    pub host: Host<String>,
    pub ports: [u16; N],
    #[allow(dead_code)]
    pub advertise: Option<N2DiscoverySettings>,
    discover: Option<String>,
    list_peers: bool,
}

// Publisher-only examples share this module.
#[allow(dead_code)]
pub fn parse_client(
    args: impl IntoIterator<Item = OsString>,
    allow_paths: bool,
) -> Result<(Option<String>, Vec<PathBuf>), String> {
    let (network, paths) = parse(
        args,
        "--connect-host",
        [("--connect-port", N2_TCP_PORT)],
        allow_paths,
    )?;
    let timeout = Duration::from_secs(3);
    let address = if network.list_peers {
        let peers = discover_tcp_peers(timeout).map_err(|error| error.to_string())?;
        if peers.is_empty() {
            println!("No NOODLES2 peers found on the LAN.");
        }
        for peer in peers {
            println!("{:?} ({:?})", peer.display_name, peer.service_name);
            if let Some(version) = peer.protocol_version {
                println!("  Protocol version {version}");
            }
            if let Some(description) = peer.description {
                println!("  {description:?}");
            }
            for address in peer.addresses {
                println!("  {address}");
            }
        }
        None
    } else if let Some(name) = network.discover {
        Some(
            resolve_tcp_peer(&name, timeout)
                .map_err(|error| error.to_string())?
                .to_string(),
        )
    } else {
        Some(format!("{}:{}", network.host, network.ports[0]))
    };
    Ok((address, paths))
}

pub fn parse<const N: usize>(
    args: impl IntoIterator<Item = OsString>,
    host_flag: &str,
    port_flags: [(&str, u16); N],
    allow_paths: bool,
) -> Result<(NetworkArgs<N>, Vec<PathBuf>), String> {
    let mut args = args.into_iter();
    let mut host = None;
    let mut ports = [None; N];
    let mut paths = Vec::new();
    let mut advertise = false;
    let mut settings = N2DiscoverySettings::default();
    let mut discover = None;
    let mut list_peers = false;
    let hosting = host_flag == "--bind-host";
    while let Some(arg) = args.next() {
        let option = arg.to_str().unwrap_or_default();
        if allow_paths && option == "--" {
            paths.extend(args.map(PathBuf::from));
            break;
        }

        let (flag, inline_value) = option
            .split_once('=')
            .map_or((option, None), |(flag, value)| (flag, Some(value)));
        let mut value = |kind| {
            inline_value
                .map(str::to_owned)
                .or_else(|| args.next().and_then(|value| value.into_string().ok()))
                .filter(|value| !value.is_empty() && !value.starts_with('-'))
                .ok_or_else(|| format!("{flag} requires {kind}"))
        };

        if hosting && flag == "--advertise" && inline_value.is_none() && !advertise {
            advertise = true;
        } else if hosting && flag == "--display-name" && settings.display_name.is_none() {
            settings.display_name = Some(value("a display name")?);
        } else if hosting && flag == "--description" && settings.description.is_none() {
            settings.description = Some(value("a description")?);
        } else if !hosting && flag == "--discover" && discover.is_none() {
            discover = Some(value("a peer name")?);
        } else if !hosting && flag == "--list-peers" && inline_value.is_none() && !list_peers {
            list_peers = true;
        } else if flag == host_flag {
            if host.is_some() {
                return Err(format!("{flag} may only be passed once"));
            }
            let value = value("a host")?;
            host = Some(match value.parse::<Ipv6Addr>() {
                Ok(ip) => Host::Ipv6(ip),
                Err(_) => Host::parse(&value).map_err(|_| {
                    format!("{flag} expects a hostname or IP address, got {value:?}")
                })?,
            });
        } else if let Some(index) = port_flags.iter().position(|(name, _)| *name == flag) {
            if ports[index].is_some() {
                return Err(format!("{flag} may only be passed once"));
            }
            let value = value("a port")?;
            ports[index] =
                Some(value.parse::<u16>().map_err(|_| {
                    format!("{flag} expects a port from 0 to 65535, got {value:?}")
                })?);
        } else if allow_paths && !arg.as_encoded_bytes().starts_with(b"-") {
            paths.push(PathBuf::from(arg));
        } else {
            let mut options = format!("[{host_flag} HOST]");
            for (flag, _) in port_flags {
                options.push_str(&format!(" [{flag} PORT]"));
            }
            options.push_str(if hosting {
                " [--advertise [--display-name NAME] [--description TEXT]]"
            } else {
                " or --list-peers or --discover NAME"
            });
            return Err(format!("unexpected argument {arg:?}; expected {options}"));
        }
    }
    if !advertise && (settings.display_name.is_some() || settings.description.is_some()) {
        return Err("--display-name and --description require --advertise".into());
    }
    if (list_peers || discover.is_some())
        && (host.is_some() || ports.iter().any(Option::is_some) || list_peers && discover.is_some())
    {
        return Err("choose one of a manual address, --list-peers, or --discover NAME".into());
    }
    Ok((
        NetworkArgs {
            host: host.unwrap_or(Host::Ipv4(Ipv4Addr::LOCALHOST)),
            ports: std::array::from_fn(|index| ports[index].unwrap_or(port_flags[index].1)),
            advertise: advertise.then_some(settings),
            discover,
            list_peers,
        },
        paths,
    ))
}
