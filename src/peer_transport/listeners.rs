#[derive(Clone)]
enum ListenAddress {
    Tcp(String),
    WebSocket(String, Option<String>),
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    Unix(std::path::PathBuf),
}

enum Listener {
    Tcp(TcpListener),
    WebSocket(TcpListener, Option<String>),
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    Unix(UnixListener),
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
struct UnixListener {
    listener: async_net::unix::UnixListener,
    path: std::path::PathBuf,
    identity: (u64, u64),
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn socket_identity(path: &std::path::Path) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Drop for UnixListener {
    fn drop(&mut self) {
        if socket_identity(&self.path).is_ok_and(|id| id == self.identity) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Listener {
    async fn bind(address: ListenAddress) -> Result<Self> {
        Ok(match address {
            ListenAddress::Tcp(address) => Self::Tcp(TcpListener::bind(address).await?),
            ListenAddress::WebSocket(address, path) => {
                Self::WebSocket(TcpListener::bind(address).await?, path)
            }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            ListenAddress::Unix(path) => {
                let listener = async_net::unix::UnixListener::bind(&path)?;
                let identity = socket_identity(&path)?;
                Self::Unix(UnixListener {
                    listener,
                    path,
                    identity,
                })
            }
        })
    }

    fn log_open(&self, channel: &str) {
        let (scheme, listener, path) = match self {
            Self::Tcp(listener) => ("tcp", listener, ""),
            Self::WebSocket(listener, path) => ("ws", listener, path.as_deref().unwrap_or("")),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Self::Unix(listener) => {
                bevy::log::info!(
                    "NOODLES2 listening for {channel} on unix://{}",
                    listener.path.display()
                );
                return;
            }
        };
        if let Ok(address) = listener.local_addr() {
            bevy::log::info!("NOODLES2 listening for {channel} on {scheme}://{address}{path}");
        }
    }

    fn oob_endpoint(&self) -> Result<generated::OOBEndpoint> {
        Ok(match self {
            Self::Tcp(listener) => generated::OOBEndpoint::TCP(generated::OOBTCPEndpoint {
                port: listener.local_addr()?.port(),
            }),
            Self::WebSocket(listener, path) => {
                generated::OOBEndpoint::WebSocket(generated::OOBWebSocketEndpoint {
                    port: listener.local_addr()?.port(),
                    path: generated::OOBWebSocketPath(
                        path.as_ref().expect("OOB path").as_bytes().to_vec(),
                    ),
                })
            }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Self::Unix(listener) => {
                use std::os::unix::ffi::OsStrExt;
                generated::OOBEndpoint::UnixStream(generated::OOBUnixStreamEndpoint {
                    path: generated::OOBUnixPath(listener.path.as_os_str().as_bytes().to_vec()),
                })
            }
        })
    }

    fn discovery_endpoint(&self) -> Option<DiscoveryEndpoint> {
        let (listener, transport) = match self {
            Self::Tcp(listener) => (listener, DiscoveryTransport::Tcp),
            Self::WebSocket(listener, _) => (listener, DiscoveryTransport::WebSocket),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Self::Unix(_) => return None,
        };
        Some(DiscoveryEndpoint {
            address: listener.local_addr().ok()?,
            transport,
        })
    }
}

#[derive(Clone)]
struct ListenerServices {
    events: async_channel::Sender<TransportEvent>,
    tokens: Arc<DashMap<[u8; 32], u64>>,
    next_id: Arc<AtomicU64>,
    max_payload_bytes: u64,
    timeouts: N2TransportTimeouts,
}

struct EdgeToken {
    bytes: [u8; 32],
    tokens: Arc<DashMap<[u8; 32], u64>>,
}

impl Drop for EdgeToken {
    fn drop(&mut self) {
        self.tokens.remove(&self.bytes);
    }
}

impl ListenerServices {
    async fn introduce(
        &self,
        introduction: generated::Introduction,
        endpoints: generated::OOBEndpoints,
    ) -> Result<(
        u64,
        EdgeToken,
        generated::IntroductionReply,
        async_channel::Sender<Bytes>,
        async_channel::Receiver<Bytes>,
    )> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let token = EdgeToken {
            bytes: random_token(),
            tokens: self.tokens.clone(),
        };
        self.tokens.insert(token.bytes, id);
        let (tx, outgoing) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
        let (incoming, rx) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
        let (reply, reply_rx) = async_channel::bounded(1);
        self.events
            .send(TransportEvent::ServerEdge {
                id,
                introduction,
                endpoints,
                token: token.bytes,
                reply,
                tx,
                rx,
            })
            .await?;
        Ok((id, token, reply_rx.recv().await??, incoming, outgoing))
    }

    fn authenticate(&self, message: generated::OOBMessage) -> Result<u64> {
        let generated::OOBMessage::LinkIntroduction(intro) = message else {
            return Err("first OOB record is not LinkIntroduction".into());
        };
        Ok(*self
            .tokens
            .get(&intro.token.bytes.0)
            .context("unknown OOB link token")?)
    }

    async fn closed(&self, id: u64, token: EdgeToken) {
        drop(token);
        let _ = self.events.send(TransportEvent::Closed(id)).await;
    }

    fn spawn(&self, phase: &'static str, task: impl Future<Output = Result<()>> + Send + 'static) {
        let events = self.events.clone();
        IoTaskPool::get()
            .spawn(async move {
                let result = future::race(task, async {
                    events.closed().await;
                    Ok(())
                })
                .await;
                if let Err(error) = result {
                    let _ = events
                        .send(TransportEvent::Failed(format!("{phase}: {error}")))
                        .await;
                }
            })
            .detach();
    }
}

async fn run_listeners(
    main: Vec<ListenAddress>,
    oob: Vec<ListenAddress>,
    services: ListenerServices,
    discovery_scope: Option<DiscoveryScope>,
) -> Result<()> {
    if !main.is_empty() && oob.is_empty() {
        return Err("main listeners require at least one OOB listener".into());
    }
    let mut listeners = Vec::new();
    let mut endpoints = Vec::new();
    for address in oob {
        let listener = Listener::bind(address).await?;
        endpoints.push(listener.oob_endpoint()?);
        listeners.push((listener, None));
    }
    let endpoints = generated::OOBEndpoints(endpoints);
    for address in main {
        let mut advertised = endpoints.clone();
        if matches!(address, ListenAddress::WebSocket(..)) {
            // Browser peers need an OOB endpoint they can open over WebSocket.
            advertised
                .0
                .sort_by_key(|endpoint| !matches!(endpoint, generated::OOBEndpoint::WebSocket(_)));
        }
        listeners.push((Listener::bind(address).await?, Some(advertised)));
    }
    if let Some(scope) = discovery_scope {
        let assets = listeners
            .iter()
            .filter(|(_, endpoints)| endpoints.is_none())
            .filter_map(|(listener, _)| listener.discovery_endpoint())
            .collect::<Vec<_>>();
        let mut endpoints = listeners
            .iter()
            .filter(|(_, endpoints)| endpoints.is_some())
            .filter_map(|(listener, _)| listener.discovery_endpoint())
            .filter(|main| {
                matches!(scope, DiscoveryScope::All) || main.transport == DiscoveryTransport::Tcp
            })
            .filter_map(|main| {
                let address = assets
                    .iter()
                    .filter(|asset| asset.transport == main.transport)
                    .find_map(|asset| discovery_address(main.address, asset.address))?;
                Some(DiscoveryEndpoint { address, ..main })
            })
            .collect::<Vec<_>>();
        if matches!(scope, DiscoveryScope::Tcp) {
            endpoints.truncate(1);
        }
        if !endpoints.is_empty() {
            services
                .events
                .send(TransportEvent::DiscoveryReady(endpoints))
                .await?;
        } else {
            bevy::log::warn!(
                "NOODLES2 mDNS requires matching main and asset listeners reachable at the same LAN address"
            );
        }
    }
    futures::future::try_join_all(
        listeners
            .into_iter()
            .map(|(listener, endpoints)| accept_connections(listener, endpoints, services.clone())),
    )
    .await?;
    Ok(())
}

fn discovery_address(main: SocketAddr, oob: SocketAddr) -> Option<SocketAddr> {
    let main_ip = main.ip();
    let oob_ip = oob.ip();
    if main_ip.is_loopback() || oob_ip.is_loopback() || main.is_ipv4() != oob.is_ipv4() {
        return None;
    }
    if oob_ip.is_unspecified() || main_ip == oob_ip {
        Some(main)
    } else if main_ip.is_unspecified() {
        let mut address = oob;
        address.set_port(main.port());
        Some(address)
    } else {
        None
    }
}

async fn accept_connections(
    listener: Listener,
    endpoints: Option<generated::OOBEndpoints>,
    services: ListenerServices,
) -> Result<()> {
    listener.log_open(if endpoints.is_some() { "main" } else { "OOB" });
    loop {
        let context = services.clone();
        match &listener {
            Listener::Tcp(listener) => {
                let (stream, _) = listener.accept().await?;
                match endpoints.clone() {
                    Some(endpoints) => {
                        services.spawn("TCP main", serve_byte_main(stream, endpoints, context))
                    }
                    None => services.spawn("TCP OOB", serve_byte_oob(stream, context)),
                }
            }
            Listener::WebSocket(listener, path) => {
                let (stream, _) = listener.accept().await?;
                match endpoints.clone() {
                    Some(endpoints) => {
                        services.spawn("WebSocket main", serve_ws_main(stream, endpoints, context))
                    }
                    None => services.spawn(
                        "WebSocket OOB",
                        serve_ws_oob(stream, path.clone().unwrap(), context),
                    ),
                }
            }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Listener::Unix(listener) => {
                let (stream, _) = listener.listener.accept().await?;
                match endpoints.clone() {
                    Some(endpoints) => {
                        services.spawn("Unix main", serve_byte_main(stream, endpoints, context))
                    }
                    None => services.spawn("Unix OOB", serve_byte_oob(stream, context)),
                }
            }
        }
    }
}
