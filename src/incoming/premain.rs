use bevy::prelude::*;

use crate::SessionInformation;
use crate::extension::N2ExtensionRegistry;
use crate::generated::{
    self as noodles2, ExtensionID, IntroductionFlagsUnpack, JawRead, PROTOCOL_VERSION,
    PreambleIconView, PreambleNameView,
};
use crate::incoming::ConnectionState;

use crate::connectivity::{
    AllocationNamespaces, IncomingMessage, NetworkConnection, ToOutgoingExt,
};
use crate::oob::OOBAssetResource;
use crate::utility::connection::Transport;

pub(crate) fn handle_fresh(
    content: IncomingMessage,
    connection: &NetworkConnection,
    world: &World,
) -> Result<ConnectionState> {
    let data: &[u8] = &content.content;
    let mut cursor = std::io::Cursor::new(data);
    let msg = noodles2::PreMessage::jaw_read(&mut cursor)?;

    match msg {
        noodles2::PreMessage::Probe(_probe) => {
            let msg = noodles2::PreMessageView::ProbeReply(&noodles2::ProbeReplyView {
                name: PreambleNameView("testing".as_bytes()),
                icon: PreambleIconView(Default::default()),
            })
            .to_outgoing_message()?;

            connection.send(msg)?;

            return Ok(ConnectionState::Closing);
        }
        noodles2::PreMessage::Introduction(introduction) => {
            if introduction.header.protocol_version != PROTOCOL_VERSION {
                // reject unknown proto versions
                return Ok(ConnectionState::Closing);
            }

            if introduction.header.flags.authority_request() > 0 {
                // not supported in this impl yet.
                return Ok(ConnectionState::Closing);
            }

            let extensions = world.resource::<N2ExtensionRegistry>();
            if !extensions.supports_all(
                introduction
                    .header
                    .capabilities
                    .0
                    .iter()
                    .map(|extension| extension.id),
            ) {
                return Ok(ConnectionState::Closing);
            }
            let active_extensions = extensions
                .extensions()
                .map(|id| ExtensionID { id })
                .collect();

            let session = world.get_resource::<SessionInformation>().unwrap();

            let token = world.get_resource::<OOBAssetResource>().unwrap().token;
            let allocation_namespace = world.resource::<AllocationNamespaces>().allocate()?;
            connection.set_allocation_namespace(allocation_namespace)?;

            let current_oob: Vec<_> = world
                .get_resource::<crate::oob::OOBAssetAvailableTransports>()
                .unwrap()
                .transports
                .iter()
                .filter_map(|transport| {
                    let port = |address: &str| address.rsplit_once(':')?.1.parse().ok();

                    match transport {
                        Transport::Tcp { address, .. } => {
                            Some(noodles2::OOBEndpoint::TCP(noodles2::OOBTCPEndpoint {
                                port: port(address)?,
                            }))
                        }
                        Transport::Websockets { address, .. } => Some(
                            noodles2::OOBEndpoint::WebSocket(noodles2::OOBWebSocketEndpoint {
                                port: port(address)?,
                                path: noodles2::OOBWebSocketPath(Vec::new()),
                            }),
                        ),
                        #[cfg(any(target_os = "macos", target_os = "linux"))]
                        Transport::Unix { path, .. } => Some(noodles2::OOBEndpoint::UnixStream(
                            noodles2::OOBUnixStreamEndpoint {
                                path: noodles2::OOBUnixPath(
                                    path.as_ref()?.to_string_lossy().as_bytes().to_vec(),
                                ),
                            },
                        )),
                    }
                })
                .collect();

            let large_assets = if current_oob.is_empty() {
                noodles2::OOBAssetInfo::Unavailable
            } else {
                noodles2::OOBAssetInfo::Channels(noodles2::OOBAssetChannels {
                    endpoints: noodles2::OOBEndpoints(current_oob),
                    token,
                })
            };

            let msg = noodles2::PreMessage::IntroductionReply(noodles2::IntroductionReply {
                header: noodles2::IntroductionHeader {
                    protocol_version: 0,
                    flags: IntroductionFlagsUnpack {
                        authority_request: 0,
                    }
                    .into(),
                    name: noodles2::PreambleName(session.name.as_bytes().to_vec()),
                    capabilities: noodles2::PreambleCaps(active_extensions),
                },
                large_assets,
                allocation_namespace,
            })
            .to_outgoing_message()?;

            connection.send(msg)?;

            return Ok(ConnectionState::InitialSnapshotPending);
        }
        _ => return Ok(ConnectionState::Closing),
    }
}
