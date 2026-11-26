# Native Bevy audio

- Decode supported NOODLES2 audio buffer slices into Bevy audio assets.
- Map audio source state to playback, seeking, looping, and spatial attenuation.
- Synchronize playback with the session clock and account for payloads that arrive after the intended start time.
- Add implicit publication for native Bevy audio players and honor `NoN2Publish`.

# Typed NOODLES2 values

- Add derive macros for converting Rust structs to and from generated `Any` values. Use them for typed RPC arguments, results, and event payloads.
- Define the struct field encoding and report decoding errors with field names. Cover nested structs, optional fields, and round trips in tests.
