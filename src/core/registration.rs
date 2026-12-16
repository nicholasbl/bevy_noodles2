//! Core physical anchor declarations and optional peer-local placement.

use std::io::Cursor;

use bevy::{
    ecs::{bail, change_detection::Tick, error::Result},
    math::{DMat3, DVec3, Isometry3d},
    platform::collections::{HashMap, HashSet},
    prelude::*,
    transform::TransformSystems,
};

use super::{CoreAssets, IMAGE_ASSET_TYPE, N2Buffer, N2ChildOf, N2Image};
use crate::{
    animation::AnimationPresentation,
    asset::N2AssetId,
    component::{ComponentTypeKey, N2Component, N2ComponentAppExt},
    generated::{self as wire, JawRead, JawWrite},
    peer::{
        IncomingDecodeContext, IncomingMirrorContext, N2IncomingAppExt, N2IncomingComponent,
        N2ReplicatedAssets, UpstreamEncodeContext,
    },
};

const CRS84: &str = "OGC:CRS84";
const CRS84H: &str = "OGC:CRS84h";

/// The ordinates of a geographic anchor, in its declared CRS axis order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum N2GeocoordinatePosition {
    TwoDimensional([f64; 2]),
    ThreeDimensional([f64; 3]),
}

/// Geographic registration of a scene root. Its position is independent of the
/// root's authored local transform.
#[derive(Component, Clone, Debug, PartialEq)]
#[require(Transform)]
pub struct N2Geocoordinate(wire::GeocoordinateComponent);

impl N2Geocoordinate {
    /// Longitude and latitude in degrees, with height unspecified.
    pub fn crs84(longitude: f64, latitude: f64) -> Result<Self> {
        Self::new(
            CRS84,
            N2GeocoordinatePosition::TwoDimensional([longitude, latitude]),
        )
    }

    /// Longitude and latitude in degrees, with ellipsoidal height in meters.
    pub fn crs84h(longitude: f64, latitude: f64, height_meters: f64) -> Result<Self> {
        Self::new(
            CRS84H,
            N2GeocoordinatePosition::ThreeDimensional([longitude, latitude, height_meters]),
        )
    }

    /// Declare coordinates in a published CRS, using its axis order and units.
    pub fn new(crs: &str, position: N2GeocoordinatePosition) -> Result<Self> {
        if !valid_coordinate(crs, position) {
            bail!("invalid geocoordinate CRS or position");
        }
        let position = match position {
            N2GeocoordinatePosition::TwoDimensional([first, second]) => {
                wire::GeocoordinatePosition::TwoDimensional(wire::Geocoordinate2D { first, second })
            }
            N2GeocoordinatePosition::ThreeDimensional([first, second, third]) => {
                wire::GeocoordinatePosition::ThreeDimensional(wire::Geocoordinate3D {
                    first,
                    second,
                    third,
                })
            }
        };
        Ok(Self(wire::GeocoordinateComponent {
            crs: wire::GeocoordinateCRS(crs.as_bytes().to_vec()),
            position,
        }))
    }

    /// The CRS identifier. Invalid UTF-8 received from a peer yields `None`.
    pub fn crs(&self) -> Option<&str> {
        std::str::from_utf8(&self.0.crs.0).ok()
    }

    pub fn position(&self) -> N2GeocoordinatePosition {
        match self.0.position {
            wire::GeocoordinatePosition::TwoDimensional(p) => {
                N2GeocoordinatePosition::TwoDimensional([p.first, p.second])
            }
            wire::GeocoordinatePosition::ThreeDimensional(p) => {
                N2GeocoordinatePosition::ThreeDimensional([p.first, p.second, p.third])
            }
        }
    }

    /// Whether the declaration is well-formed. A well-formed CRS may still
    /// require an application-specific resolver.
    pub fn is_valid(&self) -> bool {
        self.crs()
            .is_some_and(|crs| valid_coordinate(crs, self.position()))
    }
}

fn valid_coordinate(crs: &str, position: N2GeocoordinatePosition) -> bool {
    if crs.is_empty() || crs.len() > usize::from(u8::MAX) {
        return false;
    }
    let (coordinates, correct_dimension): (&[f64], _) = match &position {
        N2GeocoordinatePosition::TwoDimensional(values) => (values, crs != CRS84H),
        N2GeocoordinatePosition::ThreeDimensional(values) => (values, crs != CRS84),
    };
    coordinates.iter().all(|value| value.is_finite())
        && correct_dimension
        && (!matches!(crs, CRS84 | CRS84H)
            || ((-180.0..=180.0).contains(&coordinates[0])
                && (-90.0..=90.0).contains(&coordinates[1])))
}

/// Physical registration of a scene root against an image. Its anchor frame is
/// centered on the full image, with +X right, +Y up and +Z out of the visible face.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
#[require(Transform)]
pub struct N2WorldTag(wire::WorldTagComponent);

impl N2WorldTag {
    pub fn new(image: N2AssetId<N2Image>, width_meters: f32, height_meters: f32) -> Result<Self> {
        let tag = Self(wire::WorldTagComponent {
            image: wire::ImageAssetID {
                id: wire::AssetID { id: image.raw() },
            },
            width_meters,
            height_meters,
        });
        if !tag.is_valid() {
            bail!("world tag requires a shared image and finite, positive dimensions");
        }
        Ok(tag)
    }

    pub fn image(&self) -> N2AssetId<N2Image> {
        N2AssetId::from_raw(self.0.image.id.id)
    }

    /// Width and height of the full physical reference image, in meters.
    pub fn size_meters(&self) -> Vec2 {
        Vec2::new(self.0.width_meters, self.0.height_meters)
    }

    pub fn is_valid(&self) -> bool {
        let size = self.size_meters();
        (self.image().raw() >> 32) as u32 != wire::LOCAL_ALLOCATOR
            && size.is_finite()
            && size.min_element() > 0.0
    }

    /// Access the current encoded reference image from a local or replicated
    /// declaration. Image trackers should apply the encoded display orientation.
    pub fn reference_image<'a>(&self, world: &'a World) -> Option<&'a [u8]> {
        self.reference_bytes(
            world.get_resource()?,
            world.get_resource()?,
            world.get_resource()?,
            world.get_resource()?,
        )
    }

    fn reference_bytes<'a>(
        &self,
        core: &CoreAssets,
        replicated: &N2ReplicatedAssets,
        images: &Assets<N2Image>,
        buffers: &'a Assets<N2Buffer>,
    ) -> Option<&'a [u8]> {
        let raw = self.image().raw();
        let id = core
            .images
            .storage_id(raw)
            .or_else(|| replicated.storage_id(IMAGE_ASSET_TYPE, raw))?;
        let image = images.get(id)?;
        let start = usize::try_from(image.view.offset).ok()?;
        let end = start.checked_add(usize::try_from(image.view.length).ok()?)?;
        buffers.get(&image.view.buffer)?.bytes().get(start..end)
    }
}

// Keep structurally decodable declarations intact across peers. Semantic
// validation belongs to the authoring constructors and optional placement.
macro_rules! registration_component {
    ($ty:ty, $wire:ident, $id:ident) => {
        impl N2Component for $ty {
            const TYPE: ComponentTypeKey = ComponentTypeKey::new(wire::EXTENSION_CORE, wire::$id);

            fn encode(&self, _: &World, output: &mut Vec<u8>) -> Result<()> {
                self.0.jaw_write(output)?;
                Ok(())
            }
        }

        impl N2IncomingComponent for $ty {
            type Component = Self;
            const TYPE: ComponentTypeKey = <Self as N2Component>::TYPE;

            fn decode(reader: &mut Cursor<&[u8]>, _: &IncomingDecodeContext<'_>) -> Result<Self> {
                Ok(Self(wire::$wire::jaw_read(reader)?))
            }

            fn mirror(source: &Self, _: &IncomingMirrorContext<'_>) -> Result<Self> {
                Ok(source.clone())
            }

            fn encode_upstream(
                source: &Self,
                _: &UpstreamEncodeContext<'_>,
                output: &mut Vec<u8>,
            ) -> Result<()> {
                source.0.jaw_write(output)?;
                Ok(())
            }
        }
    };
}

registration_component!(
    N2Geocoordinate,
    GeocoordinateComponent,
    CORE_COMP_GEOCOORDINATE
);
registration_component!(N2WorldTag, WorldTagComponent, CORE_COMP_WORLD_TAG);

pub(super) fn install(app: &mut App) {
    app.register_n2_component::<N2Geocoordinate>()
        .register_n2_incoming_component::<N2Geocoordinate>()
        .register_n2_component::<N2WorldTag>()
        .register_n2_incoming_component::<N2WorldTag>();
}

/// Peer-local WGS 84 origin for automatic placement of CRS84h anchors.
/// World +X is east, +Y is up, and -Z is north at the origin.
#[derive(Resource, Clone, Copy, Debug)]
pub struct N2GeographicOrigin {
    ecef: DVec3,
    basis: DMat3,
}

impl N2GeographicOrigin {
    pub fn new(longitude: f64, latitude: f64, height_meters: f64) -> Result<Self> {
        N2Geocoordinate::crs84h(longitude, latitude, height_meters)?;
        let (ecef, basis) = geographic_frame(longitude, latitude, height_meters);
        Ok(Self { ecef, basis })
    }

    /// Resolve a CRS84h anchor relative to this origin. For 2D CRS84, supply
    /// a usable ellipsoidal height by constructing a CRS84h coordinate first.
    pub fn resolve(&self, coordinate: &N2Geocoordinate) -> Option<Isometry3d> {
        if coordinate.crs()? != CRS84H || !coordinate.is_valid() {
            return None;
        }
        let N2GeocoordinatePosition::ThreeDimensional([longitude, latitude, height]) =
            coordinate.position()
        else {
            return None;
        };
        let (ecef, basis) = geographic_frame(longitude, latitude, height);
        let world_from_ecef = self.basis.transpose();
        let translation = (world_from_ecef * (ecef - self.ecef)).as_vec3();
        let rotation = world_from_ecef * basis;
        let rotation = Quat::from_mat3(&Mat3::from_cols(
            rotation.x_axis.as_vec3(),
            rotation.y_axis.as_vec3(),
            rotation.z_axis.as_vec3(),
        ))
        .normalize();
        translation
            .is_finite()
            .then(|| Isometry3d::new(translation, rotation))
    }
}

fn geographic_frame(longitude: f64, latitude: f64, height: f64) -> (DVec3, DMat3) {
    const SEMI_MAJOR_AXIS: f64 = 6_378_137.0;
    const FLATTENING: f64 = 1.0 / 298.257_223_563;
    const ECCENTRICITY_SQUARED: f64 = FLATTENING * (2.0 - FLATTENING);

    let (sin_lon, cos_lon) = longitude.to_radians().sin_cos();
    let (sin_lat, cos_lat) = latitude.to_radians().sin_cos();
    let radius = SEMI_MAJOR_AXIS / (1.0 - ECCENTRICITY_SQUARED * sin_lat * sin_lat).sqrt();
    let up = DVec3::new(cos_lat * cos_lon, cos_lat * sin_lon, sin_lat);
    let ecef = (radius + height) * up - DVec3::Z * (radius * ECCENTRICITY_SQUARED * sin_lat);
    let east = DVec3::new(-sin_lon, cos_lon, 0.0);
    (ecef, DMat3::from_cols(east, up, east.cross(up)))
}

/// Placement poses submitted by local tracking or custom CRS systems. Submit
/// current poses each frame from `Update`. The presentation plugin consumes
/// them in `PostUpdate`, so a lost anchor returns to ordinary scene placement.
#[derive(Resource, Default)]
pub struct N2RegistrationPoses(HashMap<Entity, Isometry3d>);

impl N2RegistrationPoses {
    /// Set a world-from-anchor pose based on the current declaration and, for
    /// a world tag, its current reference image. The pose is local to this peer.
    pub fn set(&mut self, root: Entity, world_from_anchor: Isometry3d) {
        self.0.insert(root, world_from_anchor);
    }
}

/// Apply registered root poses to Bevy's spatial presentation. Add this
/// alongside `N2Plugin` and Bevy's `TransformPlugin` (included in DefaultPlugins).
/// Insert an `N2GeographicOrigin` for WGS 84 or submit `N2RegistrationPoses`
/// from an application resolver or image tracker.
pub struct N2RegistrationPlugin;

impl Plugin for N2RegistrationPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<N2RegistrationPoses>()
            .init_resource::<Placement>()
            .add_systems(
                PostUpdate,
                ensure_registration_transforms.before(AnimationPresentation::Apply),
            )
            .add_systems(
                PostUpdate,
                apply_placement
                    .after(AnimationPresentation::Apply)
                    .before(TransformSystems::Propagate),
            )
            .add_systems(
                PostUpdate,
                restore_transform
                    .after(TransformSystems::Propagate)
                    .before(AnimationPresentation::Restore),
            );
    }
}

#[derive(Resource, Default)]
struct Placement {
    applied: HashSet<Entity>,
    previous: HashSet<Entity>,
    restore: Vec<(Entity, Transform, Tick)>,
}

fn ensure_registration_transforms(
    mut commands: Commands,
    entities: Query<
        Entity,
        (
            Without<Transform>,
            Or<(With<N2Geocoordinate>, With<N2WorldTag>)>,
        ),
    >,
) {
    // A peer can explicitly remove its authored transform after registering.
    for entity in &entities {
        commands.entity(entity).insert(Transform::IDENTITY);
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_placement(
    mut poses: ResMut<N2RegistrationPoses>,
    origin: Option<Res<N2GeographicOrigin>>,
    core: Res<CoreAssets>,
    replicated: Res<N2ReplicatedAssets>,
    images: Res<Assets<N2Image>>,
    buffers: Res<Assets<N2Buffer>>,
    mut placement: ResMut<Placement>,
    roots: Query<
        (Entity, Option<&N2Geocoordinate>, Option<&N2WorldTag>),
        (
            Without<ChildOf>,
            Without<N2ChildOf>,
            Or<(With<N2Geocoordinate>, With<N2WorldTag>)>,
        ),
    >,
    mut transforms: Query<&mut Transform>,
) {
    let Placement {
        applied,
        previous,
        restore,
    } = &mut *placement;
    std::mem::swap(applied, previous);
    for (entity, geographic, tag) in &roots {
        let custom = poses.0.remove(&entity);
        let pose = match (geographic, tag) {
            (Some(coordinate), None) if coordinate.is_valid() => {
                custom.or_else(|| origin.as_ref()?.resolve(coordinate))
            }
            (None, Some(tag)) if tag.is_valid() => custom.filter(|_| {
                tag.reference_bytes(&core, &replicated, &images, &buffers)
                    .is_some_and(|bytes| !bytes.is_empty())
            }),
            _ => None,
        };
        let Some(pose) =
            pose.filter(|pose| pose.translation.is_finite() && pose.rotation.is_normalized())
        else {
            continue;
        };
        let Ok(mut transform) = transforms.get_mut(entity) else {
            continue;
        };
        let anchor = Transform {
            translation: pose.translation.into(),
            rotation: pose.rotation,
            scale: Vec3::ONE,
        };
        restore.push((entity, *transform, transform.last_changed()));
        *transform = anchor.mul_transform(*transform);
        previous.remove(&entity);
        applied.insert(entity);
    }
    poses.0.clear();
    // Propagate ordinary placement once after a pose disappears.
    for entity in previous.drain() {
        if let Ok(mut transform) = transforms.get_mut(entity) {
            restore.push((entity, *transform, transform.last_changed()));
            transform.set_changed();
        }
    }
}

fn restore_transform(mut transforms: Query<&mut Transform>, mut placement: ResMut<Placement>) {
    for (entity, authored, tick) in placement.restore.drain(..) {
        if let Ok(mut transform) = transforms.get_mut(entity) {
            *transform.bypass_change_detection() = authored;
            transform.set_last_changed(tick);
        }
    }
}
