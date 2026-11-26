#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use bevy::{
        asset::AssetPlugin,
        prelude::{App, MinimalPlugins},
    };

    use super::*;
    use crate::{
        component::N2ComponentPlugin,
        core::{CorePlugin, N2SessionTime},
        transaction::N2TransactionPlugin,
    };

    fn app(role: N2SessionRole) -> App {
        let mut app = App::new();
        app.insert_resource(role)
            .add_plugins((MinimalPlugins, AssetPlugin::default()))
            .add_plugins((
                N2ComponentPlugin,
                N2PeerPlugin,
                N2TransactionPlugin,
                CorePlugin,
            ));
        app
    }

    #[test]
    fn direct_child_join_receives_roster_snapshot_and_allocator() {
        let mut parent = app(N2SessionRole::Bookkeeper);
        let mut child = app(N2SessionRole::Join {
            parent: N2ParentEndpoint::Tcp {
                address: "127.0.0.1:1".into(),
            },
        });
        parent.update();
        child.update();
        parent
            .world_mut()
            .resource_mut::<N2OutboundQueue>()
            .drain()
            .for_each(drop);

        let parent_edge = parent.world_mut().spawn_empty().id();
        let child_edge = child.world_mut().spawn_empty().id();
        let identity = child.world().resource::<N2PeerIdentity>().clone();
        let request = generated::MainSequenceMessage::JoinRequest(generated::JoinRequest {
            uuid: wire_uuid(identity.uuid),
            parent_node: generated::NodeID { id: 0 },
            name: generated::PeerName(identity.name.into_bytes()),
            capabilities: generated::SessionExtensionList(vec![generated::ExtensionID {
                id: generated::EXTENSION_CORE,
            }]),
        });
        parent
            .world_mut()
            .resource_mut::<N2InboundQueue>()
            .push(parent_edge, encode_main(&request).unwrap());
        parent.update();

        let frames: Vec<_> = parent
            .world_mut()
            .resource_mut::<N2OutboundQueue>()
            .drain()
            .collect();
        for frame in frames {
            if frame.target_edge.is_none() || frame.target_edge == Some(parent_edge) {
                child
                    .world_mut()
                    .resource_mut::<N2InboundQueue>()
                    .push(child_edge, frame.bytes);
            }
        }
        child.update();

        let status = *child.world().resource::<N2SessionStatus>();
        assert_eq!(status.phase, N2SessionPhase::Live);
        assert_eq!(status.local_node, Some(1));
        assert!(child.world().resource::<N2SessionRoster>().get(0).is_some());
        assert!(child.world().resource::<N2SessionRoster>().get(1).is_some());
        let session = child.world().resource::<N2Entities>().resolve(0).unwrap();
        assert!(child.world().get::<N2SessionTime>(session).is_some());

        // The child allocator occupies the high 32 bits.
        let local = child.world_mut().spawn(N2Publish).id();
        child.update();
        assert_eq!(
            child
                .world()
                .resource::<N2Entities>()
                .get(local)
                .unwrap()
                .allocator(),
            1
        );

        // Sanity-check that the parent's live update was the new ContentBatch shape.
        let mut saw_batch = false;
        for frame in child.world_mut().resource_mut::<N2OutboundQueue>().drain() {
            let mut cursor = Cursor::new(frame.bytes.as_slice());
            if matches!(
                generated::MainSequenceMessage::jaw_read(&mut cursor),
                Ok(generated::MainSequenceMessage::ContentBatch(_))
            ) {
                saw_batch = true;
            }
        }
        assert!(saw_batch);
    }

    #[test]
    fn destination_resolver_handles_local_descendant_parent_and_reflection() {
        let mut routes = N2SessionRoutes::default();
        let parent = Entity::from_bits(1);
        let child = Entity::from_bits(2);
        routes.set_parent_edge(parent);
        routes.descendants.insert(2, child);

        let mut roster = N2SessionRoster::default();
        roster.insert(N2PeerRecord {
            uuid: [1; 16],
            node: 1,
            parent: 0,
            name: "local".into(),
            connected: true,
        });
        roster.insert(N2PeerRecord {
            uuid: [2; 16],
            node: 2,
            parent: 1,
            name: "child".into(),
            connected: true,
        });
        roster.insert(N2PeerRecord {
            uuid: [3; 16],
            node: 3,
            parent: 0,
            name: "elsewhere".into(),
            connected: true,
        });

        assert_eq!(routes.resolve(1, 1, None, &roster), N2Route::Local);
        assert_eq!(routes.resolve(1, 2, None, &roster), N2Route::Edge(child));
        assert_eq!(routes.resolve(1, 3, None, &roster), N2Route::Edge(parent));
        assert_eq!(
            routes.resolve(1, 2, Some(child), &roster),
            N2Route::Unavailable
        );
        assert_eq!(
            routes.resolve(1, 3, Some(parent), &roster),
            N2Route::Unavailable
        );
        assert_eq!(routes.resolve(1, 99, None, &roster), N2Route::Unavailable);
    }
}
