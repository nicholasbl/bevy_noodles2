use std::{
    ffi::OsString,
    net::{Ipv4Addr, Ipv6Addr},
    path::PathBuf,
};

use url::Host;

pub const TCP_PORT: u16 = 7100;

pub fn parse(
    args: impl IntoIterator<Item = OsString>,
    flag: &str,
    allow_paths: bool,
) -> Result<(Host<String>, Vec<PathBuf>), String> {
    let mut args = args.into_iter();
    let mut host = None;
    let mut paths = Vec::new();
    while let Some(arg) = args.next() {
        let option = arg.to_str().unwrap_or_default();
        if allow_paths && option == "--" {
            paths.extend(args.map(PathBuf::from));
            break;
        }

        let value = if option == flag {
            Some(
                args.next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or_else(|| format!("{flag} requires a host"))?,
            )
        } else {
            option
                .strip_prefix(flag)
                .and_then(|suffix| suffix.strip_prefix('='))
                .map(str::to_owned)
        };

        if let Some(value) = value {
            if host.is_some() {
                return Err(format!("{flag} may only be passed once"));
            }
            if value.is_empty() || value.starts_with('-') {
                return Err(format!("{flag} requires a host"));
            }
            host = Some(match value.parse::<Ipv6Addr>() {
                Ok(ip) => Host::Ipv6(ip),
                Err(_) => Host::parse(&value).map_err(|_| {
                    format!("{flag} expects a hostname or IP address, got {value:?}")
                })?,
            });
        } else if allow_paths && !arg.as_encoded_bytes().starts_with(b"-") {
            paths.push(PathBuf::from(arg));
        } else {
            return Err(format!(
                "unexpected argument {arg:?}; expected [{flag} HOST]"
            ));
        }
    }
    Ok((host.unwrap_or(Host::Ipv4(Ipv4Addr::LOCALHOST)), paths))
}
