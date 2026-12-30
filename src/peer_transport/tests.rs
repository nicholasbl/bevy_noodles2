#[cfg(test)]
mod tests {
    use std::{
        net::TcpListener as StdTcpListener,
        sync::{Mutex, MutexGuard},
        time::Duration,
    };

    use bevy::{
        asset::AssetPlugin,
        ecs::system::RunSystemOnce,
        prelude::{App, MinimalPlugins},
    };
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::{
        component::{N2ComponentPlugin, N2Publish},
        core::{BufferClass, BufferDelivery, CorePlugin, N2Buffer, N2BufferPublisher},
        peer::{N2PeerPlugin, N2SessionPhase, N2SessionRoster},
        transaction::N2TransactionPlugin,
    };

    static NETWORK_TEST: Mutex<()> = Mutex::new(());

    fn network_test() -> MutexGuard<'static, ()> {
        NETWORK_TEST
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn free_address() -> String {
        let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().to_string()
    }

    fn app(role: N2SessionRole, transport: N2TransportPlugin) -> App {
        let mut app = App::new();
        app.insert_resource(role)
            .add_plugins((MinimalPlugins, AssetPlugin::default()))
            .add_plugins((
                N2ComponentPlugin,
                N2PeerPlugin,
                transport,
                N2TransactionPlugin,
                CorePlugin,
            ));
        app
    }

    fn drive_until_live(parent: &mut App, child: &mut App) {
        for _ in 0..400 {
            parent.update();
            child.update();
            if child.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!(
            "child did not finish joining: {:?}",
            child.world().resource::<N2SessionStatus>()
        );
    }

    fn publish_large_buffer(parent: &mut App) -> (OOBContentKey, Bytes) {
        parent.update();
        let bytes = Bytes::from(vec![0x5a; 1024 * 1024]);
        let publish = bytes.clone();
        parent
            .world_mut()
            .run_system_once(move |mut publisher: N2BufferPublisher| {
                publisher
                    .provision(
                        N2Buffer::new(publish.clone(), BufferClass::Image)
                            .with_delivery(BufferDelivery::OutOfBand),
                    )
                    .unwrap();
            })
            .unwrap();
        let sha256: [u8; 32] = Sha256::digest(&bytes).into();
        (
            OOBContentKey {
                byte_size: bytes.len() as u64,
                sha256,
            },
            bytes,
        )
    }

    fn assert_fetched(child: &App, key: OOBContentKey, expected: &Bytes) {
        let shared = child.world().resource::<OOBAssetResource>().shared();
        let actual = shared
            .get(&key)
            .and_then(|entry| entry.value().upgrade())
            .expect("fetched OOB payload should remain owned by its buffer asset");
        assert_eq!(actual.as_ref(), expected);
    }

    fn has_fetched(app: &App, key: OOBContentKey) -> bool {
        app.world()
            .resource::<OOBAssetResource>()
            .shared()
            .get(&key)
            .is_some_and(|entry| entry.value().upgrade().is_some())
    }

    fn drive_three_until(
        root: &mut App,
        relay: &mut App,
        leaf: &mut App,
        mut done: impl FnMut(&App, &App, &App) -> bool,
    ) {
        for _ in 0..800 {
            root.update();
            relay.update();
            leaf.update();
            if done(root, relay, leaf) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!(
            "three-node operation timed out: root={:?}, relay={:?}, leaf={:?}",
            root.world().resource::<N2SessionStatus>(),
            relay.world().resource::<N2SessionStatus>(),
            leaf.world().resource::<N2SessionStatus>()
        );
    }

    #[test]
    fn discovery_uses_only_addresses_shared_by_main_and_asset_listeners() {
        let address = |value: &str| value.parse::<SocketAddr>().unwrap();
        let wildcard = address("0.0.0.0:51000");
        let asset = address("192.0.2.10:51001");
        let specific = address("192.0.2.10:51000");
        assert_eq!(discovery_address(wildcard, asset), Some(specific));
        assert_eq!(
            discovery_address(specific, address("0.0.0.0:51001")),
            Some(specific)
        );
        assert_eq!(
            discovery_address(wildcard, address("127.0.0.1:51001")),
            None
        );
        assert_eq!(discovery_address(address("127.0.0.1:51000"), asset), None);
        assert_eq!(discovery_address(address("192.0.2.11:51000"), asset), None);
        assert_eq!(discovery_address(address("[::]:51000"), asset), None);
    }

    #[test]
    #[ignore = "requires a multicast-capable LAN interface"]
    fn lan_discovery_joins_and_withdraws_a_session() {
        let _network = network_test();
        let name = format!("NOODLES2 test {}", uuid::Uuid::new_v4());
        let description = "LAN discovery test";
        let mut parent = app(
            N2SessionRole::Bookkeeper,
            N2TransportPlugin::default()
                .with_tcp("0.0.0.0:0", "0.0.0.0:0")
                .with_websocket("0.0.0.0:0", "0.0.0.0:0", "/oob")
                .advertise(N2DiscoverySettings {
                    display_name: Some(name.clone()),
                    description: Some(description.into()),
                }),
        );
        let (key, bytes) = publish_large_buffer(&mut parent);
        for _ in 0..400 {
            parent.update();
            if parent
                .world()
                .resource::<TransportBridge>()
                .discovery
                .as_ref()
                .is_some_and(|discovery| discovery.advertisement.is_some())
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let timeout = Duration::from_secs(3);
        let mut peers = discover_tcp_peers(timeout).unwrap();
        if !peers.iter().any(|peer| peer.display_name == name) {
            peers = discover_tcp_peers(timeout).unwrap();
        }
        assert_eq!(
            peers
                .iter()
                .filter(|peer| peer.display_name == name)
                .count(),
            1
        );
        let peer = peers
            .iter()
            .find(|peer| peer.display_name == name)
            .expect("peer should be discoverable");
        assert_eq!(peer.description.as_deref(), Some(description));
        assert_eq!(peer.protocol_version, Some(generated::PROTOCOL_VERSION));
        let browser = mdns_sd::ServiceDaemon::new().unwrap();
        let events = browser.browse(N2_DNS_SD_SERVICE).unwrap();
        let address = resolve_tcp_peer(&name, timeout).unwrap();
        let mut child = app(
            N2SessionRole::Join {
                parent: N2ParentEndpoint::Tcp {
                    address: address.to_string(),
                },
            },
            N2TransportPlugin::default(),
        );
        drive_until_live(&mut parent, &mut child);
        assert_fetched(&child, key, &bytes);
        let deadline = Instant::now() + timeout;
        let mut advertised = std::collections::HashSet::new();
        let mut websocket = None;
        loop {
            let event = events
                .recv_deadline(deadline)
                .expect("persistent browser should resolve peer");
            if let mdns_sd::ServiceEvent::ServiceResolved(service) = event
                && service.get_property_val_str("name") == Some(&name)
            {
                advertised.insert(service.fullname.clone());
                if service.get_property_val_str("transport") == Some("ws") {
                    let path = service.get_property_val_str("path").unwrap();
                    assert_eq!(path, "/main");
                    websocket = Some(format!(
                        "ws://{}{path}",
                        SocketAddr::new(address.ip(), service.port)
                    ));
                }
            }
            if advertised.contains(&peer.service_name) && websocket.is_some() {
                break;
            }
        }
        let mut web_child = app(
            N2SessionRole::Join {
                parent: N2ParentEndpoint::WebSocket {
                    url: websocket.unwrap(),
                },
            },
            N2TransportPlugin::default(),
        );
        drive_until_live(&mut parent, &mut web_child);
        assert_fetched(&web_child, key, &bytes);
        drop(parent);
        let deadline = Instant::now() + timeout;
        while !advertised.is_empty() {
            let event = events
                .recv_deadline(deadline)
                .expect("persistent browser should see peer withdrawn");
            if let mdns_sd::ServiceEvent::ServiceRemoved(_, name) = event {
                advertised.remove(&name);
            }
        }
        browser.shutdown().unwrap().recv_timeout(timeout).unwrap();
    }

    #[test]
    fn tcp_main_and_oob_links_join_a_direct_child() {
        let _network = network_test();
        let main = free_address();
        let oob = free_address();
        let mut parent = app(
            N2SessionRole::Bookkeeper,
            N2TransportPlugin::default().with_tcp(main.clone(), oob),
        );
        let mut child = app(
            N2SessionRole::Join {
                parent: N2ParentEndpoint::Tcp { address: main },
            },
            N2TransportPlugin::default(),
        );
        let (key, bytes) = publish_large_buffer(&mut parent);
        drive_until_live(&mut parent, &mut child);
        assert_eq!(
            child.world().resource::<N2SessionStatus>().local_node,
            Some(1)
        );
        assert_fetched(&child, key, &bytes);
        assert!(disconnect_parent(child.world_mut()).unwrap());
        for _ in 0..10 {
            child.update();
            parent.update();
        }
        assert_eq!(
            child.world().resource::<N2SessionStatus>().phase,
            N2SessionPhase::Disconnected
        );
        assert_eq!(
            child
                .world()
                .resource::<N2TransportStatus>()
                .connected_edges,
            0
        );
        assert_fetched(&child, key, &bytes);
        assert!(!disconnect_parent(child.world_mut()).unwrap());
    }

    #[test]
    fn websocket_main_prefers_websocket_oob_when_tcp_is_available() {
        let _network = network_test();
        let main = free_address();
        let oob = free_address();
        let url = format!("ws://{main}/main");
        let mut parent = app(
            N2SessionRole::Bookkeeper,
            N2TransportPlugin::default()
                .with_tcp("127.0.0.1:0", "127.0.0.1:0")
                .with_websocket(main, oob, "/oob"),
        );
        let mut child = app(
            N2SessionRole::Join {
                parent: N2ParentEndpoint::WebSocket { url },
            },
            N2TransportPlugin::default(),
        );
        let (key, bytes) = publish_large_buffer(&mut parent);
        drive_until_live(&mut parent, &mut child);
        assert_eq!(
            child.world().resource::<N2SessionStatus>().local_node,
            Some(1)
        );
        assert_fetched(&child, key, &bytes);
        let mut edges = child.world_mut().query::<&TransportEdge>();
        let connector = edges
            .single(child.world())
            .unwrap()
            .oob_connector
            .as_ref()
            .unwrap();
        assert!(matches!(
            connector.channel.endpoints.0.as_slice(),
            [
                generated::OOBEndpoint::WebSocket(_),
                generated::OOBEndpoint::TCP(_)
            ]
        ));
    }

    #[test]
    fn tcp_replaces_oob_link_without_interrupting_main_link() {
        let _network = network_test();
        let main = free_address();
        let oob = free_address();
        let mut parent = app(
            N2SessionRole::Bookkeeper,
            N2TransportPlugin::default().with_tcp(main.clone(), oob),
        );
        let mut child = app(
            N2SessionRole::Join {
                parent: N2ParentEndpoint::Tcp { address: main },
            },
            N2TransportPlugin::default(),
        );
        child
            .world_mut()
            .resource_mut::<N2OobSettings>()
            .restore_timeout = Duration::from_secs(3);
        drive_until_live(&mut parent, &mut child);

        let parent_edge = child
            .world_mut()
            .query_filtered::<Entity, bevy::ecs::query::With<TransportEdge>>()
            .iter(child.world())
            .find(|entity| {
                child
                    .world()
                    .get::<TransportEdge>(*entity)
                    .is_some_and(|edge| edge.parent)
            })
            .unwrap();
        mark_oob_unavailable(child.world_mut(), parent_edge, "forced test outage".into());
        child
            .world_mut()
            .get_mut::<TransportEdge>(parent_edge)
            .unwrap()
            .next_oob_retry = Some(Instant::now() + Duration::from_millis(300));

        let published = parent
            .world_mut()
            .spawn((bevy::prelude::Name::new("during OOB outage"), N2Publish))
            .id();
        parent.update();
        let published_id = parent
            .world()
            .resource::<crate::entity::N2Entities>()
            .get(published)
            .unwrap()
            .to_bits();
        let mut received_while_down = false;
        for _ in 0..40 {
            parent.update();
            child.update();
            received_while_down = child
                .world()
                .resource::<crate::entity::N2Entities>()
                .resolve(published_id)
                .and_then(|entity| child.world().get::<bevy::prelude::Name>(entity))
                .is_some_and(|name| name.as_str() == "during OOB outage");
            if received_while_down {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            received_while_down,
            "main traffic stopped with the OOB link"
        );
        assert!(
            !child
                .world()
                .get::<TransportEdge>(parent_edge)
                .unwrap()
                .oob_ready
        );
        assert_eq!(
            child.world().resource::<N2SessionStatus>().phase,
            N2SessionPhase::Live
        );
        assert_eq!(
            child
                .world()
                .resource::<N2TransportStatus>()
                .connected_edges,
            1
        );

        child
            .world_mut()
            .get_mut::<TransportEdge>(parent_edge)
            .unwrap()
            .next_oob_retry = Some(Instant::now());
        for _ in 0..400 {
            parent.update();
            child.update();
            if child
                .world()
                .get::<TransportEdge>(parent_edge)
                .unwrap()
                .oob_ready
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            child
                .world()
                .get::<TransportEdge>(parent_edge)
                .unwrap()
                .oob_ready
        );

        let (key, bytes) = publish_large_buffer(&mut parent);
        for _ in 0..400 {
            parent.update();
            child.update();
            if has_fetched(&child, key) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_fetched(&child, key, &bytes);
    }

    #[test]
    fn three_node_tree_routes_content_oob_and_disconnects() {
        let _network = network_test();
        let root_main = free_address();
        let root_oob = free_address();
        let relay_main = free_address();
        let relay_oob = free_address();
        let mut root = app(
            N2SessionRole::Bookkeeper,
            N2TransportPlugin::default().with_tcp(root_main.clone(), root_oob),
        );
        let mut relay = app(
            N2SessionRole::Join {
                parent: N2ParentEndpoint::Tcp { address: root_main },
            },
            N2TransportPlugin::default().with_tcp(relay_main.clone(), relay_oob),
        );
        for _ in 0..400 {
            root.update();
            relay.update();
            if relay.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            relay.world().resource::<N2SessionStatus>().phase,
            N2SessionPhase::Live
        );

        let mut leaf = app(
            N2SessionRole::Join {
                parent: N2ParentEndpoint::Tcp {
                    address: relay_main,
                },
            },
            N2TransportPlugin::default(),
        );
        drive_three_until(&mut root, &mut relay, &mut leaf, |root, relay, leaf| {
            leaf.world().resource::<N2SessionStatus>().phase == N2SessionPhase::Live
                && root.world().resource::<N2SessionRoster>().get(2).is_some()
                && relay.world().resource::<N2SessionRoster>().get(2).is_some()
        });
        assert_eq!(
            leaf.world().resource::<N2SessionStatus>().local_node,
            Some(2)
        );

        let root_entity = root
            .world_mut()
            .spawn((
                bevy::prelude::Name::new("from root"),
                crate::component::N2Publish,
            ))
            .id();
        root.update();
        let root_id = root
            .world()
            .resource::<crate::entity::N2Entities>()
            .get(root_entity)
            .unwrap()
            .to_bits();
        drive_three_until(&mut root, &mut relay, &mut leaf, |_, _, leaf| {
            leaf.world()
                .resource::<crate::entity::N2Entities>()
                .resolve(root_id)
                .and_then(|entity| leaf.world().get::<bevy::prelude::Name>(entity))
                .is_some_and(|name| name.as_str() == "from root")
        });

        let leaf_entity = leaf
            .world_mut()
            .spawn((
                bevy::prelude::Name::new("from leaf"),
                crate::component::N2Publish,
            ))
            .id();
        leaf.update();
        let leaf_id = leaf
            .world()
            .resource::<crate::entity::N2Entities>()
            .get(leaf_entity)
            .unwrap()
            .to_bits();
        drive_three_until(&mut root, &mut relay, &mut leaf, |root, _, _| {
            root.world()
                .resource::<crate::entity::N2Entities>()
                .resolve(leaf_id)
                .and_then(|entity| root.world().get::<bevy::prelude::Name>(entity))
                .is_some_and(|name| name.as_str() == "from leaf")
        });

        let (key, bytes) = publish_large_buffer(&mut leaf);
        drive_three_until(&mut root, &mut relay, &mut leaf, |root, relay, _| {
            has_fetched(relay, key) && has_fetched(root, key)
        });
        assert_fetched(&root, key, &bytes);

        let leaf_edge = relay
            .world_mut()
            .query_filtered::<Entity, bevy::ecs::query::With<TransportEdge>>()
            .iter(relay.world())
            .find(|entity| {
                relay
                    .world()
                    .get::<TransportEdge>(*entity)
                    .is_some_and(|edge| !edge.parent)
            })
            .unwrap();
        close_transport_edge(relay.world_mut(), leaf_edge).unwrap();
        drive_three_until(&mut root, &mut relay, &mut leaf, |root, relay, leaf| {
            !root.world().resource::<N2SessionRoster>().is_connected(2)
                && !relay.world().resource::<N2SessionRoster>().is_connected(2)
                && leaf.world().resource::<N2SessionStatus>().phase != N2SessionPhase::Live
        });
        assert_eq!(
            root.world()
                .resource::<crate::peer::N2Ownership>()
                .current_owner(2, root.world().resource::<N2SessionRoster>()),
            Some(0)
        );

        let relay_edge = root
            .world_mut()
            .query_filtered::<Entity, bevy::ecs::query::With<TransportEdge>>()
            .iter(root.world())
            .find(|entity| {
                root.world()
                    .get::<TransportEdge>(*entity)
                    .is_some_and(|edge| !edge.parent)
            })
            .unwrap();
        close_transport_edge(root.world_mut(), relay_edge).unwrap();
        drive_three_until(&mut root, &mut relay, &mut leaf, |root, relay, _| {
            !root.world().resource::<N2SessionRoster>().is_connected(1)
                && relay.world().resource::<N2SessionStatus>().phase != N2SessionPhase::Live
        });
        assert_eq!(
            root.world()
                .resource::<crate::peer::N2Ownership>()
                .current_owner(1, root.world().resource::<N2SessionRoster>()),
            Some(0)
        );
    }
}
