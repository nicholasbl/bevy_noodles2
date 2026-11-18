use crate::utility::task::log_task;
use async_channel::Sender;
use async_net::{TcpListener, TcpStream};
use bevy::platform::collections::HashSet;
use bevy::{ecs::bail, prelude::*, tasks::IoTaskPool};
use bytes::Bytes;
use futures::{AsyncReadExt, AsyncWriteExt, FutureExt, StreamExt};
use futures_lite::future;

use crate::generated::{self, JawRead, JawWrite, OOBAssetID, OOBReply, OOBSessionToken};

use crate::utility::connection::{ConnectionLimiter, ConnectionPermit, Transport, TransportStatus};

const DEFAULT_CONNECTION_LIMIT: usize = 50;

type ShutdownToken = async_channel::Receiver<()>;

#[derive(Default)]
pub(crate) struct OOBAssetPlugin {
    transports: Vec<Transport>,
}

impl OOBAssetPlugin {
    /// Adds TCP using `address`, or `0.0.0.0:0` when it is `None`.
    pub fn add_tcp(self, address: Option<String>) -> Self {
        self.add_tcp_with_limit(address, DEFAULT_CONNECTION_LIMIT)
    }

    /// Adds TCP with an explicit active-client limit.
    ///
    /// A limit of zero rejects every connection after accepting the socket.
    pub fn add_tcp_with_limit(mut self, address: Option<String>, connection_limit: usize) -> Self {
        self.transports.push(Transport::Tcp {
            address: address.unwrap_or_else(|| "0.0.0.0:0".to_string()),
            connection_limit,
        });
        self
    }

    /// Adds WebSockets using `address`, or `0.0.0.0:0` when it is `None`.
    pub fn add_websocket(self, address: Option<String>) -> Self {
        self.add_websocket_with_limit(address, DEFAULT_CONNECTION_LIMIT)
    }

    /// Adds WebSockets with an explicit active-client limit.
    pub fn add_websocket_with_limit(
        mut self,
        address: Option<String>,
        connection_limit: usize,
    ) -> Self {
        self.transports.push(Transport::Websockets {
            address: address.unwrap_or_else(|| "0.0.0.0:0".to_string()),
            connection_limit,
        });
        self
    }

    /// Enables TCP, WebSockets, and Unix sockets where supported.
    pub fn default_all() -> Self {
        Self::default().add_tcp(None).add_websocket(None)
    }
}

impl Plugin for OOBAssetPlugin {
    fn build(&self, app: &mut App) {
        let token = generate_token();
        let (sender, receiver) = async_channel::bounded(1);

        let map = std::sync::Arc::new(dashmap::DashMap::default());
        let map = OOBAssetMap { token, map };

        app.insert_resource(OOBAssetResource {
            token,
            map: map.clone(),
            shutdown: sender,
        });

        app.add_systems(Update, update_avail);

        let transports = self.transports.clone();

        let (status_sender, status_receiver) = async_channel::bounded(10);

        launch_all(transports, receiver, map, status_sender);
    }
}

/// Create the authentication token for clients for this session
pub(crate) fn generate_token() -> OOBSessionToken {
    let binding = uuid::Uuid::new_v4();
    let a = binding.as_bytes();
    let binding = uuid::Uuid::new_v4();
    let b = binding.as_bytes();

    // ugh
    let combined_array: [u8; 32] =
        std::array::from_fn(|i| if i < a.len() { a[i] } else { b[i - a.len()] });

    OOBSessionToken(combined_array)
}

/// A map of OOB assets to content
#[derive(Clone)]
struct OOBAssetMap {
    token: OOBSessionToken,
    map: std::sync::Arc<dashmap::DashMap<u64, bytes::Bytes>>,
}

/// Contains the OOB assets for Bevy
#[derive(Resource)]
pub(crate) struct OOBAssetResource {
    pub(crate) token: OOBSessionToken,
    map: OOBAssetMap,
    shutdown: async_channel::Sender<()>,
}

impl Drop for OOBAssetResource {
    fn drop(&mut self) {
        self.shutdown.close();
    }
}

/// Controller resource for OOB assets
#[derive(Resource)]
pub(crate) struct OOBAssetAvailableTransports {
    pub(crate) transports: HashSet<Transport>,
    status_queue: async_channel::Receiver<TransportStatus>,
}

fn update_avail(mut transports: ResMut<OOBAssetAvailableTransports>) {
    while let Ok(status) = transports.status_queue.try_recv() {
        match status {
            TransportStatus::Started(_transport) => {
                //pass
            }
            TransportStatus::Available(transport) => {
                transports.transports.insert(transport);
            }
            TransportStatus::Closed(transport) => {
                transports.transports.remove(&transport);
            }
        }
    }
}

enum RaceEvent<T> {
    Accepted(T),
    Shutdown,
}
// MARK: Global

fn launch_all(
    transports: Vec<Transport>,
    shutdown: ShutdownToken,
    map: OOBAssetMap,
    status: Sender<TransportStatus>,
) -> Result<()> {
    for transport in transports {
        let shutdown = shutdown.clone();
        let map = map.clone();
        let status = status.clone();

        match transport {
            Transport::Tcp {
                address,
                connection_limit,
            } => IoTaskPool::get()
                .spawn(async move {
                    log_task(tcp_launch(address, connection_limit, shutdown, map, status).await);
                })
                .detach(),
            Transport::Websockets {
                address,
                connection_limit,
            } => IoTaskPool::get()
                .spawn(async move {
                    log_task(
                        websocket_launch(address, connection_limit, shutdown, map, status).await,
                    );
                })
                .detach(),

            x => {
                warn!("Transport type {x:?} is not supported for OOB")
            }
        }
    }
    Ok(())
}

// MARK: TCP

async fn tcp_launch(
    address: String,
    connection_limit: usize,
    shutdown: ShutdownToken,
    map: OOBAssetMap,
    status: Sender<TransportStatus>,
) -> Result<()> {
    bevy::log::info!("Starting TCP OOB at {address}");

    status
        .send(TransportStatus::Started(Transport::Tcp {
            address: address.clone(),
            connection_limit,
        }))
        .await?;

    let listener = TcpListener::bind(address.clone())
        .await
        .with_context(|| format!("binding listener to address: {address}"))?;

    let limiter = ConnectionLimiter::new(connection_limit);

    status
        .send(TransportStatus::Available(Transport::Tcp {
            address: address.clone(),
            connection_limit,
        }))
        .await?;

    loop {
        let accept_future = listener.accept().map(RaceEvent::Accepted);
        let shutdown_future = shutdown.recv().map(|_| RaceEvent::Shutdown);

        let (incoming_socket, _) = match future::race(accept_future, shutdown_future).await {
            RaceEvent::Accepted(result) => result.context("accepting incoming connections")?,
            RaceEvent::Shutdown => break,
        };

        let Some(permit) = limiter.try_acquire() else {
            bevy::log::warn!("TCP connection limit reached; rejecting client");
            continue;
        };

        let shutdown = shutdown.clone();
        let map = map.clone();

        IoTaskPool::get()
            .spawn(async {
                log_task(
                    tcp_client_service(incoming_socket, shutdown, map, permit)
                        .await
                        .context("tcp OOB asset service task"),
                )
            })
            .detach();
    }

    Ok(())
}

async fn tcp_client_service(
    mut socket: TcpStream,
    shutdown: ShutdownToken,
    map: OOBAssetMap,
    _permit: ConnectionPermit,
) -> Result<()> {
    loop {
        let accept_future = read_inner_prefixed(&mut socket, 1024).map(RaceEvent::Accepted);
        let shutdown_future = shutdown.recv().map(|_| RaceEvent::Shutdown);

        let request = match future::race(accept_future, shutdown_future).await {
            RaceEvent::Accepted(result) => result.context("reading request")?,
            RaceEvent::Shutdown => break,
        };

        let Some(request) = request else {
            break;
        };

        let (bytes, oobreply) = handle_request(request, &map).await?;

        let prefix: u32 = oobreply.len().try_into()?;

        socket.write_all(&prefix.to_le_bytes()).await?;

        if let Some(bytes) = bytes {
            let prefix: u64 = bytes.len().try_into()?;

            socket.write_all(&prefix.to_le_bytes()).await?;
            socket.write_all(&bytes).await?;
        }
    }

    Ok(())
}

// MARK: Websocket

async fn websocket_launch(
    address: String,
    connection_limit: usize,
    shutdown: ShutdownToken,
    map: OOBAssetMap,
    status: Sender<TransportStatus>,
) -> Result<()> {
    bevy::log::info!("Starting Websocket OOB at {address}");
    let listener = TcpListener::bind(address.clone())
        .await
        .with_context(|| format!("binding listener to address: {address}"))?;

    let limiter = ConnectionLimiter::new(connection_limit);

    loop {
        let accept_future = listener.accept().map(RaceEvent::Accepted);
        let shutdown_future = shutdown.recv().map(|_| RaceEvent::Shutdown);

        let (incoming_socket, _) = match future::race(accept_future, shutdown_future).await {
            RaceEvent::Accepted(result) => result.context("accepting incoming connections")?,
            RaceEvent::Shutdown => break,
        };

        let (outgoing, incoming) = async_tungstenite::accept_async(incoming_socket)
            .await?
            .split();

        let Some(permit) = limiter.try_acquire() else {
            bevy::log::warn!("websocket connection limit reached; rejecting client");
            continue;
        };

        let shutdown = shutdown.clone();
        let map = map.clone();

        IoTaskPool::get()
            .spawn(async {
                log_task(
                    websocket_client_service(incoming, outgoing, shutdown, map, permit)
                        .await
                        .context("websocket OOB asset service task"),
                )
            })
            .detach();
    }

    Ok(())
}

async fn websocket_client_service(
    mut incoming: async_tungstenite::WebSocketReceiver<TcpStream>,
    mut outgoing: async_tungstenite::WebSocketSender<TcpStream>,
    shutdown: ShutdownToken,
    map: OOBAssetMap,
    _permit: ConnectionPermit,
) -> Result<()> {
    loop {
        let accept_future = read_inner(&mut incoming, &mut outgoing).map(RaceEvent::Accepted);
        let shutdown_future = shutdown.recv().map(|_| RaceEvent::Shutdown);

        let request = match future::race(accept_future, shutdown_future).await {
            RaceEvent::Accepted(result) => result.context("reading request")?,
            RaceEvent::Shutdown => break,
        };

        let Some(request) = request else {
            break;
        };

        let (bytes, oobreply) = handle_request(request, &map).await?;

        outgoing
            .send(tungstenite::Message::Binary(oobreply))
            .await?;

        if let Some(bytes) = bytes {
            outgoing.send(tungstenite::Message::Binary(bytes)).await?;
        }
    }

    Ok(())
}

async fn read_inner(
    source: &mut async_tungstenite::WebSocketReceiver<TcpStream>,
    outgoing: &mut async_tungstenite::WebSocketSender<TcpStream>,
) -> Result<Option<Bytes>> {
    loop {
        let Some(message) = source.next().await else {
            bail!("no message");
        };

        let msg = match message {
            Ok(msg) => msg,
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                bail!("connection closed");
            }
            Err(error) => return Err(error.into()),
        };

        match msg {
            tungstenite::Message::Binary(bytes) => return Ok(Some(bytes)),

            tungstenite::Message::Text(_utf8_bytes) => {
                bail!("this channel does not accept text");
            }

            tungstenite::Message::Ping(_bytes) => {
                // issue pong to flush.
                outgoing
                    .send(tungstenite::Message::Ping(Bytes::new()))
                    .await;
            }
            tungstenite::Message::Pong(_bytes) => {
                // do nothing
            }
            tungstenite::Message::Close(_close_frame) => {
                bail!("connection closed")
            }
            tungstenite::Message::Frame(_frame) => {
                // do nothing
            }
        }
    }
}

async fn read_inner_prefixed(source: &mut TcpStream, limit: usize) -> Result<Option<Bytes>> {
    let mut count_bytes = [0_u8; std::mem::size_of::<u32>()];

    source
        .read_exact(&mut count_bytes)
        .await
        .context("reading prefix")?;

    let next_byte_count = u32::from_le_bytes(count_bytes);

    if next_byte_count as usize > limit {
        return Err(BevyError::error("message exceeds maximum size"));
    }

    let mut next = bytes::BytesMut::zeroed(next_byte_count as usize);

    source
        .read_exact(&mut next)
        .await
        .context("reading content")?;

    Ok(Some(next.freeze()))
}

async fn handle_request(request: Bytes, map: &OOBAssetMap) -> Result<(Option<Bytes>, Bytes)> {
    let mut request = std::io::Cursor::new(request);

    let request = generated::OOBRequest::jaw_read(&mut request)?;

    #[allow(irrefutable_let_patterns)]
    if let generated::OOBRequest::OOBRequestContent_0(request_content) = request {
        if request_content.token != map.token {
            bail!("token does not match, rejecting");
        }

        let asset_id = request_content.asset_id;

        let maybe_bytes = fetch_content(asset_id, map).await;
        let reply = if maybe_bytes.is_some() {
            make_success(asset_id)
        } else {
            make_failure(asset_id, "requested asset does not exist")
        };

        let mut reply_bytes = vec![];

        reply.jaw_write(&mut reply_bytes)?;

        Ok((maybe_bytes, reply_bytes.into()))
    } else {
        bail!("unknown request");
    }
}

#[inline]
async fn fetch_content(asset_id: generated::OOBAssetID, map: &OOBAssetMap) -> Option<Bytes> {
    let id = asset_id.id;

    map.map.get(&id).map(|x| x.clone())
}

fn make_success(asset_id: generated::OOBAssetID) -> generated::OOBReply {
    generated::OOBReply::OOBReplySuccess_0(generated::OOBReplySuccess {
        header: generated::OOBReplyHeader { asset_id },
    })
}

fn make_failure(asset_id: generated::OOBAssetID, reason: &str) -> generated::OOBReply {
    generated::OOBReply::OOBReplyFailure_1(generated::OOBReplyFailure {
        asset_id,
        reason: generated::OOBString(reason.as_bytes().iter().map(|x| *x).collect()),
    })
}
