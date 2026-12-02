# NOODLES2 Rust guest template

Copy this directory to start a guest. Edit `src/lib.rs` to change its behavior
and extend `src/abi.rs` as needed. The crate has its own Cargo workspace and
builds a WebAssembly Core 1.0 module with stable Rust.

## Build

Run from the repository root.

```sh
rustup target add wasm32v1-none
cargo build --locked --manifest-path wasm-guest/Cargo.toml --target wasm32v1-none --release
```

The resulting module is `wasm-guest/target/wasm32v1-none/release/noodles_toggle_guest.wasm`.
Publish those raw bytes through `N2BufferPublisher`, then provision an
`N2CodeAsset` and reference it from an `N2CodeInstance`.

## Bind the example

Give the declaration an entity binding named `target` for the object to hide
and one named `toggle` for a `PeerLocal` Toggle parameter. Subscribe to exactly
one event, the Local event referenced by the parameter's `on_change` binding.
The guest reads the effective value during initialization and after that event.
A true value hides the target subtree on the executing viewer. A false value
removes the guest's visibility override.

The guest exports `noodles_init` and `noodles_on_event`. The ABI helpers use
fixed-size buffers and implement the wire records this example needs. Callback
errors are returned to the host, which seals the instance for the session.

## Verify with Bevy

After building the module, run from the repository root.

```sh
cargo test --test code_session rust_guest_toggles_visibility -- --ignored
```

The test publishes the compiled file, toggles visibility on one viewer, and
checks that a second viewer stays unaffected. It also checks that restarting
execution reads the viewer's current toggle value.
