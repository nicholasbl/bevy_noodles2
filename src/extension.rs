//! Session-wide extension negotiation.
//!
//! Live transactions are encoded once and broadcast unchanged, so every
//! accepted client must understand the same extension set.

use bevy::prelude::Resource;

#[derive(Resource, Default, Debug)]
pub struct N2ExtensionRegistry {
    extensions: Vec<u16>,
}

impl N2ExtensionRegistry {
    /// Registers one extension in numeric order. Registration is idempotent so
    /// plugin composition does not make the advertised set order-dependent.
    pub fn register(&mut self, extension: u16) {
        match self.extensions.binary_search(&extension) {
            Ok(_) => {}
            Err(index) => self.extensions.insert(index, extension),
        }
    }

    pub fn contains(&self, extension: u16) -> bool {
        self.extensions.binary_search(&extension).is_ok()
    }

    pub fn extensions(&self) -> impl ExactSizeIterator<Item = u16> + '_ {
        self.extensions.iter().copied()
    }

    pub(crate) fn supports_all(&self, offered: impl IntoIterator<Item = u16>) -> bool {
        let mut offered: Vec<_> = offered.into_iter().collect();
        offered.sort_unstable();
        offered.dedup();
        self.extensions
            .iter()
            .all(|required| offered.binary_search(required).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_the_complete_session_extension_set() {
        let mut registry = N2ExtensionRegistry::default();
        registry.register(1);
        registry.register(0);

        assert_eq!(registry.extensions().collect::<Vec<_>>(), [0, 1]);
        assert!(registry.supports_all([1, 0, 7]));
        assert!(!registry.supports_all([0]));
    }
}
