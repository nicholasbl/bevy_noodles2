use bevy::prelude::Result;

pub(crate) fn log_task(res: Result<()>) {
    if let Err(e) = res {
        bevy::log::warn!("Task failed: {e}");
    }
}
