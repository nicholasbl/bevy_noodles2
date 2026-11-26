#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use bevy::{
        asset::AssetPlugin,
        prelude::{App, MinimalPlugins},
        shape::Cuboid,
    };

    use super::*;
    use crate::{
        component::{N2BatchStats, N2ComponentPlugin, NoN2Publish},
        generated::JawRead,
        transaction::N2TransactionPlugin,
    };

    #[test]
    fn automatic_delivery_uses_content_specific_limits() {
        let settings = BufferDeliverySettings::default();

        assert!(!settings.should_use_oob(BufferClass::Geometry, 256 * 1024));
        assert!(settings.should_use_oob(BufferClass::Geometry, 256 * 1024 + 1));
        assert!(!settings.should_use_oob(BufferClass::Image, 32 * 1024));
        assert!(settings.should_use_oob(BufferClass::Image, 32 * 1024 + 1));
    }

    #[test]
    fn prepared_inline_buffer_encodes_inline_source() {
        let mut buffer = N2Buffer::new(Bytes::from_static(b"noodles"), BufferClass::Generic)
            .with_download_hint(BufferDownloadHint::Defer);
        buffer.prepared_source = Some(PreparedBufferSource::Inline);

        let mut encoded = Vec::new();
        buffer.encode_wire(&mut encoded).unwrap();
        let decoded = generated::BufferAsset::jaw_read(&mut Cursor::new(encoded)).unwrap();

        assert_eq!(decoded.flags.hint(), generated::BufferDownloadHint::DEFER);
        assert!(matches!(
            decoded.source,
            generated::BufferSource::Inline(generated::InlineContent(bytes))
                if bytes == b"noodles"
        ));
    }

    #[test]
    fn prepared_oob_buffer_encodes_its_content_address() {
        let mut buffer = N2Buffer::new(Bytes::from_static(b"large payload"), BufferClass::Image);
        buffer.prepared_source = Some(PreparedBufferSource::OutOfBand {
            content: generated::OOBContent {
                byte_size: 42,
                sha256: generated::SHA256Digest([7; 32]),
            },
            _payload: Handle::default(),
        });

        let mut encoded = Vec::new();
        buffer.encode_wire(&mut encoded).unwrap();
        let decoded = generated::BufferAsset::jaw_read(&mut Cursor::new(encoded)).unwrap();

        assert!(matches!(
            decoded.source,
            generated::BufferSource::OOB(content)
                if content.byte_size == 42 && content.sha256.0 == [7; 32]
        ));
    }

    fn mesh_test_app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .add_plugins((
                N2ComponentPlugin,
                crate::peer::N2PeerPlugin,
                N2TransactionPlugin,
                CorePlugin,
            ));
        app
    }

    #[test]
    fn bevy_mesh3d_is_implicitly_published_and_follows_exclusion() {
        let mut app = mesh_test_app();
        let source = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(Mesh::from(Cuboid::default()));
        let entity = app.world_mut().spawn(Mesh3d(source)).id();

        app.update();
        assert_eq!(
            *app.world().resource::<N2BatchStats>(),
            N2BatchStats {
                emitted: true,
                asset_operations: 2,
                created_entities: 1,
                modified_components: 3,
                removed_components: 0,
                deleted_entities: 0,
            }
        );

        app.update();
        assert_eq!(
            *app.world().resource::<N2BatchStats>(),
            N2BatchStats::default()
        );

        app.world_mut().entity_mut(entity).insert(NoN2Publish);
        app.update();
        assert_eq!(
            *app.world().resource::<N2BatchStats>(),
            N2BatchStats {
                emitted: true,
                asset_operations: 2,
                created_entities: 0,
                modified_components: 0,
                removed_components: 0,
                deleted_entities: 1,
            }
        );

        app.world_mut().entity_mut(entity).remove::<NoN2Publish>();
        app.update();
        assert_eq!(
            *app.world().resource::<N2BatchStats>(),
            N2BatchStats {
                emitted: true,
                asset_operations: 2,
                created_entities: 1,
                modified_components: 2,
                removed_components: 0,
                deleted_entities: 0,
            }
        );
    }

    #[test]
    fn shared_bevy_mesh_is_published_once_and_replaced_in_place() {
        let mut app = mesh_test_app();
        let source = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(Mesh::from(Cuboid::default()));
        app.world_mut().spawn(Mesh3d(source.clone()));
        app.world_mut().spawn(Mesh3d(source.clone()));

        app.update();
        let stats = *app.world().resource::<N2BatchStats>();
        assert_eq!(stats.asset_operations, 2);
        assert_eq!(stats.created_entities, 2);
        assert_eq!(stats.modified_components, 5);

        app.world_mut()
            .resource_mut::<Assets<Mesh>>()
            .get_mut(source.id())
            .unwrap()
            .insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0, 0.0, 0.0]; 24]);
        app.update();

        let stats = *app.world().resource::<N2BatchStats>();
        assert_eq!(stats.asset_operations, 2);
        assert_eq!(stats.created_entities, 0);
        assert_eq!(stats.modified_components, 0);
        let cache = app.world().resource::<BevyMeshPublicationCache>();
        assert_eq!(cache.entries.len(), 1);
        assert!(cache.entries[&source.id()].active);
    }
}
