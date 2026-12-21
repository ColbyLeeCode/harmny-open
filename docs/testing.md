# Release checks

Record the revision, OS, Rust version and result for each run. Use disposable profiles. Keep actual invites, keys, chat logs and network addresses private.

## Clean checkout

Follow the [prerequisites](../README.md#try-it-locally). On Windows, use a short path and the MSVC toolchain. On macOS, verify the native desktop build and allow microphone access when testing voice. Start with no build directory and leave the optional server environment variables unset.

```sh
rustc -Vv
cargo fmt --all -- --check
cargo build --locked --workspace
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets
```

Run `cargo audit` with a current advisory database and review warnings separately. Compare `cargo metadata --locked --format-version 1` with the [license inventory](dependencies.md). Raw metadata includes local paths and should stay out of the repository.

| Focused check | What it exercises |
| --- | --- |
| `cargo test --locked -p rip-gui key_prompt_is_reactive_and_cancellable` | Home, rejected key, empty submit and cancel |
| `cargo test --locked -p rip-gui --test webrtc` | Two local UDP peers negotiate an audio connection through str0m |
| `cargo test --locked -p rip-gui --test media_loopback` | Synthetic Opus frames encrypted, sent over UDP and decoded in each direction |
| `cargo test --locked -p rip-signaling --test migration` | WebSocket handoff, guest rejoin, session termination and delayed host cleanup |

The negotiation and frame tests run separately. Neither uses physical audio devices. For Docker, [start the container](self-hosting.md#optional-container) with the native service stopped. Expect HTTP 200 and `[]` at `http://127.0.0.1:8080/api/groups` on a fresh server. Stop it after checking.

## Desktop and LAN acceptance

1. Run the [local walkthrough](../README.md#try-it-locally) with fresh profiles. Confirm the default service needs no key. Check that a message arrives and saved group membership survives reopening the profile.
2. Follow [LAN setup](self-hosting.md#two-computers-on-a-trusted-lan) on computers A and B. Keep signaling running independently of the desktop apps. Use headphones. Leave TURN unset for the direct test.
3. Have A create a new group, join general first and invite B. Check that the invite works once. Have each person read a different phrase and confirm what the other heard. Check mute, unmute and per-speaker volume. Record any dropouts and the connection state in Stats.
4. Add a third profile with a new invitation, on B if needed. Keep two guests connected so they can verify audio after A leaves. Confirm a standby is available. Close only the hosting client. Record whether the remaining clients reconnect, how long audio pauses and whether both can speak again. Rejoin A and check for duplicates.
5. Leave all clients, reopen the group and start a new call. Verify saved membership and two-way audio. Repeat with a separate TURN configuration if relay support is being evaluated.
