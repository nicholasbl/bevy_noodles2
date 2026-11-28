mod peer;
mod tools;

use std::{ffi::OsString, io, path::PathBuf, time::Duration};

use rmcp::ServiceExt;
use tokio::time::timeout;

use crate::{peer::Peer, tools::AgentTools};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::parse(std::env::args_os().skip(1))?;
    std::fs::create_dir_all(&config.output)?;
    let output = config.output.canonicalize()?;
    let (peer, mut worker) = Peer::launch(
        &config.peer,
        config.connection.0,
        &config.connection.1,
        &output,
    )
    .map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("Could not launch {}: {error}", config.peer.display()),
        )
    })?;
    let service = AgentTools::new(peer, output)
        .serve(rmcp::transport::stdio())
        .await;
    let result = match service {
        Ok(service) => service
            .waiting()
            .await
            .map(|_| ())
            .map_err(io::Error::other),
        Err(error) => Err(io::Error::other(error)),
    };
    if timeout(Duration::from_secs(3), &mut worker).await.is_err() {
        worker.abort();
        let _ = worker.await;
    }
    result?;
    Ok(())
}

struct Config {
    peer: PathBuf,
    connection: (&'static str, String),
    output: PathBuf,
}

impl Config {
    fn parse(args: impl IntoIterator<Item = OsString>) -> io::Result<Self> {
        let mut args = args.into_iter();
        let mut peer = None;
        let mut connection = None;
        let mut output = None;
        while let Some(argument) = args.next() {
            match argument.to_str() {
                Some("--peer") if peer.is_none() => {
                    peer = Some(PathBuf::from(args.next().ok_or_else(usage)?));
                }
                Some("--connect" | "--discover") if connection.is_none() => {
                    let flag = if argument == "--discover" {
                        "--discover"
                    } else {
                        "--connect"
                    };
                    connection = Some((
                        flag,
                        args.next()
                            .and_then(|arg| arg.into_string().ok())
                            .filter(|arg| !arg.is_empty() && !arg.starts_with('-'))
                            .ok_or_else(usage)?,
                    ));
                }
                Some("--output") if output.is_none() => {
                    output = Some(PathBuf::from(args.next().ok_or_else(usage)?));
                }
                _ => return Err(usage()),
            }
        }
        let peer = match peer {
            Some(peer) => peer,
            None => std::env::current_exe()?
                .with_file_name(format!("agent_peer{}", std::env::consts::EXE_SUFFIX)),
        };
        Ok(Self {
            peer,
            connection: connection.unwrap_or_else(|| ("--connect", "127.0.0.1:51000".into())),
            output: output.unwrap_or_else(|| std::env::temp_dir().join("noodles2-agent")),
        })
    }
}

fn usage() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "usage: n2-agent-mcp [--peer EXECUTABLE] [--connect HOST:PORT|ws://HOST:PORT/PATH | --discover NAME] [--output DIRECTORY]",
    )
}
