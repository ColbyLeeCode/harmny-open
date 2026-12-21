# Roadmap and known limitations

Harmny is an experimental desktop app for small groups. These are priorities for testing and development, with no release dates attached.

## Before the first public release

- Verify a fresh macOS checkout, microphone access and playback. Run the [two-computer checklist](docs/testing.md) on a trusted LAN, including host departure with two listeners still connected.
- Review [dependency warnings](THIRD_PARTY.md), confirm the intended source and asset licenses, and prepare notices for any binaries distributed separately.
- Review profile storage, invitation trust and key exchange. Scope access keys to individual signaling servers. For now, use separate test profiles per server operator.

## Reliability work

- Distinguish signaling, media negotiation and audio device failures in the desktop UI. A working invite can still lead to a silent call.
- Measure time to first audio, interruptions during host changes and host upload use as more people join. Test direct and relayed connections separately.
- Exercise server restarts, expired invites and interrupted joins. The signaling directory is in memory and saved group membership depends on local profile files.

## Distribution

Keep the default build self-hosted. Before offering installers, verify signing, update verification and rollback on each supported platform. The community build has no configured update channel.
