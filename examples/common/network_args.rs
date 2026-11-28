use std::{
    ffi::OsString,
    net::{Ipv4Addr, Ipv6Addr},
    path::PathBuf,
};

use url::Host;

pub struct NetworkArgs<const N: usize> {
    pub host: Host<String>,
    pub ports: [u16; N],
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

        if flag == host_flag {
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
            return Err(format!("unexpected argument {arg:?}; expected {options}"));
        }
    }
    Ok((
        NetworkArgs {
            host: host.unwrap_or(Host::Ipv4(Ipv4Addr::LOCALHOST)),
            ports: std::array::from_fn(|index| ports[index].unwrap_or(port_flags[index].1)),
        },
        paths,
    ))
}
