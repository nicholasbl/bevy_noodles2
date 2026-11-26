//! Symmetric peer-session state, ownership, and direct replication codecs.

use std::{io::Cursor, path::PathBuf, time::Instant};

use bevy::{
    asset::{Asset, AssetApp, Assets, Handle, UntypedAssetId, UntypedHandle},
    ecs::{
        error::{ContextExt, Result},
        schedule::{IntoScheduleConfigs, SystemSet},
    },
    platform::collections::{HashMap, HashSet},
    prelude::{App, Component, Entity, First, Plugin, Resource, World},
};

use crate::{
    asset::AssetTypeKey,
    component::{ComponentTypeKey, N2Publish},
    entity::{N2Entities, N2Entity},
    generated::{self, ContentMessage, EntityID, JawRead, JawWrite},
};

include!("types.rs");
include!("registry.rs");
include!("session.rs");
include!("tests.rs");
