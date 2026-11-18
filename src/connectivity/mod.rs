//! Asynchronous client connectivity for Noodles 2.
//!
//! Each accepted client is represented by a [`NetworkConnection`] component.
//! Transport tasks exchange complete binary messages with Bevy through bounded
//! per-client channels. [`NetworkBroadcast`] fans a message out to every live
//! connection; clients whose outbound queue is full are disconnected rather
//! than allowed to stall or lose messages for the remaining clients.
//!
//! Triggering [`NetworkShutdown`] is a one-way, fire-and-forget shutdown. It
//! stops all listeners, rejects pending registrations, and despawns existing
//! connection entities. Bevy's [`AppExit`] message triggers it automatically.

pub(crate) mod tcp;

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) mod unix;
pub(crate) mod wss;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::path::PathBuf;

use async_channel::{Sender, TryRecvError};
use bevy::{platform::collections::HashMap, prelude::*, tasks::IoTaskPool};
use bytes::Bytes;

use crate::{
    generated::JawWrite,
    utility::{connection::Transport, task::log_task},
};

/// Largest payload accepted by or emitted from a transport (256 MiB).
const MAX_MAIN_MESSAGE: usize = 2usize.pow(28);
/// Number of connection IDs reserved for each configured transport.
const ID_RESERVATION_SIZE: u64 = 2u64.pow(33);
/// Active-client limit used by the convenience transport builders.
const DEFAULT_CONNECTION_LIMIT: usize = 256;
/// Per-direction message capacity for each client connection.
const CLIENT_QUEUE_CAPACITY: usize = 10;
/// Capacity of the transport-to-ECS lifecycle queue.
const CONTROL_QUEUE_CAPACITY: usize = 100;
/// Maximum lifecycle messages applied during one Bevy update.
const MAX_CONTROL_MESSAGES_PER_UPDATE: usize = 100;

/// Installs and manages the configured network transports.
///
/// `default()` installs no listeners. Use the builder methods or
/// [`ConnectivityPlugin::default_all`] to choose transports explicitly.
#[derive(Default)]
pub struct ConnectivityPlugin {
    transports: Vec<Transport>,
}

impl ConnectivityPlugin {
    /// Adds TCP using `address`, or `0.0.0.0:50000` when it is `None`.
    pub fn add_tcp(self, address: Option<String>) -> Self {
        self.add_tcp_with_limit(address, DEFAULT_CONNECTION_LIMIT)
    }

    /// Adds TCP with an explicit active-client limit.
    ///
    /// A limit of zero rejects every connection after accepting the socket.
    pub fn add_tcp_with_limit(mut self, address: Option<String>, connection_limit: usize) -> Self {
        self.transports.push(Transport::Tcp {
            address: address.unwrap_or_else(|| "0.0.0.0:50000".to_string()),
            connection_limit,
        });
        self
    }

    /// Adds WebSockets using `address`, or `0.0.0.0:51000` when it is `None`.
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
            address: address.unwrap_or_else(|| "0.0.0.0:51000".to_string()),
            connection_limit,
        });
        self
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    /// Adds a Unix-domain socket at `address`, or at a generated runtime path.
    pub fn add_unix_socket(self, address: Option<PathBuf>) -> Self {
        self.add_unix_socket_with_limit(address, DEFAULT_CONNECTION_LIMIT)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    /// Adds a Unix-domain socket with an explicit active-client limit.
    pub fn add_unix_socket_with_limit(
        mut self,
        path: Option<PathBuf>,
        connection_limit: usize,
    ) -> Self {
        self.transports.push(Transport::Unix {
            path,
            connection_limit,
        });
        self
    }

    /// Enables TCP, WebSockets, and Unix sockets where supported.
    pub fn default_all() -> Self {
        let ret = ConnectivityPlugin::default()
            .add_tcp(None)
            .add_websocket(None);

        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let ret = ret.add_unix_socket(None);

        ret
    }
}

impl Plugin for ConnectivityPlugin {
    fn build(&self, app: &mut App) {
        let (control_tx, control_rx) = async_channel::bounded(CONTROL_QUEUE_CAPACITY);

        let (shutdown_tx, shutdown_rx) = async_channel::bounded(1);

        app.insert_resource(NetworkControlQueue {
            receiver: control_rx,
        })
        .insert_resource(ActiveTransportControl {
            _shutdown_guard: shutdown_tx,
        })
        .init_resource::<NetworkConnectionMap>();

        app.add_systems(Update, (control_listener, on_app_exit).chain());

        app.add_observer(on_connection_removed)
            .add_observer(on_broadcast)
            .add_observer(on_shutdown);

        let transport_clone = self.transports.clone();

        IoTaskPool::get()
            .spawn(async {
                log_task(
                    launch_listeners(control_tx, transport_clone, shutdown_rx)
                        .await
                        .context("launching connectivity interfaces"),
                );
            })
            .detach();
    }
}

// Bevy systems

fn control_listener(
    control: Res<NetworkControlQueue>,
    mut commands: Commands,
    mut map: ResMut<NetworkConnectionMap>,
) {
    // Bound work per frame so connection churn cannot monopolize the schedule.
    for _ in 0..MAX_CONTROL_MESSAGES_PER_UPDATE {
        match control.receiver.try_recv() {
            Ok(message) => match message {
                IncomingControlMessage::NewClient { id, sender, recv } => {
                    let new_conn = commands
                        .spawn(NetworkConnection {
                            id,
                            rx: recv,
                            tx: sender,
                        })
                        .id();

                    map.0.insert(id, new_conn);
                }
                IncomingControlMessage::DelClient { id } => {
                    if let Some(entity) = map.0.remove(&id) {
                        commands.entity(entity).despawn();
                    }
                }
            },
            Err(TryRecvError::Closed | TryRecvError::Empty) => return,
        }
    }
}

fn on_connection_removed(
    trigger: On<Remove<NetworkConnection>>,
    mut map: ResMut<NetworkConnectionMap>,
) {
    map.0.retain(|_, value| *value != trigger.entity);
}

fn on_broadcast(
    trigger: On<NetworkBroadcast>,
    commands: ParallelCommands,
    query: Query<(Entity, &NetworkConnection)>,
) {
    // Only the relatively rare disconnect path needs command synchronization.
    query.par_iter().for_each(
        |(entity, link)| match link.tx.try_send(trigger.message.clone()) {
            Ok(()) => {}
            Err(async_channel::TrySendError::Full(_)) => {
                link.tx.close();
                commands.command_scope(|mut commands| {
                    commands.entity(entity).despawn();
                });
            }
            Err(async_channel::TrySendError::Closed(_)) => {
                commands.command_scope(|mut commands| {
                    commands.entity(entity).despawn();
                });
            }
        },
    );
}

fn on_shutdown(
    _trigger: On<NetworkShutdown>,
    mut commands: Commands,
    query: Query<Entity, With<NetworkConnection>>,
    control_queue: Res<NetworkControlQueue>,
) {
    for e in query {
        commands.entity(e).despawn();
    }

    commands.remove_resource::<ActiveTransportControl>();

    control_queue.receiver.close();

    // Closing the queue rejects late registrations. Explicitly close channels
    // from registrations already waiting in the queue so their client tasks
    // cannot remain blocked after their control message is discarded.
    while let Ok(message) = control_queue.receiver.try_recv() {
        if let IncomingControlMessage::NewClient { sender, recv, .. } = message {
            sender.close();
            recv.close();
        }
    }
}

fn on_app_exit(mut exits: MessageReader<AppExit>, mut commands: Commands) {
    for _ in exits.read() {
        commands.trigger(NetworkShutdown);
    }
}

/// Owns the listener shutdown sender for the lifetime of the transports.
///
/// Removing this resource closes the shutdown channel and wakes every listener.
#[derive(Resource)]
struct ActiveTransportControl {
    _shutdown_guard: Sender<()>,
}

// Listener lifecycle

async fn launch_listeners(
    control: Sender<IncomingControlMessage>,
    transports: Vec<Transport>,
    token: ShutdownToken,
) -> Result<()> {
    for (ts_i, ts) in transports.into_iter().enumerate() {
        let c_clone = control.clone();
        let token = token.clone();

        let ts_i = ts_i as u64;

        let range = (ID_RESERVATION_SIZE * ts_i)..(ID_RESERVATION_SIZE * (ts_i + 1));

        match ts {
            Transport::Tcp {
                address,
                connection_limit,
            } => {
                IoTaskPool::get()
                    .spawn(async move {
                        log_task(
                            tcp::launch_tcp(c_clone, address, range, connection_limit, token)
                                .await
                                .context("tcp task"),
                        )
                    })
                    .detach();
            }
            Transport::Websockets {
                address,
                connection_limit,
            } => {
                IoTaskPool::get()
                    .spawn(async move {
                        log_task(
                            wss::launch_wss(c_clone, address, range, connection_limit, token)
                                .await
                                .context("websocket task"),
                        )
                    })
                    .detach();
            }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Transport::Unix {
                path,
                connection_limit,
            } => {
                IoTaskPool::get()
                    .spawn(async move {
                        log_task(
                            unix::launch_unix(c_clone, path, range, connection_limit, token)
                                .await
                                .context("unix task"),
                        )
                    })
                    .detach();
            }
        }
    }

    Ok(())
}

// ECS-facing connection state

/// A live client connection.
///
/// Writer tasks intentionally do not report failure directly to the control
/// plane. If a writer exits first, dropping its receiver closes this
/// component's sender. The connection is removed when the reader exits or
/// when a later outbound send observes the closed channel.
#[derive(Component)]
pub(crate) struct NetworkConnection {
    id: ConnectionID,
    pub(crate) rx: async_channel::Receiver<IncomingMessage>,
    pub(crate) tx: async_channel::Sender<OutgoingMessage>,
}

impl NetworkConnection {
    pub(crate) fn send(&self, message: OutgoingMessage) -> Result<()> {
        Ok(self.tx.try_send(message)?)
    }
}

impl Drop for NetworkConnection {
    fn drop(&mut self) {
        self.rx.close();
        self.tx.close();
    }
}

/// Maps transport-level IDs to their connection entities.
#[derive(Resource, Default)]
struct NetworkConnectionMap(HashMap<ConnectionID, Entity>);

/// Sends one binary message to every current connection.
///
/// A connection whose bounded outbound queue is full is considered lagging
/// and is disconnected. The message is still delivered to all other clients.
#[derive(Event)]
pub struct NetworkBroadcast {
    message: OutgoingMessage,
}

/// Requests one-way, fire-and-forget shutdown of all network transports.
///
/// Shutdown stops listeners, closes pending registrations, and despawns all
/// current [`NetworkConnection`] entities. Restarting requires a new plugin
/// instance; this event does not provide a completion acknowledgement.
#[derive(Event)]
pub struct NetworkShutdown;

/// Receives connection lifecycle events from transport tasks.
#[derive(Resource)]
struct NetworkControlQueue {
    receiver: async_channel::Receiver<IncomingControlMessage>,
}

/// Unique connection identifier within this plugin instance.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
struct ConnectionID(u64);

/// Complete binary message received from a client.
pub(crate) struct IncomingMessage {
    id: ConnectionID,
    pub(crate) content: Bytes,
}

/// Internal lifecycle message emitted by transport tasks.
enum IncomingControlMessage {
    NewClient {
        id: ConnectionID,
        sender: OutgoingTx,
        recv: IncomingRx,
    },
    DelClient {
        id: ConnectionID,
    },
}

/// Complete binary message queued for one or more clients.
#[derive(Clone)]
pub(crate) struct OutgoingMessage {
    content: Bytes,
}

pub(crate) trait ToOutgoingExt {
    fn to_outgoing_message(self) -> Result<OutgoingMessage>;
}

impl<T: JawWrite> ToOutgoingExt for T {
    fn to_outgoing_message(self) -> Result<OutgoingMessage> {
        let mut buffer = vec![];
        self.jaw_write(&mut buffer)?;

        // TODO: this is a copy. this is bad.
        Ok(OutgoingMessage {
            content: buffer.into(),
        })
    }
}

fn outgoing_size(message: &OutgoingMessage) -> Result<u32> {
    if message.content.len() > MAX_MAIN_MESSAGE {
        return Err(BevyError::error("outgoing message exceeds maximum size"));
    }

    message
        .content
        .len()
        .try_into()
        .context("building message size prefix")
}

type IncomingTx = async_channel::Sender<IncomingMessage>;
type IncomingRx = async_channel::Receiver<IncomingMessage>;
type OutgoingTx = async_channel::Sender<OutgoingMessage>;
type OutgoingRx = async_channel::Receiver<OutgoingMessage>;
type ShutdownToken = async_channel::Receiver<()>;
