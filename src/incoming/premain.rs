use bevy::platform::collections::HashSet;
use bevy::prelude::*;

use crate::SessionInformation;
use crate::generated::{
    self as noodles2, EXTENSION_AUDIO, EXTENSION_CORE, ExtensionID, IntroductionFlagsUnpack,
    JawRead, PROTOCOL_VERSION, PreambleIconView, PreambleNameView,
};
use crate::incoming::ConnectionState;

use crate::connectivity::{IncomingMessage, NetworkConnection, ToOutgoingExt};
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
        noodles2::PreMessage::Probe_0(_probe) => {
            let msg = noodles2::PreMessageView::ProbeReplyView_1(&noodles2::ProbeReplyView {
                name: PreambleNameView("testing".as_bytes()),
                icon: PreambleIconView(Default::default()),
            })
            .to_outgoing_message()?;

            connection.send(msg)?;

            return Ok(ConnectionState::Closing);
        }
        noodles2::PreMessage::Introduction_2(introduction) => {
            if introduction.header.protocol_version != PROTOCOL_VERSION {
                // reject unknown proto versions
                return Ok(ConnectionState::Closing);
            }

            if introduction.header.flags.authority_request() > 0 {
                // not supported in this impl yet.
                return Ok(ConnectionState::Closing);
            }

            let common_ext: Vec<_> = {
                const KNOWN_EXTS: &[u16; 2] = &[EXTENSION_CORE, EXTENSION_AUDIO];

                let our_exts = HashSet::from(KNOWN_EXTS.clone());
                let other_exts =
                    HashSet::from_iter(introduction.header.capabilities.0.iter().map(|x| x.id));

                our_exts
                    .intersection(&other_exts)
                    .cloned()
                    .map(|x| ExtensionID { id: x })
                    .collect()
            };

            let session = world.get_resource::<SessionInformation>().unwrap();

            let token = world.get_resource::<OOBAssetResource>().unwrap().token;

            let current_oob: Vec<_> = world
                .get_resource::<crate::oob::OOBAssetAvailableTransports>()
                .unwrap()
                .transports
                .iter()
                .filter_map(|transport| {
                    let port = |address: &str| address.rsplit_once(':')?.1.parse().ok();

                    match transport {
                        Transport::Tcp { address, .. } => Some(
                            noodles2::OOBEndpoint::OOBTCPEndpoint_1(noodles2::OOBTCPEndpoint {
                                port: port(address)?,
                            }),
                        ),
                        Transport::Websockets { address, .. } => {
                            Some(noodles2::OOBEndpoint::OOBWebSocketEndpoint_0(
                                noodles2::OOBWebSocketEndpoint {
                                    port: port(address)?,
                                    path: noodles2::OOBWebSocketPath(Vec::new()),
                                },
                            ))
                        }
                        #[cfg(any(target_os = "macos", target_os = "linux"))]
                        Transport::Unix { path, .. } => {
                            Some(noodles2::OOBEndpoint::OOBUnixStreamEndpoint_2(
                                noodles2::OOBUnixStreamEndpoint {
                                    path: noodles2::OOBUnixPath(
                                        path.as_ref()?.to_string_lossy().as_bytes().to_vec(),
                                    ),
                                },
                            ))
                        }
                    }
                })
                .collect();

            let msg = noodles2::PreMessage::IntroductionReply_3(noodles2::IntroductionReply {
                header: noodles2::IntroductionHeader {
                    protocol_version: 0,
                    flags: IntroductionFlagsUnpack {
                        authority_request: 0,
                    }
                    .into(),
                    name: noodles2::PreambleName(session.name.as_bytes().to_vec()),
                    capabilities: noodles2::PreambleCaps(common_ext),
                },
                large_assets: noodles2::OOBAssetInfo::OOBAssetChannels_1(
                    noodles2::OOBAssetChannels {
                        endpoints: noodles2::OOBEndpoints(current_oob),
                        token,
                    },
                ),
            })
            .to_outgoing_message()?;

            connection.send(msg)?;

            super::initial::send_initial(connection, world)?;

            return Ok(ConnectionState::MainSequence);
        }
        _ => return Ok(ConnectionState::Closing),
    }
}
