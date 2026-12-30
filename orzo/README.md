# Orzo

Orzo is a native Bevy and egui viewer for NOODLES2. Start the launcher from
the workspace root with `cargo run -p orzo`. **Find on LAN** browses for
advertised TCP peers for two seconds. You can also open a viewer directly.

```sh
cargo run -p orzo -- 127.0.0.1:51000
cargo run -p orzo -- ws://127.0.0.1:53000/main
cargo run -p orzo -- --demo
```

The demo draws two spiral arms, each a batch of 500,000 cubes sharing one
mesh. It uses the library's explicit instance renderer. It runs locally
without opening network listeners. FPS includes window presentation and UI
work. It measures the whole application, not GPU execution time.

Each viewer runs in a separate process with its own session and asset cache.
Expand the upper-left connection pill to see the address and asset transfers.
The download icon pulses while assets or their records are pending.
**Disconnect** leaves the last scene available for offline inspection.
**Reconnect** starts a fresh viewer and closes this one. You can edit the
address first to switch hosts. The launcher remembers the six most
recent addresses in `~/.orzo-recent`, excluding URLs with query strings.
Use trusted peers on a private network. Both transports here are plaintext.
Orzo disables execution of replicated Wasm code.

## Controls

| Input | Action |
| --- | --- |
| Left click | Select a regular mesh |
| Right drag | Orbit |
| Middle drag | Pan |
| Scroll | Zoom |
| Hold right button and use WASD or Q/E | Fly or move down/up |
| F | Frame the selected mesh or fit the scene |
| Fit scene | Resume automatic framing as meshes arrive |

The floating panel starts at the upper right. Drag its header to move it or
drag an edge to adjust the width. **Inspector** combines the searchable object
tree with details for the selection. Select an instance batch to inspect its
count and frame its bounds. Individual instances have no picking support yet.
**Parameters** shows global controls, the selected object's controls, and RPCs.

The bottom pill contains **Fit scene**, **View** for camera controls and
statistics, **Peers** for the roster, **Rendering**, and a panel toggle. On
narrow windows, hover over the icons to see their names. Rendering controls
adjust the background, MSAA, key and fill intensity, light direction and key
light warmth. **Reset lighting** restores the viewer defaults. These changes
stay local to this window.

### Workshop lighting

Open **Rendering** and enable **Workshop IBL** to light the scene with the
diffuse and specular cubemaps in `orzo/assets/ibl/`. Orzo loads the pair on
demand (112 MiB on disk). Adjust **Intensity** and **Rotation** independently
of the key and fill lights. Set both direct lights to zero to isolate the
environment lighting. The viewport background stays unchanged. Turning off
the override restores the previous environment. **Reset lighting** also
resets the key and fill controls.

For a standalone installation, copy `orzo/assets/ibl/` to `assets/ibl/`
beside the executable. Keep the filenames `workshop_diffuse.ktx2` and
`workshop_specular.ktx2`. The files are optional for viewing without IBL.

## Interactive sessions

Start one publisher from the workspace root and open Orzo in a second terminal
with `cargo run -p orzo -- 127.0.0.1:51000`. Each publisher uses the same ports,
so stop it before starting the next one.

| Publisher | Try in Orzo |
| --- | --- |
| `cargo run --example global_spacing` | Drag **Scene spacing** in **Parameters** to reposition the shapes. |
| `cargo run --example rpc_recolor` | Choose **Recolor** in **Parameters** under **Remote actions** and watch the sphere change color. |
| `cargo run --example transform_proposal` | Select **Green cube**, drag a colored handle or edit X/Z, then choose **Apply**. Y stays locked. |

Orzo displays global parameter roots and the selected entity's root. Ranges,
numbers, toggles, modes and choices send proposals as you edit. Peer-local
toggles stay on this viewer. Buttons can invoke RPCs or emit events. Date/time
values and list structure are read-only.

Transform controls follow the publisher's Core interaction components. Add
`N2InteractionPlugin` alongside `N2Plugin` to register those components.
Translation handles require interaction bounds. The inspector also supports
rotation and scale when advertised. Edits are relative to the parent. Reset
or Escape discards the preview. The owner decides whether to apply a proposal.
Orzo withdraws pending proposals when the owner updates the value, when you
leave the relevant tab, hide the panel, or after five seconds. Withdrawing cannot undo an
accepted edit.

RPC forms use the endpoint's argument hints. Enter vectors, quaternions and
decimal bytes as comma-separated values. Type IDs take the extension and
identifier, with an additional asset ID for asset references. Arrays and maps
use JSON with string keys. The inspector shows the latest streamed value or
terminal result and allows one outstanding call at a time. Cancellation is
advisory.

## Next steps and protocol questions

File publication and richer data visualization are natural next steps.
The current interaction controls use the existing protocol.

Use a desktop publisher and Fusilli viewer to test future extensions together.

- For large scatter plots, determine whether peers need the source columns,
  rendered batches, or both. Test a late join and a peer that only understands
  Core meshes and instances.
- For picking, decide how a selection survives batch reordering or replacement.
  An instance index alone only identifies a slot in one version of a batch.
- For volumes, prototype local rendering first. Measure the cost of full
  transfers and partial updates before specifying chunking, scalar formats,
  spacing and transfer functions.

Keep local presentation choices independent of shared visualization state.

## Fonts and icons

Orzo embeds [Inter](fonts/Inter-LICENSE) and [Fira Mono](fonts/FiraMono-LICENSE)
from the cosmic-text 0.19.0 font bundle, and [Font Awesome Free Solid
7.2.0](fonts/fa_solid_7.LICENSE.txt) from Fusilli. The original font files
are in `fonts/`. Run `orzo --font-licenses` to print the bundled copyright
notices and SIL Open Font License terms.
