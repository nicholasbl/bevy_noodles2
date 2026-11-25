use std::collections::VecDeque;

use bevy::{
    ecs::error::{ContextExt, Result},
    platform::collections::{HashMap, HashSet},
    prelude::*,
};

use crate::{
    component::{ComponentTypeKey, N2Publish, N2TransactionStats, TransactionScratch},
    connectivity::{IncomingMessage, NetworkBroadcast, NetworkConnection, ToOutgoingExt},
    entity::{N2Entities, N2Entity},
    generated::{
        self, JawRead, MainSequenceMessage, ProposedChangeTransaction, ProposedContentMessage,
        ProposedTransactionReply, ProposedTransactionResult,
    },
    transaction::SceneGeneration,
    upstream::{
        AuthorityMutation, MirroredAsset, N2AuthorityAssetRegistry, N2AuthorityAssetState,
        N2IncomingComponentRegistry, StagedAuthorityAsset,
    },
};

use super::ConnectionState;

#[derive(Resource, Default)]
pub(crate) struct AuthorityProposalQueue(VecDeque<QueuedProposal>);

#[derive(Resource, Default)]
pub(crate) struct AuthorityProposalAcceptances(VecDeque<PendingProposalAcceptance>);

struct PendingProposalAcceptance {
    connection: Entity,
    transaction_id: u32,
    expected_generation: u64,
}

struct QueuedProposal {
    connection: Entity,
    namespace: u32,
    proposal: ProposedChangeTransaction,
}

#[derive(Debug)]
pub enum N2AuthorityRpcRequest {
    Invoke {
        connection: Entity,
        invoke: generated::RPCInvoke,
    },
    Cancel {
        connection: Entity,
        invoke_id: u32,
    },
}

#[derive(Resource, Default)]
pub struct N2AuthorityRpcInbox(pub VecDeque<N2AuthorityRpcRequest>);

#[derive(Resource, Default)]
pub struct N2AuthorityRpcOutbox(pub VecDeque<(Entity, generated::RPCReply)>);

#[derive(Debug)]
pub struct N2AuthorityEvent {
    pub connection: Entity,
    pub event: generated::EventMessage,
}

#[derive(Resource, Default)]
pub struct N2AuthorityEventInbox(pub VecDeque<N2AuthorityEvent>);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct N2AuthorityProposalRejection {
    pub code: u16,
    pub failed_content_index: u32,
    pub reason: Vec<u8>,
}

#[derive(Resource, Default)]
pub struct N2ProposalPolicy(
    pub Option<fn(Entity, u32, &ProposedChangeTransaction) -> Option<N2AuthorityProposalRejection>>,
);

pub(crate) fn handle_main(
    connection_entity: Entity,
    content: IncomingMessage,
    world: &mut World,
) -> Result<ConnectionState> {
    let mut cursor = std::io::Cursor::new(content.content.as_ref());
    let message = MainSequenceMessage::jaw_read(&mut cursor)?;
    if cursor.position() != content.content.len() as u64 {
        return Err("trailing bytes in main-sequence message".into());
    }

    match message {
        MainSequenceMessage::ProposedChangeTransaction(proposal) => {
            let namespace = world
                .get::<NetworkConnection>(connection_entity)
                .and_then(NetworkConnection::allocation_namespace)
                .context("proposal arrived before an allocation namespace was assigned")?;
            world
                .resource_mut::<AuthorityProposalQueue>()
                .0
                .push_back(QueuedProposal {
                    connection: connection_entity,
                    namespace,
                    proposal,
                });
        }
        MainSequenceMessage::RPCInvoke(invoke) => world
            .resource_mut::<N2AuthorityRpcInbox>()
            .0
            .push_back(N2AuthorityRpcRequest::Invoke {
                connection: connection_entity,
                invoke,
            }),
        MainSequenceMessage::RPCCancel(cancel) => world
            .resource_mut::<N2AuthorityRpcInbox>()
            .0
            .push_back(N2AuthorityRpcRequest::Cancel {
                connection: connection_entity,
                invoke_id: cancel.this_invoke_id,
            }),
        MainSequenceMessage::EventMessage(event) => {
            let relay = MainSequenceMessage::EventMessage(event.clone()).to_outgoing_message()?;
            world
                .resource_mut::<N2AuthorityEventInbox>()
                .0
                .push_back(N2AuthorityEvent {
                    connection: connection_entity,
                    event,
                });
            world.trigger(NetworkBroadcast::main_sequence(relay));
        }
        MainSequenceMessage::Transaction(_)
        | MainSequenceMessage::ProposedTransactionReply(_)
        | MainSequenceMessage::RPCReply(_)
        | MainSequenceMessage::InitialStateComplete(_) => {
            return Err("downstream sent an authority-only main-sequence message".into());
        }
    }

    Ok(ConnectionState::MainSequence)
}

pub(crate) fn process_one_proposal(world: &mut World) -> Result<()> {
    let Some(queued) = world.resource_mut::<AuthorityProposalQueue>().0.pop_front() else {
        return Ok(());
    };

    if world.get_entity(queued.connection).is_err() {
        return Ok(());
    }

    if let Some(rejection) = world
        .resource::<N2ProposalPolicy>()
        .0
        .and_then(|policy| policy(queued.connection, queued.namespace, &queued.proposal))
    {
        return send_rejection(
            world,
            queued.connection,
            queued.proposal.transaction_id,
            rejection,
        );
    }

    let staged = match StagedProposal::build(world, queued.namespace, &queued.proposal) {
        Ok(staged) => staged,
        Err(failure) => {
            return send_rejection(
                world,
                queued.connection,
                queued.proposal.transaction_id,
                N2AuthorityProposalRejection {
                    code: 1,
                    failed_content_index: failure.index,
                    reason: failure.reason.into_bytes(),
                },
            );
        }
    };

    let expected_generation = world
        .resource::<SceneGeneration>()
        .0
        .checked_add(1)
        .context("advancing the scene generation for an accepted proposal")?;

    staged.commit(world)?;
    world
        .resource_mut::<AuthorityProposalAcceptances>()
        .0
        .push_back(PendingProposalAcceptance {
            connection: queued.connection,
            transaction_id: queued.proposal.transaction_id,
            expected_generation,
        });
    Ok(())
}

pub(crate) fn flush_proposal_acceptances(world: &mut World) -> Result<()> {
    let Some(pending) = world
        .resource_mut::<AuthorityProposalAcceptances>()
        .0
        .pop_front()
    else {
        return Ok(());
    };

    if world.get_entity(pending.connection).is_err() {
        return Ok(());
    }

    let serialized_generation = world.resource::<N2TransactionStats>().scene_generation;
    if serialized_generation.is_none() {
        return send_rejection(
            world,
            pending.connection,
            pending.transaction_id,
            N2AuthorityProposalRejection {
                code: 1,
                failed_content_index: u32::MAX,
                reason: b"proposal made no authoritative change".to_vec(),
            },
        );
    }
    if serialized_generation != Some(pending.expected_generation) {
        return Err("accepted proposal was not serialized in the next transaction".into());
    }

    let reply = MainSequenceMessage::ProposedTransactionReply(ProposedTransactionReply {
        transaction_id: pending.transaction_id,
        result: ProposedTransactionResult::Accepted(generated::ProposedTransactionAccepted),
    })
    .to_outgoing_message()?;
    if let Some(connection) = world.get::<NetworkConnection>(pending.connection) {
        connection.send(reply)?;
    }
    Ok(())
}

fn send_rejection(
    world: &mut World,
    connection_entity: Entity,
    transaction_id: u32,
    rejection: N2AuthorityProposalRejection,
) -> Result<()> {
    let reason = if rejection.reason.len() > u16::MAX as usize {
        rejection.reason[..u16::MAX as usize].to_vec()
    } else {
        rejection.reason
    };
    let reply = MainSequenceMessage::ProposedTransactionReply(ProposedTransactionReply {
        transaction_id,
        result: ProposedTransactionResult::Rejected(generated::ProposedTransactionRejected {
            code: rejection.code,
            failed_content_index: rejection.failed_content_index,
            reason: generated::ProposalRejectionReason(reason),
        }),
    })
    .to_outgoing_message()?;
    if let Some(connection) = world.get::<NetworkConnection>(connection_entity) {
        connection.send(reply)?;
    }
    Ok(())
}

pub(crate) fn flush_rpc_replies(world: &mut World) -> Result<()> {
    let replies: Vec<_> = world
        .resource_mut::<N2AuthorityRpcOutbox>()
        .0
        .drain(..)
        .collect();
    for (connection_entity, reply) in replies {
        let Some(connection) = world.get::<NetworkConnection>(connection_entity) else {
            continue;
        };
        connection.send(MainSequenceMessage::RPCReply(reply).to_outgoing_message()?)?;
    }
    Ok(())
}

#[derive(Debug)]
struct StageFailure {
    index: u32,
    reason: String,
}

impl StageFailure {
    fn new(index: usize, error: impl std::fmt::Display) -> Self {
        Self {
            index: index as u32,
            reason: error.to_string(),
        }
    }
}

struct StagedProposal {
    created: Vec<(u64, Entity)>,
    create_then_delete: HashSet<u64>,
    mutations: Vec<AuthorityMutation>,
    assets: Vec<StagedAuthorityAsset>,
}

impl StagedProposal {
    fn build(
        world: &mut World,
        namespace: u32,
        proposal: &ProposedChangeTransaction,
    ) -> std::result::Result<Self, StageFailure> {
        if proposal.content.0.is_empty() {
            return Err(StageFailure::new(0, "proposal contains no operations"));
        }

        let mut entities: HashMap<u64, Entity> = world
            .resource::<N2Entities>()
            .live_entities()
            .map(|(entity, id)| (id.to_bits(), entity))
            .collect();
        let registrations: HashMap<_, _> = world
            .resource::<N2IncomingComponentRegistry>()
            .registrations()
            .map(|registration| (registration.key, registration))
            .collect();
        let asset_registrations: HashMap<_, _> = world
            .resource::<N2AuthorityAssetRegistry>()
            .registrations()
            .map(|registration| (registration.key, registration))
            .collect();
        let mut assets: HashMap<_, MirroredAsset> =
            world.resource::<N2AuthorityAssetState>().assets.clone();
        let mut staged_assets: Vec<StagedAuthorityAsset> = Vec::new();
        let mut created = Vec::new();
        let mut create_then_delete = HashSet::default();
        let mut mutations = Vec::new();

        for (index, operation) in proposal.content.0.iter().enumerate() {
            let result: Result<()> = (|| {
                match operation {
                    ProposedContentMessage::CreateEntities(create) => {
                        for wire in &create.list.0 {
                            let raw = wire.id;
                            let id = N2Entity::from_bits(raw);
                            if id.namespace() != namespace {
                                return Err("created entity is outside the connection's allocation namespace".into());
                            }
                            if entities.contains_key(&raw)
                                || world.resource::<N2Entities>().resolve(raw).is_some()
                                || world.resource::<N2Entities>().is_tombstoned(raw)
                            {
                                return Err(
                                    "created entity ID is already or was previously used".into()
                                );
                            }
                            let entity = world.spawn_empty().id();
                            entities.insert(raw, entity);
                            created.push((raw, entity));
                        }
                    }
                    ProposedContentMessage::DeleteEntities(delete) => {
                        for wire in &delete.list.0 {
                            let raw = wire.id;
                            let entity = entities
                                .remove(&raw)
                                .context("proposal deletes an unknown entity")?;
                            if created.iter().any(|(id, _)| *id == raw) {
                                create_then_delete.insert(raw);
                            } else {
                                mutations.push(Box::new(move |world: &mut World| {
                                    world.despawn(entity);
                                    Ok(())
                                })
                                    as AuthorityMutation);
                            }
                        }
                    }
                    ProposedContentMessage::ModifyComponents(modify) => {
                        let key = ComponentTypeKey::new(
                            modify.component.extension.id,
                            modify.component.identifier,
                        );
                        let registration = registrations
                            .get(&key)
                            .context("proposal uses an unregistered component type")?;
                        mutations.extend((registration.stage_authority_modify)(
                            world,
                            &entities,
                            &assets,
                            modify.count,
                            &modify.content.0,
                        )?);
                    }
                    ProposedContentMessage::DeleteComponents(delete) => {
                        let key = ComponentTypeKey::new(
                            delete.component.extension.id,
                            delete.component.identifier,
                        );
                        let registration = registrations
                            .get(&key)
                            .context("proposal uses an unregistered component type")?;
                        mutations.extend((registration.stage_authority_delete)(
                            world,
                            &entities,
                            &delete.list.0,
                        )?);
                    }
                    ProposedContentMessage::ModifyAsset(modify) => {
                        let key = crate::asset::AssetTypeKey::new(
                            modify.an_asset.asset_type.extension.id,
                            modify.an_asset.asset_type.identifier,
                        );
                        let raw = modify.an_asset.asset_id.id;
                        let registration = asset_registrations
                            .get(&key)
                            .context("proposal uses an unregistered asset type")?;
                        let staged = (registration.stage)(world, raw, &modify.content.0, &assets)?;
                        if !staged.replacing && N2Entity::from_bits(raw).namespace() != namespace {
                            (staged.cleanup)(world)?;
                            return Err(
                                "new asset is outside the connection's allocation namespace".into(),
                            );
                        }
                        assets.insert((key, raw), staged.mirror.clone());
                        staged_assets.push(staged);
                    }
                }
                Ok(())
            })();

            if let Err(error) = result {
                for (_, entity) in &created {
                    let _ = world.despawn(*entity);
                }
                for staged in staged_assets.drain(..).rev() {
                    let _ = (staged.cleanup)(world);
                }
                return Err(StageFailure::new(index, error));
            }
        }

        Ok(Self {
            created,
            create_then_delete,
            mutations,
            assets: staged_assets,
        })
    }

    fn commit(self, world: &mut World) -> Result<()> {
        for staged in self.assets {
            let key = staged.key;
            let raw = staged.raw;
            let mirror = staged.mirror;
            (staged.commit)(world)?;
            world
                .resource_mut::<N2AuthorityAssetState>()
                .assets
                .insert((key, raw), mirror);
        }
        for (raw, entity) in &self.created {
            world
                .resource_mut::<N2Entities>()
                .adopt(*entity, *raw)
                .map_err(BevyError::error)?;
            if !self.create_then_delete.contains(raw) {
                world.entity_mut(*entity).insert(N2Publish);
            }
        }
        for mutation in self.mutations {
            mutation(world)?;
        }

        for (raw, entity) in self
            .created
            .iter()
            .filter(|(raw, _)| self.create_then_delete.contains(raw))
        {
            let id = N2Entity::from_bits(*raw);
            world.resource_mut::<N2Entities>().release(*entity);
            let _ = world.despawn(*entity);
            let mut scratch = world.resource_mut::<TransactionScratch>();
            scratch.created_entities.push(id);
            scratch.deleted_entities.push(id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use bevy::{
        asset::AssetPlugin,
        mesh::{Mesh, Mesh3d},
        prelude::{App, MinimalPlugins, Name},
    };

    use crate::{
        component::{N2ComponentPlugin, N2TransactionStats},
        core::{CoreAssets, CorePlugin, MESH_ASSET_TYPE},
        generated::{
            AnAsset, AssetID, AssetTypeID, BufferAsset, BufferAssetFlags, BufferAssetID,
            BufferSource, BufferView, Content, ContentCreateEntities, ContentModifyAsset,
            ContentModifyComponents, EntityID, EntityList, ExtensionID, JawWrite, MeshAsset,
            MeshAssetID, MeshComponent, NameComponent, ProposedContentArray,
        },
        transaction::N2TransactionPlugin,
        upstream::N2UpstreamPlugin,
    };

    use super::*;

    fn test_app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .add_plugins((
                N2ComponentPlugin,
                N2TransactionPlugin,
                N2UpstreamPlugin,
                CorePlugin,
            ));
        app
    }

    #[test]
    fn stages_and_commits_namespaced_entities_with_native_components() {
        let mut app = test_app();
        let raw = (7u64 << 32) | 3;
        let mut content = Vec::new();
        EntityID { id: raw }.jaw_write(&mut content).unwrap();
        NameComponent(b"from proposal".to_vec())
            .jaw_write(&mut content)
            .unwrap();
        let proposal = ProposedChangeTransaction {
            transaction_id: 4,
            content: ProposedContentArray(vec![
                ProposedContentMessage::CreateEntities(ContentCreateEntities {
                    list: EntityList(vec![EntityID { id: raw }]),
                }),
                ProposedContentMessage::ModifyComponents(ContentModifyComponents {
                    component: generated::ComponentTypeID {
                        extension: ExtensionID {
                            id: generated::EXTENSION_CORE,
                        },
                        identifier: 15,
                    },
                    count: 1,
                    content: Content(content),
                }),
            ]),
        };

        let staged = StagedProposal::build(app.world_mut(), 7, &proposal).unwrap();
        staged.commit(app.world_mut()).unwrap();

        let entity = app.world().resource::<N2Entities>().resolve(raw).unwrap();
        assert_eq!(
            app.world().get::<Name>(entity).unwrap().as_str(),
            "from proposal"
        );
        assert!(app.world().get::<N2Publish>(entity).is_some());
    }

    #[test]
    fn wrong_namespace_rejects_without_leaking_staged_entities() {
        let mut app = test_app();
        let before = app.world().entities().len();
        let proposal = ProposedChangeTransaction {
            transaction_id: 1,
            content: ProposedContentArray(vec![ProposedContentMessage::CreateEntities(
                ContentCreateEntities {
                    list: EntityList(vec![EntityID { id: 8u64 << 32 }]),
                },
            )]),
        };

        let failure = match StagedProposal::build(app.world_mut(), 7, &proposal) {
            Ok(_) => panic!("wrong-namespace proposal was accepted"),
            Err(failure) => failure,
        };
        assert_eq!(failure.index, 0);
        assert_eq!(app.world().entities().len(), before);
    }

    #[test]
    fn authority_adopts_proposed_buffer_mesh_and_native_component() {
        let mut app = test_app();
        let namespace = 4u64;
        let buffer_id = (namespace << 32) | 2;
        let mesh_id = (namespace << 32) | 3;
        let entity_id = (namespace << 32) | 4;
        let mut bytes = Vec::new();
        for position in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for value in position {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        let mut buffer_content = Vec::new();
        BufferAsset {
            flags: BufferAssetFlags::default(),
            source: BufferSource::Inline(generated::InlineContent(bytes.clone())),
        }
        .jaw_write(&mut buffer_content)
        .unwrap();
        let mut flags = generated::UncompressedFlags::default();
        flags.set_primitive_type(generated::PrimitiveType::Triangles);
        flags.set_format(generated::IndexFormat::None);
        let mut mesh_content = Vec::new();
        MeshAsset {
            view: BufferView {
                offset: 0,
                length: bytes.len() as u64,
                asset_id: BufferAssetID {
                    id: AssetID { id: buffer_id },
                },
            },
            vertex_count: 3,
            flags,
            bb_min: Default::default(),
            bb_max: generated::Vec3 {
                x: 1.0,
                y: 1.0,
                z: 0.0,
            },
            position: generated::PositionAttribute {
                common: generated::UncompressedAttribCommon {
                    view_byte_offset: 0,
                    vertex_stride: 12,
                },
                format: generated::PositionFormat::float3,
            },
            index: Default::default(),
            normal: Default::default(),
            tangent: Default::default(),
            uv_0: Default::default(),
            uv_1: Default::default(),
            joint_0: Default::default(),
            joint_1: Default::default(),
            weight_0: Default::default(),
            weight_1: Default::default(),
            morph_targets: generated::MorphTargetList(Vec::new()),
        }
        .jaw_write(&mut mesh_content)
        .unwrap();
        let mut component_content = Vec::new();
        EntityID { id: entity_id }
            .jaw_write(&mut component_content)
            .unwrap();
        MeshComponent {
            asset: MeshAssetID {
                id: AssetID { id: mesh_id },
            },
        }
        .jaw_write(&mut component_content)
        .unwrap();
        let asset_type = |identifier| AssetTypeID {
            extension: ExtensionID {
                id: generated::EXTENSION_CORE,
            },
            identifier,
        };
        let proposal = ProposedChangeTransaction {
            transaction_id: 9,
            content: ProposedContentArray(vec![
                ProposedContentMessage::ModifyAsset(ContentModifyAsset {
                    an_asset: AnAsset {
                        asset_type: asset_type(0),
                        asset_id: AssetID { id: buffer_id },
                    },
                    content: Content(buffer_content),
                }),
                ProposedContentMessage::ModifyAsset(ContentModifyAsset {
                    an_asset: AnAsset {
                        asset_type: asset_type(3),
                        asset_id: AssetID { id: mesh_id },
                    },
                    content: Content(mesh_content),
                }),
                ProposedContentMessage::CreateEntities(ContentCreateEntities {
                    list: EntityList(vec![EntityID { id: entity_id }]),
                }),
                ProposedContentMessage::ModifyComponents(ContentModifyComponents {
                    component: generated::ComponentTypeID {
                        extension: ExtensionID {
                            id: generated::EXTENSION_CORE,
                        },
                        identifier: 14,
                    },
                    count: 1,
                    content: Content(component_content),
                }),
            ]),
        };

        let staged = StagedProposal::build(app.world_mut(), namespace as u32, &proposal).unwrap();
        staged.commit(app.world_mut()).unwrap();

        let entity = app
            .world()
            .resource::<N2Entities>()
            .resolve(entity_id)
            .unwrap();
        let mesh_handle = app.world().get::<Mesh3d>(entity).unwrap().0.clone();
        assert!(
            app.world()
                .resource::<Assets<Mesh>>()
                .get(&mesh_handle)
                .is_some()
        );
        assert!(
            app.world()
                .resource::<N2AuthorityAssetState>()
                .assets
                .contains_key(&(MESH_ASSET_TYPE, mesh_id))
        );
        assert!(
            app.world()
                .resource::<CoreAssets>()
                .meshes
                .contains_raw(mesh_id)
        );
        app.update();
        let stats = app.world().resource::<N2TransactionStats>();
        assert_eq!(stats.asset_operations, 2);
        assert!(stats.modified_components >= 1);

        let replacement_buffer_id = (namespace << 32) | 5;
        let mut replacement_bytes = Vec::new();
        for position in [[0.0f32, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]] {
            for value in position {
                replacement_bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        let mut replacement_buffer = Vec::new();
        BufferAsset {
            flags: BufferAssetFlags::default(),
            source: BufferSource::Inline(generated::InlineContent(replacement_bytes.clone())),
        }
        .jaw_write(&mut replacement_buffer)
        .unwrap();
        let mut replacement_mesh = Vec::new();
        MeshAsset {
            view: BufferView {
                offset: 0,
                length: replacement_bytes.len() as u64,
                asset_id: BufferAssetID {
                    id: AssetID {
                        id: replacement_buffer_id,
                    },
                },
            },
            vertex_count: 3,
            flags,
            bb_min: Default::default(),
            bb_max: generated::Vec3 {
                x: 2.0,
                y: 2.0,
                z: 0.0,
            },
            position: generated::PositionAttribute {
                common: generated::UncompressedAttribCommon {
                    view_byte_offset: 0,
                    vertex_stride: 12,
                },
                format: generated::PositionFormat::float3,
            },
            index: Default::default(),
            normal: Default::default(),
            tangent: Default::default(),
            uv_0: Default::default(),
            uv_1: Default::default(),
            joint_0: Default::default(),
            joint_1: Default::default(),
            weight_0: Default::default(),
            weight_1: Default::default(),
            morph_targets: generated::MorphTargetList(Vec::new()),
        }
        .jaw_write(&mut replacement_mesh)
        .unwrap();
        let replacement = ProposedChangeTransaction {
            transaction_id: 10,
            content: ProposedContentArray(vec![
                ProposedContentMessage::ModifyAsset(ContentModifyAsset {
                    an_asset: AnAsset {
                        asset_type: asset_type(0),
                        asset_id: AssetID {
                            id: replacement_buffer_id,
                        },
                    },
                    content: Content(replacement_buffer),
                }),
                ProposedContentMessage::ModifyAsset(ContentModifyAsset {
                    an_asset: AnAsset {
                        asset_type: asset_type(3),
                        asset_id: AssetID { id: mesh_id },
                    },
                    content: Content(replacement_mesh),
                }),
            ]),
        };
        let staged =
            StagedProposal::build(app.world_mut(), namespace as u32, &replacement).unwrap();
        staged.commit(app.world_mut()).unwrap();
        let positions = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&mesh_handle)
            .unwrap()
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .unwrap();
        assert!(matches!(
            positions,
            bevy::mesh::VertexAttributeValues::Float32x3(values)
                if values[1] == [2.0, 0.0, 0.0]
        ));
        app.update();
        assert_eq!(
            app.world()
                .resource::<N2TransactionStats>()
                .asset_operations,
            2
        );
    }
}
