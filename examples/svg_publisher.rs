//! Publish SVG canvases for a NOODLES2 browser or desktop peer.
#[path = "common/network_args.rs"]
mod network_args;
#[path = "common/transport.rs"]
mod transport;

use std::{io::Cursor, time::Duration};

use bevy::{
    app::{ScheduleRunnerPlugin, TerminalCtrlCHandlerPlugin},
    ecs::{error::Result, system::RunSystemOnce},
    log::{LogPlugin, info},
    prelude::*,
};
use bevy_noodles2::{
    core::BufferSlice,
    generated::{
        ImageAddressMode, ImageFilterMode, ImageFlagsUnpack, ImageSamplerBorderColor, ImageSemantic,
    },
    prelude::*,
};

const INLINE_SVG: &str = r##"
<svg xmlns="http://www.w3.org/2000/svg" viewBox="-12 -6 240 120" width="320" height="90">
  <rect x="-12" y="-6" width="240" height="120" rx="18" fill="#142a49"/>
  <path d="M14 86L58 10 102 86Z" fill="#73d6aa"/>
  <circle cx="156" cy="54" r="36" fill="#ffe27d"/>
  <path d="M146 39V69L174 54Z" fill="#142a49"/>
</svg>
"##;

const BUFFERED_SVG: &str = r##"
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 120">
  <rect width="240" height="120" rx="18" fill="#312246"/>
  <defs><clipPath id="badge"><circle cx="60" cy="60" r="42"/></clipPath></defs>
  <image href="noodles-image:badge" x="18" y="18" width="84" height="84" clip-path="url(#badge)"/>
  <path d="M118 40H216M118 60H198M118 80H208" stroke="#ffb5df" stroke-width="6" stroke-linecap="round"/>
</svg>
"##;

fn main() -> std::result::Result<(), String> {
    let (transport, _) = transport::from_args(std::env::args_os().skip(1), false)?;
    App::new()
        .insert_resource(N2SessionRole::Bookkeeper)
        .insert_resource(N2PeerIdentity {
            name: "NOODLES2 SVG publisher".into(),
            ..default()
        })
        .add_plugins(MinimalPlugins.set(ScheduleRunnerPlugin::run_loop(Duration::from_millis(16))))
        .add_plugins((
            LogPlugin::default(),
            TerminalCtrlCHandlerPlugin,
            AssetPlugin::default(),
            N2Plugin,
            transport,
        ))
        .add_systems(Startup, publish_canvases)
        .add_systems(Update, log_canvases)
        .run();
    Ok(())
}

fn publish_canvases(world: &mut World) -> Result<()> {
    let bitmap = image::RgbaImage::from_fn(24, 24, |x, y| {
        if (x / 6 + y / 6) % 2 == 0 {
            image::Rgba([255, 175, 113, 255])
        } else {
            image::Rgba([173, 142, 242, 255])
        }
    });
    let mut png = Cursor::new(Vec::new());
    bitmap.write_to(&mut png, image::ImageFormat::Png)?;
    let png = png.into_inner();
    let png_offset = BUFFERED_SVG.len() as u64;
    let png_length = png.len() as u64;
    let mut payload = BUFFERED_SVG.as_bytes().to_vec();
    payload.extend(png);
    let payload = bytes::Bytes::from(payload);
    let buffer = world
        .run_system_once::<_, Result<N2AssetId<N2Buffer>>, _>(
            move |mut publisher: N2BufferPublisher| {
                publisher.provision(
                    N2Buffer::new(payload.clone(), BufferClass::Generic)
                        .with_delivery(BufferDelivery::OutOfBand),
                )
            },
        )
        .expect("canvas buffer publisher is available")?;
    let (svg, badge) = world.resource_scope(|world, mut core: Mut<CoreAssets>| -> Result<_> {
        let buffer_handle = core
            .buffers
            .resolve(&mut world.resource_mut::<Assets<N2Buffer>>(), buffer)
            .expect("new SVG example buffer");
        let badge = core.images.provision(
            &mut world.resource_mut::<Assets<N2Image>>(),
            N2Image {
                view: BufferSlice {
                    buffer: buffer_handle,
                    offset: png_offset,
                    length: png_length,
                },
                flags: ImageFlagsUnpack {
                    border_color: ImageSamplerBorderColor::TransparentBlack,
                    address_mode_u: ImageAddressMode::ClampToEdge,
                    address_mode_v: ImageAddressMode::ClampToEdge,
                    address_mode_w: ImageAddressMode::ClampToEdge,
                    mag_filter: ImageFilterMode::Linear,
                    min_filter: ImageFilterMode::Linear,
                    mipmap_filter: ImageFilterMode::Nearest,
                    semantic: ImageSemantic::SRGB,
                }
                .into(),
            },
        )?;
        let svg = core.svgs.provision(
            &mut world.resource_mut::<Assets<N2Svg>>(),
            N2Svg::from_buffer(buffer, 0, png_offset),
        )?;
        Ok((svg, badge))
    })?;
    world.spawn((
        Name::new("Inline SVG"),
        Transform::from_xyz(-2.1, 0.0, 0.0),
        N2Canvas::inline(INLINE_SVG.as_bytes()),
        N2CanvasWorldPlacement::new(1.0 / 120.0),
    ));
    world.spawn((
        Name::new("Buffer-backed SVG with PNG binding"),
        Transform::from_xyz(0.1, 0.0, 0.0),
        N2Canvas::asset(svg),
        N2CanvasWorldPlacement::new(1.0 / 120.0),
        N2CanvasImageBindings::new([("badge", badge)]),
    ));
    Ok(())
}

fn log_canvases(canvases: Query<&Name, Added<N2Canvas>>) {
    for name in &canvases {
        info!("Canvas available: {name}");
    }
}
