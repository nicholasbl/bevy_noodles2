//! Required NOODLES2 Core extension types.
//!
//! These are protocol-level assets, not Bevy renderer assets. Conversion from
//! `bevy::render::mesh::Mesh`, `bevy::image::Image`, materials, and animation
//! clips can be layered on later without changing their wire identities.

use std::io::Cursor;

use bevy::{
    asset::{
        Asset, AssetApp, AssetEvent, AssetId, Assets, Handle, RenderAssetUsages, UntypedHandle,
    },
    ecs::{
        bail,
        change_detection::{DetectChanges, DetectChangesMut},
        error::{ContextExt, Result},
        message::MessageReader,
        query::With,
        schedule::IntoScheduleConfigs,
        system::SystemParam,
    },
    math::{Quat, Vec3 as BevyVec3},
    mesh::{Indices, Mesh, Mesh3d, VertexAttributeValues},
    platform::collections::{HashMap, HashSet},
    prelude::{
        App, ChildOf, Component, Entity, Name, Plugin, Query, Res, ResMut, Resource, Transform,
        Visibility, World,
    },
    reflect::TypePath,
    render::render_resource::PrimitiveTopology,
};
use bytes::Bytes;

use crate::{
    asset::{AssetTable, AssetTypeKey, N2Asset, N2AssetId},
    component::{
        ComponentTypeKey, N2Component, N2ComponentAppExt, N2ComponentProjection, N2Sync, N2SyncSet,
        NoN2Publish,
    },
    entity::N2Entities,
    extension::N2ExtensionRegistry,
    generated::{self, AssetID, EXTENSION_CORE, JawRead, JawWrite},
    oob::{OOBAssetResource, OOBPayload},
    peer::{
        IncomingAssetDecodeContext, IncomingDecodeContext, IncomingMirrorContext, N2IncomingAppExt,
        N2IncomingAsset, N2IncomingAssetAppExt, N2IncomingComponent, N2ReplicatedAssets,
        N2SessionPhase, N2SessionStatus, UpstreamEncodeContext, replicated_asset_id,
    },
};

// Re-export the generated value/layout types used by the public asset structs.
// The generated ID-bearing containers are intentionally not used here: typed
// Bevy handles represent those dependencies until wire encoding time.
pub use crate::generated::{
    AnimInterpolation, AnimationValueType, ComponentAnimTarget, EnvironmentFlags, ImageFlags,
    JointAttribute, MaybePBRMaterialExtended, MaybePBRMaterialExtendedFeatures, MorphTargetList,
    NormalAttribute, PBRMaterialBase, PBRMaterialBaseFeatures, PositionAttribute, TangentAttribute,
    UVAttribute, UncompressedFlags, UncompressedIndex, UnitQuaternion, Vec3, WeightAttribute,
};

pub const BUFFER_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 0);
pub const ENVIRONMENT_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 1);
pub const IMAGE_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 2);
pub const MESH_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 3);
pub const PBR_MATERIAL_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 4);
pub const ANIMATION_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 5);
pub const ANIM_SAMPLER_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 6);
pub const PBR_MATERIAL_FEATURE_SET_ASSET_TYPE: AssetTypeKey = AssetTypeKey::new(EXTENSION_CORE, 7);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BufferDownloadHint {
    #[default]
    Immediate,
    Defer,
}

mod canvas;
pub use canvas::{
    N2Canvas, N2CanvasHitBounds, N2CanvasImageBindings, N2CanvasWorldPlacement, N2PreferredCanvas,
    N2Svg, SVG_ASSET_TYPE,
};
mod text;
pub use text::{N2Billboard, N2Text};
mod registration;
pub use registration::{
    N2Geocoordinate, N2GeocoordinatePosition, N2GeographicOrigin, N2RegistrationPlugin,
    N2RegistrationPoses, N2WorldTag,
};

include!("types.rs");
include!("codecs.rs");
include!("render_assets.rs");
include!("texture_publication.rs");
include!("material_publication.rs");
include!("publication.rs");
include!("instances.rs");
include!("plugin.rs");
include!("tests.rs");
