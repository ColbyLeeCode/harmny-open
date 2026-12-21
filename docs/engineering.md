# Engineering Harmny

What has to stay online for a group of friends to meet again tomorrow? Harmny separates the answer into three lifetimes.

| Lifetime | Where the state lives | What happens when it ends |
| --- | --- | --- |
| Profile | Identity keys, saved groups, credentials and local chat on one device | Losing the profile can mean losing access. A new profile has a different identity. |
| Signaling process | In-memory directory, pending invitations and session coordination | Restarting the service clears transient state. Saved memberships remain on clients. |
| Voice session | A participant's selective forwarding unit (SFU) and negotiated media connections | The host releases the forwarding work when the session ends. Another participant can host the next call. |

## Following a voice frame

The [capture path](../crates/audio/src/capture.rs) mixes input channels down to mono and resamples to 48 kHz when needed. A 20 ms frame holds 960 samples. The [voice pipeline](../crates/audio/src/voice_pipeline.rs) processes microphone input before Opus encoding. The [desktop voice engine](../crates/gui/src/voice_engine.rs) coordinates frame protection, WebRTC and playback.

The [SFU](../crates/sfu/src/lib.rs) forwards individual streams. That lets each listener adjust one person's volume locally. With three people speaking, each stream has two other listeners. As the room grows, the host has to send more copies, and each listener has more audio to decode. Small groups are the design target.

## Why an invitation can work while audio fails

The invitation takes a client to a signaling server. The client's WebRTC connection to the call host needs its own working network path. A successful directory request proves only that the HTTP endpoint is reachable. On a LAN, start with a reachable server address and check whether peers can exchange UDP directly. A TURN relay can provide another media path.

## When the host leaves

The [signaling handlers](../crates/signaling/src/ws.rs) can promote a standby and notify the other participants. Each client then needs to establish a working session with the new host. There can be an audible gap.

Two connections can shut down in a different order than they opened. For example, the old host's bridge may close after the replacement has already registered for the same channel. Cleanup compares the sender with the active sender while holding the [state write lock](../crates/signaling/src/state.rs). This keeps delayed cleanup from deleting the new session. The [migration tests](../crates/signaling/tests/migration.rs) cover both the signaling messages and the stale connection case.

## Where to start

Use the [crate map](architecture.md) to locate a component and the [test guide](testing.md) to distinguish automated coverage from hardware checks. See the [security notes](../SECURITY.md) for the limits of the trust model.
