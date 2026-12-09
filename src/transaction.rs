//! Allocation-conscious content-batch and snapshot serialization.

use std::io::Write;

use bevy::{
    asset::Assets,
    ecs::{
        error::{ContextExt, Result},
        schedule::IntoScheduleConfigs,
    },
    prelude::{App, Plugin, World},
};

use crate::{
    audio::{AudioAssets, N2Audio},
    code::N2CodeAsset,
    component::{N2BatchStats, N2ComponentRegistry, N2Sync, N2SyncSet, TransactionScratch},
    core::{
        CoreAssets, N2AnimSampler, N2Animation, N2Buffer, N2Environment, N2Image, N2Mesh,
        N2PbrMaterial, N2PbrMaterialFeatureSet, N2Svg,
    },
    generated::{JawWrite, NodeID},
    peer::{N2OutboundFrame, N2OutboundQueue, N2SessionPhase, N2SessionStatus},
};

pub struct N2TransactionPlugin;

impl Plugin for N2TransactionPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(N2Sync, serialize_and_queue.in_set(N2SyncSet::Send));
    }
}

fn serialize_and_queue(world: &mut World) -> Result<()> {
    let status = *world.resource::<N2SessionStatus>();
    let Some(origin) = status
        .local_node
        .filter(|_| status.phase == N2SessionPhase::Live)
    else {
        *world.resource_mut::<N2BatchStats>() = N2BatchStats::default();
        return Ok(());
    };

    let mut scratch = world
        .remove_resource::<TransactionScratch>()
        .expect("transaction scratch is initialized");
    let asset_operation_count = pending_asset_operation_count(world);
    if scratch.is_empty() && asset_operation_count == 0 {
        *world.resource_mut::<N2BatchStats>() = N2BatchStats::default();
        world.insert_resource(scratch);
        return Ok(());
    }

    let result = encode_content_batch(world, &scratch, origin, asset_operation_count);
    let bytes = match result {
        Ok(bytes) => bytes,
        Err(error) => {
            world.insert_resource(scratch);
            return Err(error);
        }
    };
    let stats = N2BatchStats {
        emitted: true,
        asset_operations: asset_operation_count,
        created_entities: scratch.created_entities.len(),
        modified_components: scratch
            .components
            .iter()
            .map(|b| b.modified_count as usize)
            .sum(),
        removed_components: scratch.components.iter().map(|b| b.removed.len()).sum(),
        deleted_entities: scratch.deleted_entities.len(),
    };
    scratch.clear_after_send();
    commit_asset_operations(world);
    world.insert_resource(scratch);
    *world.resource_mut::<N2BatchStats>() = stats;
    world
        .resource_mut::<N2OutboundQueue>()
        .push(N2OutboundFrame::broadcast(bytes));
    Ok(())
}

fn encode_content_batch(
    world: &World,
    scratch: &TransactionScratch,
    origin: u32,
    asset_operation_count: usize,
) -> Result<Vec<u8>> {
    let operation_count = asset_operation_count
        + usize::from(!scratch.created_entities.is_empty())
        + usize::from(!scratch.deleted_entities.is_empty())
        + scratch
            .components
            .iter()
            .map(|batch| {
                usize::from(!batch.removed.is_empty()) + usize::from(batch.modified_count != 0)
            })
            .sum::<usize>();

    let mut output = Vec::new();
    // MainSequenceMessage::ContentBatch
    9u8.jaw_write(&mut output)?;
    NodeID { id: origin }.jaw_write(&mut output)?;
    u32::try_from(operation_count)
        .context("counting content operations")?
        .jaw_write(&mut output)?;
    if !scratch.created_entities.is_empty() {
        0u8.jaw_write(&mut output)?;
        write_entity_list(&scratch.created_entities, &mut output)?;
    }
    encode_asset_modifies(world, &mut output)?;
    for batch in &scratch.components {
        if !batch.removed.is_empty() {
            3u8.jaw_write(&mut output)?;
            batch.component.to_wire().jaw_write(&mut output)?;
            write_entity_list(&batch.removed, &mut output)?;
        }
    }
    for batch in &scratch.components {
        if batch.modified_count != 0 {
            2u8.jaw_write(&mut output)?;
            batch.component.to_wire().jaw_write(&mut output)?;
            batch.modified_count.jaw_write(&mut output)?;
            u32::try_from(batch.modified_content.len())
                .context("encoding component content length")?
                .jaw_write(&mut output)?;
            output.write_all(&batch.modified_content)?;
        }
    }
    if !scratch.deleted_entities.is_empty() {
        1u8.jaw_write(&mut output)?;
        write_entity_list(&scratch.deleted_entities, &mut output)?;
    }
    encode_asset_deletes(world, &mut output)?;
    Ok(output)
}

fn pending_asset_operation_count(world: &World) -> usize {
    world
        .get_resource::<CoreAssets>()
        .map_or(0, CoreAssets::pending_operation_count)
        + world
            .get_resource::<AudioAssets>()
            .map_or(0, AudioAssets::pending_operation_count)
}

fn encode_asset_modifies(world: &World, output: &mut Vec<u8>) -> Result<()> {
    let Some(core) = world.get_resource::<CoreAssets>() else {
        return Ok(());
    };
    macro_rules! encode {
        ($table:expr, $asset:ty) => {
            $table.encode_pending_modifies(
                world
                    .get_resource::<Assets<$asset>>()
                    .context("asset storage is not initialized")?,
                world,
                output,
            )?;
        };
    }
    encode!(core.buffers, N2Buffer);
    encode!(core.code, N2CodeAsset);
    encode!(core.svgs, N2Svg);
    encode!(core.pbr_material_feature_sets, N2PbrMaterialFeatureSet);
    encode!(core.images, N2Image);
    encode!(core.meshes, N2Mesh);
    encode!(core.anim_samplers, N2AnimSampler);
    if let Some(audio) = world.get_resource::<AudioAssets>() {
        encode!(audio.audio, N2Audio);
    }
    encode!(core.environments, N2Environment);
    encode!(core.pbr_materials, N2PbrMaterial);
    encode!(core.animations, N2Animation);
    Ok(())
}

fn encode_asset_deletes(world: &World, output: &mut Vec<u8>) -> Result<()> {
    let Some(core) = world.get_resource::<CoreAssets>() else {
        return Ok(());
    };
    core.animations.encode_pending_deletes(output)?;
    core.pbr_materials.encode_pending_deletes(output)?;
    core.environments.encode_pending_deletes(output)?;
    if let Some(audio) = world.get_resource::<AudioAssets>() {
        audio.audio.encode_pending_deletes(output)?;
    }
    core.anim_samplers.encode_pending_deletes(output)?;
    core.meshes.encode_pending_deletes(output)?;
    core.images.encode_pending_deletes(output)?;
    core.pbr_material_feature_sets
        .encode_pending_deletes(output)?;
    core.code.encode_pending_deletes(output)?;
    core.svgs.encode_pending_deletes(output)?;
    core.buffers.encode_pending_deletes(output)?;
    Ok(())
}

fn commit_asset_operations(world: &mut World) {
    if let Some(mut core) = world.get_resource_mut::<CoreAssets>() {
        core.commit_pending();
    }
    if let Some(mut audio) = world.get_resource_mut::<AudioAssets>() {
        audio.commit_pending();
    }
}

/// Encodes current authoritative state as one `SnapshotBatch`.
pub(crate) fn encode_snapshot_batch(world: &World) -> Result<Option<Vec<u8>>> {
    let mut operation_count = snapshot_asset_operation_count(world)?;
    let mut output = Vec::new();
    // MainSequenceMessage::SnapshotBatch
    7u8.jaw_write(&mut output)?;
    let count_offset = output.len();
    0u32.jaw_write(&mut output)?;
    let entities = world.resource::<crate::entity::N2Entities>();
    if entities.live_count() != 0 {
        0u8.jaw_write(&mut output)?;
        u32::try_from(entities.live_count())?.jaw_write(&mut output)?;
        for (_, id) in entities.live_entities() {
            id.to_wire().jaw_write(&mut output)?;
        }
        operation_count += 1;
    }
    encode_snapshot_asset_modifies(world, &mut output)?;
    for registration in &world.resource::<N2ComponentRegistry>().registrations {
        let operation_offset = output.len();
        2u8.jaw_write(&mut output)?;
        registration.key.to_wire().jaw_write(&mut output)?;
        let component_count_offset = output.len();
        0u32.jaw_write(&mut output)?;
        let byte_count_offset = output.len();
        0u32.jaw_write(&mut output)?;
        let content_offset = output.len();
        let mut component_count = 0u32;
        for (entity, id) in entities.live_entities() {
            if !registration.contains(world, entity) {
                continue;
            }
            let entry_offset = output.len();
            id.to_wire().jaw_write(&mut output)?;
            // Use the current estimate for the joining peer's clock anchor.
            // Periodic ContentBatches still publish only the owner's samples.
            let clock_sample = (id.to_bits() == 0
                && registration.key.identifier == crate::generated::CORE_COMP_SESSION_TIME
                && registration.key.extension == crate::generated::EXTENSION_CORE)
                .then(|| world.resource::<crate::peer::N2SessionClock>().seconds())
                .flatten();
            let encoded = if let Some(session_time) = clock_sample {
                crate::generated::SessionTimeComponent { session_time }.jaw_write(&mut output)?;
                true
            } else {
                registration.encode(world, entity, &mut output)?
            };
            if encoded {
                component_count += 1;
            } else {
                output.truncate(entry_offset);
            }
        }
        if component_count == 0 {
            output.truncate(operation_offset);
            continue;
        }
        output[component_count_offset..byte_count_offset]
            .copy_from_slice(&component_count.to_le_bytes());
        let byte_count = u32::try_from(output.len() - content_offset)?;
        output[byte_count_offset..content_offset].copy_from_slice(&byte_count.to_le_bytes());
        operation_count += 1;
    }
    if operation_count == 0 {
        return Ok(None);
    }
    output[count_offset..count_offset + 4]
        .copy_from_slice(&u32::try_from(operation_count)?.to_le_bytes());
    Ok(Some(output))
}

fn snapshot_asset_operation_count(world: &World) -> Result<usize> {
    let Some(core) = world.get_resource::<CoreAssets>() else {
        return Ok(0);
    };
    macro_rules! count {
        ($table:expr, $asset:ty) => {
            $table.snapshot_operation_count(
                world
                    .get_resource::<Assets<$asset>>()
                    .context("asset storage is not initialized")?,
            )
        };
    }
    let mut count = count!(core.buffers, N2Buffer)
        + count!(core.code, N2CodeAsset)
        + count!(core.svgs, N2Svg)
        + count!(core.pbr_material_feature_sets, N2PbrMaterialFeatureSet)
        + count!(core.images, N2Image)
        + count!(core.meshes, N2Mesh)
        + count!(core.anim_samplers, N2AnimSampler)
        + count!(core.environments, N2Environment)
        + count!(core.pbr_materials, N2PbrMaterial)
        + count!(core.animations, N2Animation);
    if let Some(audio) = world.get_resource::<AudioAssets>() {
        count += count!(audio.audio, N2Audio);
    }
    count += crate::peer::replicated_asset_snapshot_count(world);
    Ok(count)
}

fn encode_snapshot_asset_modifies(world: &World, output: &mut Vec<u8>) -> Result<()> {
    let Some(core) = world.get_resource::<CoreAssets>() else {
        return Ok(());
    };
    macro_rules! encode {
        ($table:expr, $asset:ty) => {
            $table.encode_snapshot_modifies(
                world
                    .get_resource::<Assets<$asset>>()
                    .context("asset storage is not initialized")?,
                world,
                output,
            )?;
        };
    }
    encode!(core.buffers, N2Buffer);
    encode!(core.code, N2CodeAsset);
    encode!(core.svgs, N2Svg);
    encode!(core.pbr_material_feature_sets, N2PbrMaterialFeatureSet);
    encode!(core.images, N2Image);
    encode!(core.meshes, N2Mesh);
    encode!(core.anim_samplers, N2AnimSampler);
    if let Some(audio) = world.get_resource::<AudioAssets>() {
        encode!(audio.audio, N2Audio);
    }
    encode!(core.environments, N2Environment);
    encode!(core.pbr_materials, N2PbrMaterial);
    encode!(core.animations, N2Animation);
    crate::peer::encode_replicated_asset_snapshot(world, output)?;
    Ok(())
}

fn write_entity_list(entities: &[crate::entity::N2Entity], output: &mut Vec<u8>) -> Result<()> {
    u32::try_from(entities.len())?.jaw_write(output)?;
    for entity in entities {
        entity.to_wire().jaw_write(output)?;
    }
    Ok(())
}
