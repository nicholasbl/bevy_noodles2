pub mod asset;
pub mod audio;
pub mod component;
pub mod core;
pub mod entity;
pub mod extension;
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
pub mod generated;
pub(crate) mod oob;
pub mod peer;
pub mod peer_transport;
pub mod transaction;
pub(crate) mod utility;

use bevy::prelude::*;

pub struct N2Plugin;

impl Plugin for N2Plugin {
    fn build(&self, app: &mut App) {
        app.add_plugins((
            component::N2ComponentPlugin,
            peer::N2PeerPlugin,
            transaction::N2TransactionPlugin,
            core::CorePlugin,
            audio::AudioPlugin,
        ));
        app.add_plugins(oob::OOBAssetPlugin::default_all());
    }
}

#[derive(Resource)]
pub(crate) struct SessionInformation {
    pub(crate) name: String,
    pub(crate) icon: bytes::Bytes,
}
