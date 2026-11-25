//! Content-addressed out-of-band payload storage.
//!
//! A strong `Handle<OOBPayload>` retained by the publishing asset keeps its
//! bytes fetchable. Routing those bytes over an OOB link is transport work.

use bevy::{
    asset::{Asset, AssetApp, AssetId, Assets, Handle},
    platform::collections::HashMap,
    prelude::{App, Plugin, Resource},
    reflect::TypePath,
};
use bytes::Bytes;
use dashmap::DashMap;
use sha2::{Digest, Sha256};
use std::sync::{Arc, Weak};

use crate::generated::{OOBContent, SHA256Digest};

#[derive(Asset, TypePath, Clone)]
pub(crate) struct OOBPayload(pub(crate) Arc<Bytes>);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct OOBContentKey {
    pub(crate) byte_size: u64,
    pub(crate) sha256: [u8; 32],
}

impl From<&OOBContent> for OOBContentKey {
    fn from(content: &OOBContent) -> Self {
        Self {
            byte_size: content.byte_size,
            sha256: content.sha256.0,
        }
    }
}

#[derive(Resource, Clone, Default)]
pub(crate) struct OOBAssetResource {
    payloads: HashMap<OOBContentKey, AssetId<OOBPayload>>,
    shared: Arc<DashMap<OOBContentKey, Weak<Bytes>>>,
}

impl OOBAssetResource {
    pub(crate) fn is_enabled(&self) -> bool {
        true
    }

    pub(crate) fn publish(
        &mut self,
        payloads: &mut Assets<OOBPayload>,
        bytes: Bytes,
    ) -> bevy::ecs::error::Result<(OOBContent, Handle<OOBPayload>)> {
        let byte_size = u64::try_from(bytes.len())?;
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        let bytes = Arc::new(bytes);
        let handle = payloads.add(OOBPayload(bytes.clone()));
        let content = OOBContent {
            byte_size,
            sha256: SHA256Digest(digest),
        };
        self.payloads.insert((&content).into(), handle.id());
        self.shared
            .insert((&content).into(), Arc::downgrade(&bytes));
        Ok((content, handle))
    }

    pub(crate) fn get(
        &self,
        payloads: &mut Assets<OOBPayload>,
        content: &OOBContent,
    ) -> Option<(Handle<OOBPayload>, Bytes)> {
        let key = OOBContentKey::from(content);
        let id = *self.payloads.get(&key)?;
        let bytes = payloads.get(id)?.0.clone();
        let handle = payloads.get_strong_handle(id)?;
        Some((handle, bytes.as_ref().clone()))
    }

    pub(crate) fn contains(&self, payloads: &Assets<OOBPayload>, content: &OOBContent) -> bool {
        self.payloads
            .get(&OOBContentKey::from(content))
            .is_some_and(|id| payloads.contains(*id))
    }

    pub(crate) fn insert_verified(
        &mut self,
        payloads: &mut Assets<OOBPayload>,
        content: &OOBContent,
        bytes: Bytes,
    ) -> bevy::ecs::error::Result<Handle<OOBPayload>> {
        if u64::try_from(bytes.len())? != content.byte_size {
            return Err("OOB payload length does not match its content address".into());
        }
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        if digest != content.sha256.0 {
            return Err("OOB payload SHA-256 does not match its content address".into());
        }
        if let Some((handle, _)) = self.get(payloads, content) {
            return Ok(handle);
        }
        let bytes = Arc::new(bytes);
        let handle = payloads.add(OOBPayload(bytes.clone()));
        self.payloads.insert(content.into(), handle.id());
        self.shared.insert(content.into(), Arc::downgrade(&bytes));
        Ok(handle)
    }

    pub(crate) fn shared(&self) -> Arc<DashMap<OOBContentKey, Weak<Bytes>>> {
        self.shared.clone()
    }
}

pub(crate) struct OOBAssetPlugin;

impl OOBAssetPlugin {
    pub(crate) fn default_all() -> Self {
        Self
    }
}

impl Plugin for OOBAssetPlugin {
    fn build(&self, app: &mut App) {
        app.init_asset::<OOBPayload>()
            .init_resource::<OOBAssetResource>();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetched_payloads_require_exact_length_and_digest() {
        let mut cache = OOBAssetResource::default();
        let mut assets = Assets::<OOBPayload>::default();
        let bytes = Bytes::from_static(b"noodles");
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        let content = OOBContent {
            byte_size: bytes.len() as u64,
            sha256: SHA256Digest(digest),
        };

        let handle = cache
            .insert_verified(&mut assets, &content, bytes.clone())
            .unwrap();
        assert_eq!(assets.get(&handle).unwrap().0.as_ref(), &bytes);

        let wrong_length = OOBContent {
            byte_size: content.byte_size + 1,
            sha256: content.sha256,
        };
        assert!(
            cache
                .insert_verified(&mut assets, &wrong_length, Bytes::from_static(b"noodles"))
                .is_err()
        );

        let wrong_digest = OOBContent {
            byte_size: content.byte_size,
            sha256: SHA256Digest([0; 32]),
        };
        assert!(
            cache
                .insert_verified(&mut assets, &wrong_digest, Bytes::from_static(b"noodles"))
                .is_err()
        );

        let shared = cache.shared();
        let key = OOBContentKey::from(&content);
        let id = handle.id();
        drop(handle);
        drop(assets.remove(id));
        assert!(shared.get(&key).unwrap().value().upgrade().is_none());
    }
}
