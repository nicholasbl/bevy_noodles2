//! TCP and WebSocket client transports for an upstream NOODLES2 authority.

use std::io::Cursor;

use async_net::TcpStream;
use bevy::{
    ecs::{error::ContextExt, schedule::IntoScheduleConfigs},
    prelude::{App, DetectChanges, Res, ResMut, Resource},
    tasks::IoTaskPool,
};
use bytes::{Bytes, BytesMut};
use futures::{AsyncReadExt, AsyncWriteExt, StreamExt};
use futures_lite::future;
use tungstenite::protocol::WebSocketConfig;

use crate::{
    extension::N2ExtensionRegistry,
    generated::{
        BufferAsset, BufferSource, ContentMessage, ExtensionID, InlineContent, Introduction,
        IntroductionFlagsUnpack, IntroductionHeader, JawRead, JawWrite, MainSequenceMessage,
        OOBAssetID, OOBAssetInfo, OOBEndpoint, OOBReply, OOBRequest, OOBRequestContent,
        PROTOCOL_VERSION, PreMessage, PreambleCaps, PreambleName,
    },
    upstream::{
        N2Inbound, N2InboundSet, N2UpstreamInbox, N2UpstreamOutbox, N2UpstreamPhase,
        N2UpstreamStatus,
    },
};

const MAX_MAIN_MESSAGE: usize = 1 << 28;
const QUEUE_CAPACITY: usize = 64;
const MAX_MESSAGES_PER_FRAME: usize = 256;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum N2UpstreamEndpoint {
    Tcp { address: String },
    WebSocket { url: String },
}

/// Runtime configuration for the application's optional upstream authority.
/// Mutating or replacing this resource disconnects the old session, clears its
/// mirrored scene, and connects to the new endpoint.
#[derive(Resource, Clone, Debug, Eq, PartialEq)]
pub struct N2UpstreamConnection {
    pub endpoint: Option<N2UpstreamEndpoint>,
    pub name: String,
}

impl Default for N2UpstreamConnection {
    fn default() -> Self {
        Self {
            endpoint: None,
            name: "bevy-noodles2".to_owned(),
        }
    }
}

impl N2UpstreamConnection {
    pub fn tcp(address: impl Into<String>) -> Self {
        Self {
            endpoint: Some(N2UpstreamEndpoint::Tcp {
                address: address.into(),
            }),
            ..Default::default()
        }
    }

    pub fn websocket(url: impl Into<String>) -> Self {
        Self {
            endpoint: Some(N2UpstreamEndpoint::WebSocket { url: url.into() }),
            ..Default::default()
        }
    }

    pub fn connect_tcp(&mut self, address: impl Into<String>) {
        self.endpoint = Some(N2UpstreamEndpoint::Tcp {
            address: address.into(),
        });
    }

    pub fn connect_websocket(&mut self, url: impl Into<String>) {
        self.endpoint = Some(N2UpstreamEndpoint::WebSocket { url: url.into() });
    }

    pub fn disconnect(&mut self) {
        self.endpoint = None;
    }
}

#[derive(Resource, Clone, Debug, Default, Eq, PartialEq)]
pub enum N2UpstreamConnectionStatus {
    Connecting,
    ReceivingInitialState,
    Live,
    #[default]
    Disconnected,
    Failed(String),
}

#[derive(Resource, Default)]
struct UpstreamTransportBridge {
    configured: bool,
    incoming: Option<async_channel::Receiver<TransportEvent>>,
    outgoing: Option<async_channel::Sender<Bytes>>,
}

enum TransportEvent {
    Ready { allocation_namespace: u32 },
    Packet(Bytes),
    Disconnected,
    Failed(String),
}

pub(crate) fn install(app: &mut App) {
    app.init_resource::<N2UpstreamConnection>()
        .init_resource::<UpstreamTransportBridge>()
        .init_resource::<N2UpstreamConnectionStatus>()
        .add_systems(
            N2Inbound,
            pump_upstream_transport.in_set(N2InboundSet::Transport),
        );
}

fn encode_introduction(name: &str, capabilities: &[u16]) -> std::io::Result<Bytes> {
    let message = PreMessage::Introduction(Introduction {
        header: IntroductionHeader {
            protocol_version: PROTOCOL_VERSION,
            flags: IntroductionFlagsUnpack {
                authority_request: 0,
            }
            .into(),
            name: PreambleName(name.as_bytes().to_vec()),
            capabilities: PreambleCaps(
                capabilities
                    .iter()
                    .map(|id| ExtensionID { id: *id })
                    .collect(),
            ),
        },
    });
    let mut bytes = Vec::new();
    message.jaw_write(&mut bytes)?;
    Ok(bytes.into())
}

struct ValidatedReply {
    large_assets: OOBAssetInfo,
    allocation_namespace: u32,
}

fn validate_reply(bytes: &[u8]) -> bevy::ecs::error::Result<ValidatedReply> {
    let mut cursor = Cursor::new(bytes);
    let reply = PreMessage::jaw_read(&mut cursor)?;
    if cursor.position() != bytes.len() as u64 {
        return Err("trailing bytes in upstream introduction reply".into());
    }
    let PreMessage::IntroductionReply(reply) = reply else {
        return Err("upstream did not return an introduction reply".into());
    };
    if reply.header.protocol_version != PROTOCOL_VERSION {
        return Err("upstream protocol version does not match".into());
    }
    if reply.header.flags.authority_request() != 0 {
        return Err("upstream introduction reply requests the wrong direction".into());
    }
    if reply.allocation_namespace == 0 {
        return Err("upstream assigned namespace zero to a downstream".into());
    }
    Ok(ValidatedReply {
        large_assets: reply.large_assets,
        allocation_namespace: reply.allocation_namespace,
    })
}

fn pump_upstream_transport(
    connection_config: Res<N2UpstreamConnection>,
    extensions: Res<N2ExtensionRegistry>,
    mut bridge: ResMut<UpstreamTransportBridge>,
    mut inbox: ResMut<N2UpstreamInbox>,
    mut outbox: ResMut<N2UpstreamOutbox>,
    mut connection: ResMut<N2UpstreamConnectionStatus>,
    upstream: Res<N2UpstreamStatus>,
) {
    if connection_config.is_changed() {
        let first_disconnected_configuration =
            !bridge.configured && connection_config.endpoint.is_none();
        bridge.configured = true;
        if first_disconnected_configuration {
            return;
        }
        // Dropping both channels cancels the old task even when it is blocked
        // in one side of the main-channel race.
        bridge.incoming = None;
        bridge.outgoing = None;
        inbox.disconnect();
        outbox.clear();

        if let Some(endpoint) = connection_config.endpoint.clone() {
            let capabilities: Vec<u16> = extensions.extensions().collect();
            let introduction = match encode_introduction(&connection_config.name, &capabilities) {
                Ok(introduction) => introduction,
                Err(error) => {
                    *connection = N2UpstreamConnectionStatus::Failed(error.to_string());
                    return;
                }
            };
            let (event_tx, event_rx) = async_channel::bounded(QUEUE_CAPACITY);
            let (outgoing_tx, outgoing_rx) = async_channel::bounded(QUEUE_CAPACITY);
            let task_endpoint = endpoint.clone();
            IoTaskPool::get()
                .spawn(async move {
                    let result = match task_endpoint.clone() {
                        N2UpstreamEndpoint::Tcp { address } => {
                            run_tcp(
                                address,
                                task_endpoint,
                                introduction,
                                outgoing_rx,
                                event_tx.clone(),
                            )
                            .await
                        }
                        N2UpstreamEndpoint::WebSocket { url } => {
                            run_websocket(
                                url,
                                task_endpoint,
                                introduction,
                                outgoing_rx,
                                event_tx.clone(),
                            )
                            .await
                        }
                    };
                    match result {
                        Ok(()) => {
                            let _ = event_tx.send(TransportEvent::Disconnected).await;
                        }
                        Err(error) => {
                            let _ = event_tx
                                .send(TransportEvent::Failed(error.to_string()))
                                .await;
                        }
                    }
                })
                .detach();
            bridge.incoming = Some(event_rx);
            bridge.outgoing = Some(outgoing_tx);
            *connection = N2UpstreamConnectionStatus::Connecting;
        } else {
            *connection = N2UpstreamConnectionStatus::Disconnected;
        }
    }

    let Some(incoming) = bridge.incoming.as_ref() else {
        return;
    };
    for _ in 0..MAX_MESSAGES_PER_FRAME {
        let Ok(event) = incoming.try_recv() else {
            break;
        };
        match event {
            TransportEvent::Ready {
                allocation_namespace,
            } => {
                inbox.begin_initial_state_with_namespace(allocation_namespace);
                *connection = N2UpstreamConnectionStatus::ReceivingInitialState;
            }
            TransportEvent::Packet(packet) => inbox.push(packet),
            TransportEvent::Disconnected => {
                inbox.disconnect();
                *connection = N2UpstreamConnectionStatus::Disconnected;
            }
            TransportEvent::Failed(error) => {
                inbox.disconnect();
                *connection = N2UpstreamConnectionStatus::Failed(error);
            }
        }
    }
    if upstream.phase == N2UpstreamPhase::Live
        && matches!(
            *connection,
            N2UpstreamConnectionStatus::ReceivingInitialState
        )
    {
        *connection = N2UpstreamConnectionStatus::Live;
    }

    let Some(outgoing) = bridge.outgoing.as_ref() else {
        return;
    };
    for _ in 0..MAX_MESSAGES_PER_FRAME {
        let Some(message) = outbox.pop() else {
            break;
        };
        match outgoing.try_send(message) {
            Ok(()) => {}
            Err(async_channel::TrySendError::Full(message)) => {
                outbox.push_front(message);
                break;
            }
            Err(async_channel::TrySendError::Closed(_)) => {
                *connection = N2UpstreamConnectionStatus::Disconnected;
                break;
            }
        }
    }
}

async fn run_tcp(
    address: String,
    endpoint: N2UpstreamEndpoint,
    introduction: Bytes,
    outgoing: async_channel::Receiver<Bytes>,
    events: async_channel::Sender<TransportEvent>,
) -> bevy::ecs::error::Result<()> {
    let mut stream = TcpStream::connect(&address)
        .await
        .with_context(|| format!("connecting to upstream TCP address {address}"))?;
    write_tcp_frame(&mut stream, &introduction).await?;
    let reply = read_tcp_frame(&mut stream)
        .await?
        .context("upstream closed before introduction reply")?;
    let reply = validate_reply(&reply)?;
    let oob = OobFetchContext::new(endpoint, reply.large_assets)?;
    events
        .send(TransportEvent::Ready {
            allocation_namespace: reply.allocation_namespace,
        })
        .await?;

    let mut reader = stream.clone();
    let reader_events = events.clone();
    let read_loop = async move {
        while let Some(packet) = read_tcp_frame(&mut reader).await? {
            let packet = resolve_buffer_sources(packet, oob.as_ref()).await?;
            reader_events.send(TransportEvent::Packet(packet)).await?;
        }
        Ok::<(), bevy::ecs::error::BevyError>(())
    };
    let write_loop = async move {
        while let Ok(packet) = outgoing.recv().await {
            write_tcp_frame(&mut stream, &packet).await?;
        }
        Ok::<(), bevy::ecs::error::BevyError>(())
    };
    future::race(read_loop, write_loop).await
}

async fn read_tcp_frame(stream: &mut TcpStream) -> bevy::ecs::error::Result<Option<Bytes>> {
    let mut prefix = [0u8; 4];
    if stream.read(&mut prefix[..1]).await? == 0 {
        return Ok(None);
    }
    stream.read_exact(&mut prefix[1..]).await?;
    let len = u32::from_le_bytes(prefix) as usize;
    if len > MAX_MAIN_MESSAGE {
        return Err("upstream TCP message exceeds the size limit".into());
    }
    let mut bytes = BytesMut::zeroed(len);
    stream.read_exact(&mut bytes).await?;
    Ok(Some(bytes.freeze()))
}

async fn write_tcp_frame(stream: &mut TcpStream, bytes: &[u8]) -> bevy::ecs::error::Result<()> {
    if bytes.len() > MAX_MAIN_MESSAGE {
        return Err("upstream TCP message exceeds the size limit".into());
    }
    let len = u32::try_from(bytes.len()).context("encoding upstream TCP message length")?;
    stream.write_all(&len.to_le_bytes()).await?;
    stream.write_all(bytes).await?;
    Ok(())
}

async fn run_websocket(
    url: String,
    endpoint: N2UpstreamEndpoint,
    introduction: Bytes,
    outgoing: async_channel::Receiver<Bytes>,
    events: async_channel::Sender<TransportEvent>,
) -> bevy::ecs::error::Result<()> {
    let config = WebSocketConfig::default().max_message_size(Some(MAX_MAIN_MESSAGE));
    let (socket, _) = async_tungstenite::smol::connect_async_with_config(&url, Some(config))
        .await
        .with_context(|| format!("connecting to upstream WebSocket URL {url}"))?;
    let (mut sender, mut receiver) = socket.split();
    sender
        .send(tungstenite::Message::Binary(introduction))
        .await?;
    let reply = loop {
        let message = receiver
            .next()
            .await
            .context("upstream closed before introduction reply")??;
        match message {
            tungstenite::Message::Binary(bytes) => break bytes,
            tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_) => continue,
            _ => return Err("invalid WebSocket message before introduction reply".into()),
        }
    };
    let reply = validate_reply(&reply)?;
    let oob = OobFetchContext::new(endpoint, reply.large_assets)?;
    events
        .send(TransportEvent::Ready {
            allocation_namespace: reply.allocation_namespace,
        })
        .await?;

    let reader_events = events.clone();
    let read_loop = async move {
        while let Some(message) = receiver.next().await {
            match message? {
                tungstenite::Message::Binary(bytes) => {
                    if bytes.len() > MAX_MAIN_MESSAGE {
                        return Err("upstream WebSocket message exceeds the size limit".into());
                    }
                    let bytes = resolve_buffer_sources(bytes, oob.as_ref()).await?;
                    reader_events.send(TransportEvent::Packet(bytes)).await?;
                }
                tungstenite::Message::Close(_) => break,
                tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_) => {}
                tungstenite::Message::Text(_) | tungstenite::Message::Frame(_) => {
                    return Err("unsupported upstream WebSocket message".into());
                }
            }
        }
        Ok::<(), bevy::ecs::error::BevyError>(())
    };
    let write_loop = async move {
        while let Ok(packet) = outgoing.recv().await {
            sender.send(tungstenite::Message::Binary(packet)).await?;
        }
        sender.close(None).await?;
        Ok::<(), bevy::ecs::error::BevyError>(())
    };
    future::race(read_loop, write_loop).await
}

#[derive(Clone)]
struct OobFetchContext {
    host: Option<String>,
    websocket_scheme: &'static str,
    endpoints: Vec<OOBEndpoint>,
    token: crate::generated::OOBSessionToken,
}

impl OobFetchContext {
    fn new(main: N2UpstreamEndpoint, info: OOBAssetInfo) -> bevy::ecs::error::Result<Option<Self>> {
        let OOBAssetInfo::Channels(channels) = info else {
            return Ok(None);
        };
        if channels.endpoints.0.is_empty() {
            return Err("upstream advertised an empty OOB endpoint list".into());
        }
        let (host, websocket_scheme) = match main {
            N2UpstreamEndpoint::Tcp { address } => {
                let parsed = url::Url::parse(&format!("tcp://{address}"))
                    .context("parsing the upstream TCP address for OOB")?;
                (parsed.host_str().map(str::to_owned), "ws")
            }
            N2UpstreamEndpoint::WebSocket { url } => {
                let parsed =
                    url::Url::parse(&url).context("parsing the upstream WebSocket URL for OOB")?;
                let scheme = if parsed.scheme() == "wss" {
                    "wss"
                } else {
                    "ws"
                };
                (parsed.host_str().map(str::to_owned), scheme)
            }
        };
        Ok(Some(Self {
            host,
            websocket_scheme,
            endpoints: channels.endpoints.0,
            token: channels.token,
        }))
    }

    async fn fetch(&self, id: OOBAssetID) -> bevy::ecs::error::Result<Bytes> {
        let mut last_error = None;
        for endpoint in &self.endpoints {
            let result = match endpoint {
                OOBEndpoint::WebSocket(endpoint) => self.fetch_websocket(endpoint, id).await,
                OOBEndpoint::TCP(endpoint) => self.fetch_tcp(endpoint.port, id).await,
                OOBEndpoint::UnixStream(endpoint) => self.fetch_unix(&endpoint.path.0, id).await,
            };
            match result {
                Ok(bytes) => return Ok(bytes),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| "no usable upstream OOB endpoint".into()))
    }

    fn request(&self, id: OOBAssetID) -> bevy::ecs::error::Result<Bytes> {
        let request = OOBRequest::Request(OOBRequestContent {
            token: self.token.clone(),
            asset_id: id,
        });
        let mut bytes = Vec::new();
        request.jaw_write(&mut bytes)?;
        Ok(bytes.into())
    }

    async fn fetch_tcp(&self, port: u16, id: OOBAssetID) -> bevy::ecs::error::Result<Bytes> {
        let host = self
            .host
            .as_deref()
            .context("TCP OOB endpoint has no applicable network host")?;
        let address = host_port(host, port);
        let mut stream = TcpStream::connect(&address)
            .await
            .with_context(|| format!("connecting to TCP OOB endpoint {address}"))?;
        fetch_stream_payload(&mut stream, &self.request(id)?, id).await
    }

    async fn fetch_websocket(
        &self,
        endpoint: &crate::generated::OOBWebSocketEndpoint,
        id: OOBAssetID,
    ) -> bevy::ecs::error::Result<Bytes> {
        let host = self
            .host
            .as_deref()
            .context("WebSocket OOB endpoint has no applicable network host")?;
        let path = str::from_utf8(&endpoint.path.0).context("OOB WebSocket path is not UTF-8")?;
        if endpoint.port == 0 || !path.starts_with('/') {
            return Err("invalid upstream OOB WebSocket endpoint".into());
        }
        let mut url = url::Url::parse(&format!(
            "{}://{}",
            self.websocket_scheme,
            host_port(host, endpoint.port)
        ))?;
        url.set_path(path);
        let (mut socket, _) = async_tungstenite::smol::connect_async(url.as_str()).await?;
        socket
            .send(tungstenite::Message::Binary(self.request(id)?))
            .await?;
        let reply = next_oob_binary(&mut socket).await?;
        validate_oob_reply(&reply, id)?;
        let payload = next_oob_binary(&mut socket).await?;
        if payload.len() > MAX_MAIN_MESSAGE {
            return Err("upstream OOB payload exceeds the size limit".into());
        }
        Ok(payload)
    }

    #[cfg(unix)]
    async fn fetch_unix(&self, path: &[u8], id: OOBAssetID) -> bevy::ecs::error::Result<Bytes> {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf};

        if path.is_empty() || path.contains(&0) {
            return Err("invalid upstream OOB Unix path".into());
        }
        let path = PathBuf::from(OsString::from_vec(path.to_vec()));
        if !path.is_absolute() {
            return Err("upstream OOB Unix path is not absolute".into());
        }
        let mut stream = async_net::unix::UnixStream::connect(path).await?;
        fetch_stream_payload(&mut stream, &self.request(id)?, id).await
    }

    #[cfg(not(unix))]
    async fn fetch_unix(&self, _path: &[u8], _id: OOBAssetID) -> bevy::ecs::error::Result<Bytes> {
        Err("Unix OOB endpoints are unavailable on this platform".into())
    }
}

fn host_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

async fn fetch_stream_payload<S>(
    stream: &mut S,
    request: &[u8],
    id: OOBAssetID,
) -> bevy::ecs::error::Result<Bytes>
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin,
{
    write_stream_record(stream, request).await?;
    let reply = read_stream_record(stream)
        .await?
        .context("OOB endpoint closed before its reply")?;
    validate_oob_reply(&reply, id)?;
    let mut prefix = [0; 8];
    stream.read_exact(&mut prefix).await?;
    let len = usize::try_from(u64::from_le_bytes(prefix)).context("converting OOB payload size")?;
    if len > MAX_MAIN_MESSAGE {
        return Err("upstream OOB payload exceeds the size limit".into());
    }
    let mut payload = BytesMut::zeroed(len);
    stream.read_exact(&mut payload).await?;
    Ok(payload.freeze())
}

async fn write_stream_record<S: futures::AsyncWrite + Unpin>(
    stream: &mut S,
    bytes: &[u8],
) -> bevy::ecs::error::Result<()> {
    let len = u32::try_from(bytes.len()).context("encoding OOB control length")?;
    stream.write_all(&len.to_le_bytes()).await?;
    stream.write_all(bytes).await?;
    Ok(())
}

async fn read_stream_record<S: futures::AsyncRead + Unpin>(
    stream: &mut S,
) -> bevy::ecs::error::Result<Option<Bytes>> {
    let mut prefix = [0; 4];
    if stream.read(&mut prefix[..1]).await? == 0 {
        return Ok(None);
    }
    stream.read_exact(&mut prefix[1..]).await?;
    let len = u32::from_le_bytes(prefix) as usize;
    if len > MAX_MAIN_MESSAGE {
        return Err("upstream OOB control message exceeds the size limit".into());
    }
    let mut bytes = BytesMut::zeroed(len);
    stream.read_exact(&mut bytes).await?;
    Ok(Some(bytes.freeze()))
}

async fn next_oob_binary<S>(
    socket: &mut async_tungstenite::WebSocketStream<S>,
) -> bevy::ecs::error::Result<Bytes>
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin,
{
    loop {
        match socket.next().await.context("OOB WebSocket closed")?? {
            tungstenite::Message::Binary(bytes) => return Ok(bytes),
            tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_) => {}
            _ => return Err("invalid upstream OOB WebSocket message".into()),
        }
    }
}

fn validate_oob_reply(bytes: &[u8], requested: OOBAssetID) -> bevy::ecs::error::Result<()> {
    let mut reader = Cursor::new(bytes);
    let reply = OOBReply::jaw_read(&mut reader)?;
    if reader.position() != bytes.len() as u64 {
        return Err("trailing bytes in upstream OOB reply".into());
    }
    match reply {
        OOBReply::Success(success) if success.header.asset_id == requested => Ok(()),
        OOBReply::Success(_) => Err("upstream OOB reply used the wrong asset ID".into()),
        OOBReply::Failure(failure) => {
            let failed_id = failure.asset_id.id;
            Err(format!(
                "upstream rejected OOB asset {failed_id}: {}",
                String::from_utf8_lossy(&failure.reason.0)
            )
            .into())
        }
    }
}

async fn resolve_buffer_sources(
    packet: Bytes,
    oob: Option<&OobFetchContext>,
) -> bevy::ecs::error::Result<Bytes> {
    let mut reader = Cursor::new(packet.as_ref());
    let mut message = MainSequenceMessage::jaw_read(&mut reader)?;
    if reader.position() != packet.len() as u64 {
        return Err("trailing bytes in upstream main-sequence message".into());
    }
    let MainSequenceMessage::Transaction(transaction) = &mut message else {
        return Ok(packet);
    };
    let mut changed = false;
    for content in &mut transaction.content.0 {
        let ContentMessage::ModifyAsset(modify) = content else {
            continue;
        };
        if modify.an_asset.asset_type.extension.id != crate::generated::EXTENSION_CORE
            || modify.an_asset.asset_type.identifier != 0
        {
            continue;
        }
        let mut asset_reader = Cursor::new(modify.content.0.as_slice());
        let mut buffer = BufferAsset::jaw_read(&mut asset_reader)?;
        if asset_reader.position() != modify.content.0.len() as u64 {
            return Err("trailing bytes in upstream buffer asset".into());
        }
        if let BufferSource::OOB(id) = buffer.source {
            let fetcher = oob.context("upstream used OOB buffer without advertising a channel")?;
            let payload = fetcher.fetch(id).await?;
            buffer.source = BufferSource::Inline(InlineContent(payload.to_vec()));
            let mut encoded = Vec::new();
            buffer.jaw_write(&mut encoded)?;
            modify.content.0 = encoded;
            changed = true;
        }
    }
    if !changed {
        return Ok(packet);
    }
    let mut encoded = Vec::new();
    message.jaw_write(&mut encoded)?;
    Ok(encoded.into())
}

#[cfg(test)]
mod tests {
    use crate::generated::{
        AnAsset, AssetID, AssetTypeID, Content, ContentArray, ContentModifyAsset,
        InitialStateComplete, IntroductionFlagsUnpack, IntroductionHeader, IntroductionReply,
        OOBAssetChannels, OOBEndpoints, OOBReplyHeader, OOBReplySuccess, OOBSessionToken,
        OOBTCPEndpoint, PreambleCaps, PreambleName, Transaction,
    };
    use async_net::TcpListener;

    use super::*;

    fn reply() -> Bytes {
        let message = PreMessage::IntroductionReply(IntroductionReply {
            header: IntroductionHeader {
                protocol_version: PROTOCOL_VERSION,
                flags: IntroductionFlagsUnpack {
                    authority_request: 0,
                }
                .into(),
                name: PreambleName(b"upstream".to_vec()),
                capabilities: PreambleCaps(Vec::new()),
            },
            large_assets: OOBAssetInfo::Unavailable,
            allocation_namespace: 7,
        });
        let mut bytes = Vec::new();
        message.jaw_write(&mut bytes).unwrap();
        bytes.into()
    }

    fn main_packet() -> Bytes {
        let mut bytes = Vec::new();
        MainSequenceMessage::InitialStateComplete(InitialStateComplete {
            scene_generation: 0,
        })
        .jaw_write(&mut bytes)
        .unwrap();
        bytes.into()
    }

    #[test]
    fn tcp_client_performs_preamble_and_forwards_packets() {
        future::block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap().to_string();
            let (outgoing_tx, outgoing_rx) = async_channel::bounded(4);
            let (event_tx, event_rx) = async_channel::bounded(4);
            let introduction = encode_introduction("client", &[]).unwrap();
            outgoing_tx
                .try_send(Bytes::from_static(b"proposal"))
                .unwrap();

            let server = async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let introduction = read_tcp_frame(&mut stream).await.unwrap().unwrap();
                assert!(matches!(
                    PreMessage::jaw_read(&mut Cursor::new(introduction)).unwrap(),
                    PreMessage::Introduction(_)
                ));
                write_tcp_frame(&mut stream, &reply()).await.unwrap();
                write_tcp_frame(&mut stream, &main_packet()).await.unwrap();
                assert_eq!(
                    read_tcp_frame(&mut stream).await.unwrap().unwrap(),
                    Bytes::from_static(b"proposal")
                );
                drop(stream);
            };
            let endpoint = N2UpstreamEndpoint::Tcp {
                address: address.clone(),
            };
            let client = run_tcp(address, endpoint, introduction, outgoing_rx, event_tx);
            let (_, result) = future::zip(server, client).await;
            result.unwrap();
            drop(outgoing_tx);
            assert!(matches!(
                event_rx.recv().await.unwrap(),
                TransportEvent::Ready {
                    allocation_namespace: 7
                }
            ));
            assert!(matches!(
                event_rx.recv().await.unwrap(),
                TransportEvent::Packet(bytes) if bytes == main_packet()
            ));
        });
    }

    #[test]
    fn websocket_client_performs_preamble_and_forwards_packets() {
        future::block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let url = format!("ws://{address}/noodles");
            let (outgoing_tx, outgoing_rx) = async_channel::bounded(4);
            let (event_tx, event_rx) = async_channel::bounded(4);
            let introduction = encode_introduction("client", &[]).unwrap();
            outgoing_tx
                .try_send(Bytes::from_static(b"proposal"))
                .unwrap();

            let server = async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut socket = async_tungstenite::accept_async(stream).await.unwrap();
                assert!(matches!(
                    socket.next().await.unwrap().unwrap(),
                    tungstenite::Message::Binary(_)
                ));
                socket
                    .send(tungstenite::Message::Binary(reply()))
                    .await
                    .unwrap();
                socket
                    .send(tungstenite::Message::Binary(main_packet()))
                    .await
                    .unwrap();
                assert!(matches!(
                    socket.next().await.unwrap().unwrap(),
                    tungstenite::Message::Binary(bytes) if bytes == Bytes::from_static(b"proposal")
                ));
                socket.close(None).await.unwrap();
            };
            let endpoint = N2UpstreamEndpoint::WebSocket { url: url.clone() };
            let client = run_websocket(url, endpoint, introduction, outgoing_rx, event_tx);
            let (_, result) = future::zip(server, client).await;
            result.unwrap();
            drop(outgoing_tx);
            assert!(matches!(
                event_rx.recv().await.unwrap(),
                TransportEvent::Ready {
                    allocation_namespace: 7
                }
            ));
            assert!(matches!(
                event_rx.recv().await.unwrap(),
                TransportEvent::Packet(bytes) if bytes == main_packet()
            ));
        });
    }

    #[test]
    fn tcp_oob_buffer_is_fetched_before_the_transaction_is_forwarded() {
        future::block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let token = OOBSessionToken([7; 32]);
            let id = OOBAssetID { id: 41 };
            let fetcher = OobFetchContext::new(
                N2UpstreamEndpoint::Tcp {
                    address: "127.0.0.1:1".to_owned(),
                },
                OOBAssetInfo::Channels(OOBAssetChannels {
                    endpoints: OOBEndpoints(vec![OOBEndpoint::TCP(OOBTCPEndpoint { port })]),
                    token: token.clone(),
                }),
            )
            .unwrap()
            .unwrap();

            let mut encoded_buffer = Vec::new();
            BufferAsset {
                flags: Default::default(),
                source: BufferSource::OOB(id),
            }
            .jaw_write(&mut encoded_buffer)
            .unwrap();
            let message = MainSequenceMessage::Transaction(Transaction {
                scene_generation: 1,
                content: ContentArray(vec![ContentMessage::ModifyAsset(ContentModifyAsset {
                    an_asset: AnAsset {
                        asset_type: AssetTypeID {
                            extension: ExtensionID {
                                id: crate::generated::EXTENSION_CORE,
                            },
                            identifier: 0,
                        },
                        asset_id: AssetID { id: 9 },
                    },
                    content: Content(encoded_buffer),
                })]),
            });
            let mut packet = Vec::new();
            message.jaw_write(&mut packet).unwrap();

            let server = async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = read_stream_record(&mut stream).await.unwrap().unwrap();
                assert!(matches!(
                    OOBRequest::jaw_read(&mut Cursor::new(request)).unwrap(),
                    OOBRequest::Request(request)
                        if request.token == token && request.asset_id == id
                ));
                let mut reply = Vec::new();
                OOBReply::Success(OOBReplySuccess {
                    header: OOBReplyHeader { asset_id: id },
                })
                .jaw_write(&mut reply)
                .unwrap();
                write_stream_record(&mut stream, &reply).await.unwrap();
                stream.write_all(&3u64.to_le_bytes()).await.unwrap();
                stream.write_all(b"oob").await.unwrap();
            };
            let client = resolve_buffer_sources(packet.into(), Some(&fetcher));
            let (_, resolved) = future::zip(server, client).await;
            let resolved = resolved.unwrap();
            let decoded = MainSequenceMessage::jaw_read(&mut Cursor::new(resolved)).unwrap();
            let MainSequenceMessage::Transaction(transaction) = decoded else {
                panic!("expected transaction")
            };
            let ContentMessage::ModifyAsset(modify) = &transaction.content.0[0] else {
                panic!("expected buffer asset")
            };
            let buffer = BufferAsset::jaw_read(&mut Cursor::new(&modify.content.0)).unwrap();
            assert_eq!(
                buffer.source,
                BufferSource::Inline(InlineContent(b"oob".to_vec()))
            );
        });
    }

    #[test]
    fn upstream_connection_is_runtime_configuration() {
        let mut connection = N2UpstreamConnection::tcp("host:1");
        connection.name = "node".to_owned();
        assert!(matches!(
            connection.endpoint,
            Some(N2UpstreamEndpoint::Tcp { .. })
        ));
        connection.endpoint = Some(N2UpstreamEndpoint::WebSocket {
            url: "ws://host:2/n2".to_owned(),
        });
        connection.disconnect();
        assert_eq!(connection.endpoint, None);
    }
}
