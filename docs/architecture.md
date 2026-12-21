# Inside Harmny

A group is a saved identity and collection of channels. A call is a temporary session within one channel. This distinction lets a group come back to the same room without operating an always-on voice host.

![Signaling and audio paths for a three-person call](architecture.svg)

Read about [the engineering decisions](engineering.md) or [reproduce the handoff tests](testing.md).

| Component | Responsibility |
| --- | --- |
| [Desktop](../crates/gui/src/) | Iced views, voice engine, device settings, local chat and session recovery |
| [Identity](../crates/identity/src/) | Profile keys, group credentials, invitation signatures, delegation and revocation |
| [Signaling](../crates/signaling/src/) | In-memory directory, WebSocket coordination, invitation redemption and host selection |
| [SFU](../crates/sfu/src/) | Participant-hosted media forwarding |
| [Transport](../crates/transport/src/) | WebRTC, connectivity checks, relay support and jitter buffering |
| [Audio](../crates/audio/src/) | Device capture, resampling, signal processing, Opus and playback |
| [Encryption](../crates/e2ee/src/) | Frame protection, key management and identity verification |
| [Protocol](../crates/protocol/src/) | Shared protocol constants and versioning |

## Following a call

Start at the desktop [voice engine](../crates/gui/src/voice_engine.rs). Clients contact the signaling service to establish a session. The chosen host starts an SFU and the other participants negotiate media paths. Direct connections are preferred where available. Signaling messages coordinate a change of host if necessary, which can briefly interrupt the call.

The server keeps transient state in memory. A server restart loses that state, including active session information. Profile keys and saved memberships live on each device. Treat local files and invitation URLs as private.

## Building a distribution

No release workflow is included. The updater is inactive by default. A distributor can supply all three build-time variables in a release build. Set `HARMNY_UPDATE_OWNER` and `HARMNY_UPDATE_REPO` for the distribution's GitHub release repository and `HARMNY_UPDATE_PUBLIC_KEY` to the base64 public key line from its Minisign public key file. Never embed a signing secret. See [updater.rs](../crates/gui/src/updater.rs) for artifact names and verification.
