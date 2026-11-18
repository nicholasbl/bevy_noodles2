pub mod asset;
pub(crate) mod connectivity;
#[allow(
    unused,
    non_upper_case_globals,
    non_camel_case_types,
    clippy::unnecessary_fallible_conversions,
    clippy::non_canonical_clone_impl,
    clippy::redundant_locals,
    clippy::upper_case_acronyms,
    clippy::enum_variant_names
)]
mod generated;
pub(crate) mod incoming;
pub(crate) mod oob;
pub(crate) mod utility;

use bevy::prelude::*;

pub struct N2Plugin;

impl Plugin for N2Plugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(asset::N2AssetPlugin);
        app.add_plugins(oob::OOBAssetPlugin::default_all());
        app.add_plugins(connectivity::ConnectivityPlugin::default_all());
        app.add_plugins(incoming::CodecPlugin);
    }
}

#[derive(Resource)]
pub(crate) struct SessionInformation {
    pub(crate) name: String,
    pub(crate) icon: bytes::Bytes,
}
