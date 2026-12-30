# bevy_noodles2

`bevy_noodles2` connects Bevy 0.20 apps through NOODLES2 sessions. Peers can publish and receive scene entities, transforms, meshes, and materials, as well as exchange events, make RPC calls, and work with shared parameters and session-timed animations. The crate provides `N2Plugin` for session integration and `N2TransportPlugin` for TCP and WebSocket connections.

## Run your first example

Run the commands from the repository root with a current stable Rust toolchain and a graphical desktop. On Ubuntu, install the same system libraries used by CI.

```sh
sudo apt-get install libasound2-dev libudev-dev libwayland-dev
```

Start the publisher in one terminal and leave it running.

```sh
cargo run --example simple_mesh_publisher
```

Open a second terminal in the same directory and start the viewer.

```sh
cargo run --example scene_client
```

Both windows should show a red sphere, a green cube, and a blue cone. In the viewer, right-drag to orbit, middle-drag to pan, and scroll to zoom.

## Orzo desktop viewer

Run `cargo run -p orzo` to browse LAN sessions or enter an address. With the
publisher above running, `cargo run -p orzo -- 127.0.0.1:51000` opens the scene
directly. Try `cargo run -p orzo -- --demo` for a local GPU instancing demo.
See [Orzo](orzo/README.md) for controls, current limitations and design notes.

## Host an empty session

Run `headless_host` to start a Bookkeeper without a window or demo geometry.
Peers can join, publish their own content, and see what other peers publish.

```sh
cargo run --example headless_host
cargo run --example gltf_client -- tests/fixtures/hierarchy.gltf
```

Run the client in a second terminal. To let peers on other machines join and
discover the host, start it with `-- --bind-host 0.0.0.0 --advertise`.

## Connect a web client

Every example host starts both TCP and WebSocket listeners on `127.0.0.1` by default. On the same machine, point a NOODLES2 web client at `ws://127.0.0.1:53000/main`. WebSocket asset transfers use port `53001` and path `/oob`.

The defaults fall within the recommended ranges of `51000–52999` for raw TCP and `53000–54999` for WebSocket. [NOODLES2 port recommendations](https://github.com/InsightCenterNoodles/Noodles2#recommended-listener-ports)

| Listener | Default port | Host option |
| --- | ---: | --- |
| TCP main | `51000` | `--tcp-port PORT` |
| TCP asset transfer | `51001` | `--tcp-oob-port PORT` |
| WebSocket main | `53000` | `--ws-port PORT` |
| WebSocket asset transfer | `53001` | `--ws-oob-port PORT` |

To use a different TCP main port, pass `--tcp-port PORT` to the host and `--connect-port PORT` to the desktop client. Clients learn the asset transfer ports from the host. Pass `0` for an asset transfer port to let the operating system assign it.

## Connect from another machine

Pass `--bind-host 0.0.0.0` to any example host to listen on all IPv4 interfaces. From another machine, pass the host machine's IP address or hostname to `--connect-host`. For example, if the publisher is at `192.168.1.10`, run these commands on the host and client machines respectively.

```sh
cargo run --example simple_mesh_publisher -- --bind-host 0.0.0.0
cargo run --example scene_client -- --connect-host 192.168.1.10
```

For a web client, use `ws://192.168.1.10:53000/main`. Stop the current host before starting another one on the same ports.

### Find a peer on the LAN

Add `--advertise` to a host listening on a LAN interface. The public display
name defaults to `N2PeerIdentity.name`. You can override it and add a short
public description.

```sh
cargo run --example simple_mesh_publisher -- --bind-host 0.0.0.0 --advertise --display-name "Demo scene" --description "Lighting review"
cargo run --example scene_client -- --list-peers
cargo run --example scene_client -- --discover "Demo scene"
```

Discovery uses Bonjour-compatible DNS-SD on the local network. The list shows
the full service name, which you can also pass to `--discover`. Demos that
support `--join` accept `--join --discover NAME`. Use a direct address when
multicast is unavailable.

In your own app, call `N2TransportPlugin::advertise(N2DiscoverySettings::default())`
to publish a DNS-SD instance for each reachable TCP and WebSocket main listener.
The instances share the service type `_noodles2._tcp.local.` and advertise
their actual bound ports. TCP instances use `transport=tcp`. WebSocket
instances use `transport=ws` and `path=/main`. The desktop examples
discover TCP instances. Asset endpoints are negotiated during the connection
handshake. To advertise only the first reachable TCP listener, use
`advertise_tcp`. On macOS, browse both transports with
`dns-sd -B _noodles2._tcp local`.
Run `cargo test --lib lan_discovery_joins_and_withdraws_a_session -- --ignored`
on a multicast-capable network to check discovery, joining, and withdrawal.

## Physical registration

Attach one registration component to a scene root. All session peers receive
the declaration. Use a Bevy `Transform` on the root to offset its content within
the anchor frame.

```rust
commands.spawn((
    N2Geocoordinate::crs84h(-104.9903, 39.7392, 1610.0)?,
    Transform::from_xyz(0.0, 1.0, 0.0),
));

// reference_image is a published N2AssetId<N2Image> for the full printed image.
commands.spawn(N2WorldTag::new(reference_image, 0.20, 0.15)?);
```

Add `N2RegistrationPlugin` alongside `N2Plugin` and Bevy's `DefaultPlugins`
to apply anchors to the local scene. Insert an
`N2GeographicOrigin::new(longitude, latitude, ellipsoidal_height)?` resource
to place 3D WGS 84 anchors in a local east-up-south frame. For 2D WGS 84,
applications can supply a height. For world tags, pass
`N2WorldTag::reference_image(world)` and `size_meters()` to your tracker.
Submit each current world-from-anchor pose with
`N2RegistrationPoses::set(entity, pose)` during `Update`. When tracking
stops reporting a pose, the root returns to ordinary scene placement.

## Scene examples

| Example | What it demonstrates |
| --- | --- |
| [`simple_mesh_publisher`](examples/simple_mesh_publisher.rs) | Hosts a session and publishes meshes and materials created in Bevy. |
| [`scene_client`](examples/scene_client.rs) | Joins a publisher and renders the replicated scene with a local orbit camera. |
| [`gltf_publisher`](examples/gltf_publisher.rs) | Hosts a session and publishes scenes loaded from `.gltf` or `.glb` files. Start `scene_client` to view them. |
| [`gltf_client`](examples/gltf_client.rs) | Joins a running publisher, views its scene, and publishes its own imported models back to the session. It uses the same camera controls as `scene_client`. |

Both glTF examples take one or more file paths after Cargo's `--`. Pass `--bind-host HOST` to the publisher or `--connect-host HOST` to the client before the file paths. Use the included fixture to try either direction from the repository root.

```sh
# Host with an imported model, then run scene_client in a second terminal.
cargo run --example gltf_publisher -- tests/fixtures/hierarchy.gltf

# With simple_mesh_publisher running as host, join and publish a model.
cargo run --example gltf_client -- tests/fixtures/hierarchy.gltf
```

Models keep their authored coordinates. Scroll to zoom out or pan in the client to bring the fixture’s triangle into view. Keep any external buffers and textures at the paths referenced by the glTF file. The examples replicate static triangle meshes with solid colors or sRGB RGBA8 base-color textures.

## Explicit instancing

`N2Plugin` installs the explicit instance renderer. Spawn a batch with a
shared mesh and material, and use `pack_instance` to give each instance a
local transform and UV offset and scale.

```rust
use bevy::prelude::*;
use bevy_noodles2::prelude::{InstanceList, InstanceMaterial3d, pack_instance};

fn spawn_batch(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let instances = [-1.0, 1.0]
        .map(|x| pack_instance(Vec3::X * x, Quat::IDENTITY, Vec3::ONE, Vec2::ZERO, Vec2::ONE));
    commands.spawn((
        Mesh3d(meshes.add(Cuboid::default())),
        InstanceMaterial3d(materials.add(Color::srgb(0.2, 0.6, 0.9))),
        InstanceList::new(instances.to_vec()),
        Transform::default(),
    ));
}
```

The entity transform places the whole batch. List edits replicate through the
Core buffer system, which transfers large lists out of band when available.
The crate publishes the spec's `FullFloat` layout and receives both
`FullFloat` and quantized `Reduced` lists. Use opaque or alpha-masked materials
with the forward renderer.

## SVG canvases

Run the SVG example host and serve the Fusilli browser client from its checkout.

```sh
cargo run --example svg_publisher
```

In the Fusilli checkout, run `./scripts/serve.sh` and open
<http://127.0.0.1:8000>. In Fusilli, open **Session** and connect to `ws://127.0.0.1:53000/main`.
The left panel uses inline SVG. The right panel loads an SVG asset over the
WebSocket asset channel and uses `noodles-image:badge` for its checkerboard.
Drop an SVG file into Fusilli to publish a canvas back into the Bevy session.
The host logs its name, and `scene_client` can join the same session to view it.

Use `N2Canvas::inline` for documents up to 65,535 bytes or publish an `N2Svg`
backed by a Core buffer. Set `N2CanvasWorldPlacement` to render a world-space
panel. A finite, positive SVG `viewBox` determines its aspect ratio, and its
lower-left corner maps to the entity's local origin. `N2CanvasImageBindings`
maps names to Core PNG or JPEG assets.

## World-space text

Spawn an `N2Text` to replicate a label. The height sets the nominal font em in
local scene units, and the entity's origin sits at the left edge of the first
baseline.

```rust
use bevy::prelude::*;
use bevy_noodles2::prelude::*;

fn spawn_label(mut commands: Commands) {
    commands.spawn((
        N2Text::new("Entrance\nLevel 1", 0.15, Color::WHITE),
        Transform::from_xyz(0.0, 1.5, 0.0),
        N2Billboard::YAxisOnly,
    ));
}
```

Use `N2Billboard::FaceCamera` to match the view camera's orientation, or omit
the billboard to place the lettering in the entity's local XY plane. Peers
with Bevy's text plugin bake the lettering into a local texture. Headless
peers can publish and relay labels.

## Native Wasm guests

Start with the [standalone Rust guest template](wasm-guest/README.md) to build
a `.wasm` module and try it with the Bevy host.

Core Code assets and instance declarations replicate through `N2Plugin`.
Publish the module bytes through `N2BufferPublisher`, provision an
`N2CodeAsset` in `CoreAssets::code`, and attach an `N2CodeInstance` with
named bindings and exact event subscriptions to a shared entity.

Native execution is enabled by default. Set `N2CodeSettings::enabled` to
`false` to stop local instances while continuing to replicate Code. Build with
`--no-default-features` for a relay without Wasmtime. A failed declaration
stays sealed on that peer for the rest of the session.

The first native milestone supports ready buffers, peer-local toggle values,
local guest entities and inline buffers, and guest name, checkpoint, and
visibility-override components. Deferred buffer callbacks are a later
milestone. Run `cargo test --test code_session` to exercise the toggle,
late-join snapshots, and trap cleanup across three local peers.

## Interactive examples

Start an example in one terminal with `cargo run --example NAME`. In a second terminal, join with `cargo run --example NAME -- --join`. Replace `NAME` in both commands with the same example from the table. To run on separate machines, append `-- --bind-host 0.0.0.0` to the host command and `--connect-host HOST` after `--join` on the client.

| Example | What to try |
| --- | --- |
| [`event_pulse`](examples/event_pulse.rs) | Press **Space** in either window. The indicator flashes on both peers and identifies the sender, demonstrating session events. |
| [`transform_proposal`](examples/transform_proposal.rs) | Hold the **arrow keys** in the client to move the preview and propose a position for the green cube. The host clamps the cube’s position. Release the keys to withdraw the proposal. |
| [`global_spacing`](examples/global_spacing.rs) | Press **Up** or **Down** in the client to propose a new value for the shared spacing parameter. The host applies it within the allowed range and moves the shapes on both peers. |
| [`rpc_recolor`](examples/rpc_recolor.rs) | Press **R** in the client to call the host’s recolor endpoint. The sphere changes color on both peers and the client displays the RPC result. |
| [`looping_animation`](examples/looping_animation.rs) | Let the red sphere animate on the host before joining. The client picks up the loop at its current phase using the shared session clock. |

## Agent peer

The [companion crate](agent/README.md) lets a local tool runner inspect and
capture the replicated scene, propose parameter edits, and save notes. The
[optional MCP adapter](agent/README.md#connect-an-mcp-host) exposes those tools to
an agent host.

## Run the tests

```sh
cargo test --workspace --all-targets
```
