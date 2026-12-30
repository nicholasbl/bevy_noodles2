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
    fn full_float_instance_wire_order_matches_the_spec() {
        let packed = pack_instance(
            BevyVec3::new(1.0, 2.0, 3.0),
            Quat::IDENTITY,
            BevyVec3::new(4.0, 5.0, 6.0),
            BevyVec2::new(0.125, 0.25),
            BevyVec2::new(0.5, 0.75),
        );
        let expected = [
            1.0_f32, 2.0, 3.0, 0.0, 0.0, 0.0, 0.0, 1.0, 4.0, 5.0, 6.0, 0.0, 0.125, 0.25, 0.5, 0.75,
        ]
        .map(f32::to_le_bytes)
        .concat();
        assert_eq!(encode_full_float_instances(&[packed]).unwrap(), expected);
        let wire = InstanceComponent {
            view: generated::BufferView {
                length: 64,
                ..Default::default()
            },
            instance_count: 1,
            instance_type: InstanceTypeValue::FullFloat.into(),
            ..Default::default()
        };
        assert_eq!(&*decode_instances(wire, &expected).unwrap(), &[packed]);
    }

    #[test]
    fn reduced_instances_decode_quantization_and_validate_the_view() {
        let record = [
            0,
            u16::MAX,
            33,
            0,
            0,
            0,
            0,
            16_384,
            i16::MIN as u16,
            0,
            i16::MAX as u16,
            0,
        ]
        .map(u16::to_le_bytes)
        .concat();
        let buffer = [&[99_u8][..], &record, &[88]].concat();
        let fixed_z = 1.0 / 7.0;
        let mut wire = InstanceComponent {
            view: generated::BufferView {
                offset: 1,
                length: 25,
                ..Default::default()
            },
            instance_count: 1,
            instance_type: InstanceTypeValue::Reduced.into(),
            quant_bb_min: Vec3 {
                x: -4.0,
                y: 2.0,
                z: fixed_z,
            },
            quant_bb_max: Vec3 {
                x: 8.0,
                y: 6.0,
                z: fixed_z,
            },
            quant_scale: generated::Vec2 { x: -2.0, y: 4.0 },
        };
        let expected = pack_instance(
            BevyVec3::new(-4.0, 6.0, fixed_z),
            Quat::IDENTITY,
            BevyVec3::splat(-2.0),
            BevyVec2::NEG_X,
            BevyVec2::X,
        );
        assert_eq!(&*decode_instances(wire, &buffer).unwrap(), &[expected]);
        assert!(decode_instances(wire, &buffer[..25]).is_err());
        wire.view.offset = u64::MAX;
        assert!(decode_instances(wire, &buffer).is_err());
        wire.view.offset = 1;
        wire.view.length = 23;
        assert!(decode_instances(wire, &buffer).is_err());
        wire.view.length = 24;
        wire.quant_scale.x = 5.0;
        assert!(decode_instances(wire, &buffer).is_err());
    }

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
    fn withdrawing_proposal_keeps_immutable_target_until_entity_deletion() {
        use crate::{
            entity::N2Entities,
            generated::{ContentMessage, MainSequenceMessage},
            peer::N2OutboundQueue,
        };
        let mut app = mesh_test_app();
        app.update();
        let target = app.world_mut().spawn(crate::component::N2Publish).id();
        let proposal = app
            .world_mut()
            .spawn((
                N2ProposalTarget(target),
                N2ParameterValueProposal(generated::ParamStateComponent::Toggle(
                    generated::ToggleState { value: true },
                )),
            ))
            .id();
        app.update();
        let id = app
            .world()
            .resource::<N2Entities>()
            .get_live(proposal)
            .unwrap()
            .to_bits();
        app.world_mut()
            .resource_mut::<N2OutboundQueue>()
            .drain()
            .for_each(drop);
        app.world_mut().despawn(proposal);
        app.update();
        let mut deleted = false;
        for frame in app.world_mut().resource_mut::<N2OutboundQueue>().drain() {
            let MainSequenceMessage::ContentBatch(batch) =
                MainSequenceMessage::jaw_read(&mut Cursor::new(frame.bytes)).unwrap()
            else {
                continue;
            };
            for op in batch.content.0 {
                match op {
                    ContentMessage::DeleteComponents(d) if d.list.0.iter().any(|e| e.id == id) => {
                        let kind = d.component.identifier;
                        assert_ne!(kind, generated::CORE_COMP_PROPOSAL_TARGET);
                    }
                    ContentMessage::DeleteEntities(d) => {
                        deleted |= d.list.0.iter().any(|e| e.id == id)
                    }
                    _ => {}
                }
            }
        }
        assert!(deleted);
    }

    #[test]
    fn instance_views_follow_buffer_liveness() {
        let mut app = mesh_test_app();
        app.update();
        let view = InstanceComponent {
            // The Bookkeeper's first buffer ID is zero.
            view: generated::BufferView {
                length: 64,
                ..Default::default()
            },
            instance_count: 1,
            ..Default::default()
        };
        let entity = app.world_mut().spawn(ReplicatedInstances(view)).id();
        app.update();
        assert!(app.world().get::<InstanceList>(entity).is_none());

        let expected = pack_instance(
            BevyVec3::X,
            Quat::IDENTITY,
            BevyVec3::ONE,
            BevyVec2::ZERO,
            BevyVec2::ONE,
        );
        let mut buffer = N2Buffer::new(
            encode_full_float_instances(&[expected]).unwrap(),
            BufferClass::Geometry,
        );
        buffer.prepared_source = Some(PreparedBufferSource::Inline);
        let id =
            app.world_mut()
                .resource_scope(|world, mut core: bevy::prelude::Mut<CoreAssets>| {
                    core.buffers
                        .provision(&mut world.resource_mut::<Assets<N2Buffer>>(), buffer)
                        .unwrap()
                });
        assert_eq!(id.raw(), 0);
        app.update();
        assert_eq!(
            &**app.world().get::<InstanceList>(entity).unwrap(),
            &[expected]
        );

        app.world_mut()
            .resource_mut::<CoreAssets>()
            .buffers
            .delete(id)
            .unwrap();
        app.update();
        assert!(app.world().get::<InstanceList>(entity).is_none());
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
