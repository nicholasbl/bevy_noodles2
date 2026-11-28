use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use bevy::{
    asset::RenderAssetUsages,
    camera::{RenderTarget, primitives::Aabb},
    image::Image,
    prelude::*,
    render::{
        render_resource::TextureFormat,
        view::screenshot::{Screenshot, ScreenshotCaptured},
    },
    tasks::IoTaskPool,
};
use bevy_noodles2::prelude::{N2SessionClock, NoN2Publish};
use image::ImageFormat;
use serde_json::json;
use uuid::Uuid;

use crate::{
    AgentError, AgentResult, AgentState, Capture, Reply, require_live, resolve, transform_json,
};

pub(crate) struct PendingCapture {
    camera: Entity,
    target: Handle<Image>,
    screenshot: Option<Entity>,
    warmup: u8,
    deadline: Instant,
    reply: Reply,
    capture_id: Uuid,
    path: PathBuf,
    completed: Option<async_channel::Receiver<AgentResult>>,
}

pub(crate) fn start(
    world: &mut World,
    state: &mut AgentState,
    input: Capture,
    reply: Reply,
) -> Result<(), AgentError> {
    require_live(world)?;
    if !state.render || state.capture.is_some() {
        return Err(AgentError::unavailable(
            "Capture requires an available renderer",
        ));
    }
    let width = input.width.unwrap_or(1024);
    let height = input.height.unwrap_or(768);
    if !(64..=2048).contains(&width) || !(64..=2048).contains(&height) {
        return Err(AgentError::invalid(
            "Capture width and height must be in 64..=2048",
        ));
    }
    let mut pose = state.camera;
    if let Some(id) = input.focus_entity_id {
        let entity = resolve(world, id)?;
        let transform = world
            .get::<GlobalTransform>(entity)
            .ok_or_else(|| AgentError::invalid("Entity has no world transform"))?;
        let mut center = transform.translation();
        let mut radius = 1.0;
        if let Some(bounds) = world.get::<Aabb>(entity) {
            center = transform.transform_point(bounds.center.into());
            let scale = transform.affine().matrix3;
            let half = bounds.half_extents;
            radius = (scale.x_axis.abs() * half.x
                + scale.y_axis.abs() * half.y
                + scale.z_axis.abs() * half.z)
                .length()
                .max(0.05);
        }
        let direction = pose.back().as_vec3();
        let aspect = width as f32 / height as f32;
        let half_fov = std::f32::consts::FRAC_PI_8;
        let limiting_half_fov = half_fov.min((half_fov.tan() * aspect).atan());
        pose.translation = center + direction * (1.2 * radius / limiting_half_fov.sin());
        pose.look_at(center, Vec3::Y);
    }
    let mut image = Image::new_target_texture(width, height, TextureFormat::Rgba8UnormSrgb, None);
    image.asset_usage = RenderAssetUsages::RENDER_WORLD;
    let target = world.resource_mut::<Assets<Image>>().add(image);
    let camera = world
        .spawn((
            Camera3d::default(),
            RenderTarget::from(target.clone()),
            pose,
            NoN2Publish,
        ))
        .id();
    let capture_id = Uuid::new_v4();
    state.capture = Some(PendingCapture {
        camera,
        target,
        screenshot: None,
        warmup: 2,
        deadline: Instant::now() + Duration::from_secs(10),
        reply,
        capture_id,
        path: state.directory.join(format!("{capture_id}.png")),
        completed: None,
    });
    Ok(())
}

impl PendingCapture {
    pub(crate) fn poll(&mut self, world: &mut World) -> bool {
        if let Some(result) = self
            .completed
            .as_ref()
            .and_then(|receive| receive.try_recv().ok())
        {
            let _ = self.reply.try_send(result);
            self.cleanup(world);
            return true;
        }
        if self.reply.is_closed() || Instant::now() >= self.deadline {
            let _ = self
                .reply
                .try_send(Err(AgentError::unavailable("Capture timed out")));
            self.cleanup(world);
            return true;
        }
        if self.screenshot.is_some() {
            return false;
        }
        if self.warmup != 0 {
            self.warmup -= 1;
            return false;
        }
        let (send, receive) = async_channel::bounded(1);
        self.completed = Some(receive);
        let path = self.path.clone();
        let id = self.capture_id.to_string();
        let pose = world.get::<Transform>(self.camera).map(transform_json);
        let time = world.resource::<N2SessionClock>().seconds();
        self.screenshot = Some(
            world
                .spawn(Screenshot::image(self.target.clone()))
                .observe(move |event: On<ScreenshotCaptured>| {
                    let (image, path, id, pose, send) = (
                        event.image.clone(),
                        path.clone(),
                        id.clone(),
                        pose.clone(),
                        send.clone(),
                    );
                    IoTaskPool::get()
                        .spawn(async move {
                            let result = (|| {
                                let image =
                                    image.try_into_dynamic().map_err(AgentError::internal)?;
                                image
                                    .save_with_format(&path, ImageFormat::Png)
                                    .map_err(AgentError::internal)?;
                                Ok(json!({
                                    "id":id, "path":path, "mime_type":"image/png",
                                    "width":image.width(), "height":image.height(),
                                    "camera_pose":pose, "session_time":time,
                                }))
                            })();
                            let _ = send.try_send(result);
                        })
                        .detach();
                })
                .id(),
        );
        false
    }

    fn cleanup(&mut self, world: &mut World) {
        world.despawn(self.camera);
        if let Some(entity) = self.screenshot.take()
            && world.entities().contains(entity)
        {
            world.despawn(entity);
        }
    }
}
