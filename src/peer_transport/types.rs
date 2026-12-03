const MAX_MAIN_MESSAGE: usize = 1 << 28;
const MAX_OOB_CONTROL: usize = 64 * 1024;
const EDGE_QUEUE_CAPACITY: usize = 64;
const MAX_MESSAGES_PER_FRAME: usize = 256;

#[derive(Resource, Clone, Debug)]
pub struct N2OobSettings {
    pub max_payload_bytes: u64,
    pub max_fetched_cache_bytes: u64,
    pub max_pending_records_per_edge: usize,
    pub max_concurrent_fetches_per_edge: usize,
    pub reconnect_interval: Duration,
    pub restore_timeout: Duration,
    /// Maximum time a main record may wait for its required payloads.
    pub fetch_timeout: Duration,
}

#[derive(Resource, Default)]
struct OobFetchRegistry {
    outstanding: HashMap<OOBContentKey, (Entity, u32)>,
    fetched_bytes: u64,
}

impl Default for N2OobSettings {
    fn default() -> Self {
        Self {
            max_payload_bytes: 512 * 1024 * 1024,
            max_fetched_cache_bytes: 2 * 1024 * 1024 * 1024,
            max_pending_records_per_edge: 64,
            max_concurrent_fetches_per_edge: 16,
            reconnect_interval: Duration::from_millis(250),
            restore_timeout: Duration::from_secs(10),
            fetch_timeout: Duration::from_secs(30),
        }
    }
}

#[derive(Clone, Debug)]
pub struct N2TcpListener {
    pub main_address: String,
    pub oob_address: String,
}

#[derive(Clone, Debug)]
pub struct N2WebSocketListener {
    pub main_address: String,
    pub oob_address: String,
    pub oob_path: String,
}

/// Deadlines for establishing links. Insert before installing the transport plugin.
#[derive(Resource, Clone, Debug)]
pub struct N2TransportTimeouts {
    pub main_connect: Duration,
    pub introduction: Duration,
    pub join: Duration,
    pub oob_connect: Duration,
    pub oob_authentication: Duration,
}

impl Default for N2TransportTimeouts {
    fn default() -> Self {
        Self {
            main_connect: Duration::from_secs(5),
            introduction: Duration::from_secs(5),
            join: Duration::from_secs(30),
            oob_connect: Duration::from_secs(2),
            oob_authentication: Duration::from_secs(2),
        }
    }
}

#[derive(Resource, Clone, Debug, Default, Eq, PartialEq)]
pub struct N2TransportStatus {
    pub connected_edges: usize,
    pub pending_oob_fetches: usize,
    pub pending_oob_records: usize,
    pub fetched_oob_bytes: u64,
    pub oob_ready_edges: usize,
    pub oob_reconnecting_edges: usize,
    pub last_error: Option<String>,
    /// Last error on each currently tracked edge.
    pub edge_errors: std::collections::BTreeMap<u64, String>,
}

/// Optional child listeners plus the always-available parent connector.
#[derive(Default)]
pub struct N2TransportPlugin {
    main: Vec<ListenAddress>,
    oob: Vec<ListenAddress>,
    allow_unix_oob: bool,
    discovery: Option<(N2DiscoverySettings, DiscoveryScope)>,
}

impl N2TransportPlugin {
    /// Advertise the first LAN-reachable main TCP listener with a matching TCP asset listener.
    pub fn advertise_tcp(mut self, settings: N2DiscoverySettings) -> Self {
        self.discovery = Some((settings, DiscoveryScope::Tcp));
        self
    }

    /// Advertise each LAN-reachable TCP or WebSocket main listener with a matching asset listener.
    pub fn advertise(mut self, settings: N2DiscoverySettings) -> Self {
        self.discovery = Some((settings, DiscoveryScope::All));
        self
    }

    pub fn with_tcp(self, main: impl Into<String>, oob: impl Into<String>) -> Self {
        self.listen_main_tcp(main).listen_oob_tcp(oob)
    }

    pub fn with_websocket(
        self,
        main: impl Into<String>,
        oob: impl Into<String>,
        oob_path: impl Into<String>,
    ) -> Self {
        self.listen_main_websocket(main)
            .listen_oob_websocket(oob, oob_path)
    }

    pub fn listen_main_tcp(mut self, address: impl Into<String>) -> Self {
        self.main.push(ListenAddress::Tcp(address.into()));
        self
    }

    pub fn listen_main_websocket(mut self, address: impl Into<String>) -> Self {
        self.main
            .push(ListenAddress::WebSocket(address.into(), None));
        self
    }

    pub fn listen_oob_tcp(mut self, address: impl Into<String>) -> Self {
        self.oob.push(ListenAddress::Tcp(address.into()));
        self
    }

    pub fn listen_oob_websocket(
        mut self,
        address: impl Into<String>,
        path: impl Into<String>,
    ) -> Self {
        let path = path.into();
        assert!(
            path.starts_with('/') && !path.as_bytes().contains(&0),
            "OOB WebSocket path must be an absolute, NUL-free path"
        );
        self.oob
            .push(ListenAddress::WebSocket(address.into(), Some(path)));
        self
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn listen_main_unix(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.main.push(ListenAddress::Unix(path.into()));
        self
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn listen_oob_unix(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        let path = path.into();
        assert!(
            path.is_absolute(),
            "advertised Unix OOB paths must be absolute"
        );
        self.oob.push(ListenAddress::Unix(path));
        self
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn allow_unix_oob(mut self) -> Self {
        self.allow_unix_oob = true;
        self
    }
}

#[derive(Component)]
struct TransportEdge {
    id: u64,
    introduced_at: Instant,
    parent: bool,
    tx: async_channel::Sender<Bytes>,
    rx: async_channel::Receiver<Bytes>,
    oob_ready: bool,
    oob: Option<OobLink>,
    oob_connector: Option<OobConnector>,
    oob_lost_at: Option<Instant>,
    next_oob_retry: Option<Instant>,
    oob_reconnecting: bool,
    closing: bool,
    live: bool,
    held: std::collections::VecDeque<PendingMainRecord>,
    outstanding: HashMap<OOBContentKey, u32>,
    next_request_id: u32,
}

struct PendingMainRecord {
    bytes: Bytes,
    requirements: Vec<(generated::OOBContent, u64)>,
    queued_at: Instant,
}

struct OobLink {
    tx: async_channel::Sender<OobOutgoing>,
    rx: async_channel::Receiver<OobIncoming>,
}

enum OobOutgoing {
    Control(generated::OOBMessage),
    Success(generated::OOBFetchSuccess, Bytes),
}

enum OobIncoming {
    Request(generated::OOBFetchRequest),
    Fetched(generated::OOBFetchSuccess, Bytes),
    Failed(generated::OOBFetchFailure),
    Closed(String),
}

#[derive(Clone)]
struct OobConnector {
    main: N2ParentEndpoint,
    channel: generated::OOBAssetChannel,
    allow_unix: bool,
    timeouts: N2TransportTimeouts,
    max_payload_bytes: u64,
}

enum TransportEvent {
    ServerEdge {
        id: u64,
        introduction: generated::Introduction,
        endpoints: generated::OOBEndpoints,
        token: [u8; 32],
        reply: async_channel::Sender<Result<generated::IntroductionReply>>,
        tx: async_channel::Sender<Bytes>,
        rx: async_channel::Receiver<Bytes>,
    },
    ParentEdge {
        id: u64,
        tx: async_channel::Sender<Bytes>,
        rx: async_channel::Receiver<Bytes>,
        oob: OobLink,
        connector: OobConnector,
    },
    OobReady(u64, OobLink),
    OobReconnectFailed(u64, String),
    DiscoveryReady(Vec<DiscoveryEndpoint>),
    ListenersFailed(String),
    Closed(u64),
    Failed(String),
}

struct ListenerDiscovery {
    settings: N2DiscoverySettings,
    endpoints: Vec<DiscoveryEndpoint>,
    attempted: bool,
    advertisement: Option<Advertisement>,
}

#[derive(Resource)]
struct TransportBridge {
    events: async_channel::Receiver<TransportEvent>,
    event_tx: async_channel::Sender<TransportEvent>,
    edge_by_id: HashMap<u64, Entity>,
    client_endpoint: Option<N2ParentEndpoint>,
    parent_id: Option<u64>,
    parent_task: Option<bevy::tasks::Task<()>>,
    _listeners: Option<bevy::tasks::Task<()>>,
    discovery: Option<ListenerDiscovery>,
    next_id: Arc<AtomicU64>,
    allow_unix_oob: bool,
}

impl Plugin for N2TransportPlugin {
    fn build(&self, app: &mut App) {
        if !app.world().contains_resource::<Assets<OOBPayload>>() {
            app.init_asset::<OOBPayload>();
        }
        app.init_resource::<OOBAssetResource>()
            .init_resource::<N2OobSettings>()
            .init_resource::<N2TransportTimeouts>();
        let (event_tx, events) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
        let tokens = Arc::new(DashMap::new());
        let next_id = Arc::new(AtomicU64::new(1));
        let discovery_scope = self.discovery.as_ref().map(|(_, scope)| *scope);

        let listeners = (!self.main.is_empty() || !self.oob.is_empty()).then(|| {
            let tx = event_tx.clone();
            let main = self.main.clone();
            let oob = self.oob.clone();
            let services = ListenerServices {
                events: tx.clone(),
                tokens,
                next_id: next_id.clone(),
                max_payload_bytes: app.world().resource::<N2OobSettings>().max_payload_bytes,
                timeouts: app.world().resource::<N2TransportTimeouts>().clone(),
            };
            IoTaskPool::get().spawn(async move {
                if let Err(error) = run_listeners(main, oob, services, discovery_scope).await {
                    let _ = tx
                        .send(TransportEvent::ListenersFailed(error.to_string()))
                        .await;
                }
            })
        });
        if discovery_scope.is_some() && listeners.is_none() {
            bevy::log::warn!("NOODLES2 mDNS requires main and asset listeners");
        }

        app.insert_resource(TransportBridge {
            events,
            event_tx,
            edge_by_id: HashMap::default(),
            client_endpoint: None,
            parent_id: None,
            parent_task: None,
            _listeners: listeners,
            discovery: self
                .discovery
                .clone()
                .map(|(settings, _)| ListenerDiscovery {
                    settings,
                    endpoints: Vec::new(),
                    attempted: false,
                    advertisement: None,
                }),
            next_id,
            allow_unix_oob: self.allow_unix_oob,
        })
        .init_resource::<N2TransportStatus>()
        .init_resource::<OobFetchRegistry>()
        .add_systems(First, pump_transport.in_set(N2PeerSet::Transport));
    }
}
