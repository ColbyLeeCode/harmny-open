<p align="center"><img src="assets/icons/logo-mark.png" alt="" width="80"></p>

# Harmny Open

**A voice room for your group, hosted by someone in the call.**

Harmny is a desktop voice and text chat app for small groups. Your group, channels and roles stay in place between calls. A participant’s computer hosts the voice session while the room is active. When everyone leaves, the voice server shuts down.

![Three participants chatting in a Harmny voice channel](docs/screenshots/04-group-chat.png)

## Try the community beta

[View releases and downloads](https://github.com/ColbyLeeCode/harmny-open/releases) · [Known limitations](ROADMAP.md) · [Report a bug](https://github.com/ColbyLeeCode/harmny-open/issues)

Use test profiles and non-sensitive conversations. Windows has had a local two-client trial. Mac voice and cross-device calls still need hands-on testing. The packages lack verified publisher signatures and the Mac app is not notarized. If your system blocks a package, build from source below.

When a beta is available, choose Windows x64, Mac Apple silicon (M series) or Mac Intel. Extract the archive before opening Harmny. Each archive includes a separate signaling service. Start one service for the group, then open the app on each computer.

- **One computer** — Start the included `rip-signaling` executable with its defaults. Use a different profile for each client. The default address is `http://127.0.0.1:8080`.
- **Windows and Mac together** — Follow the [trusted LAN guide](docs/self-hosting.md#two-computers-on-a-trusted-lan) using the included signaling executable in place of `cargo run --locked -p rip-signaling --`. Connect both machines to the host's LAN address **before** creating a new group and invite. A loopback invite cannot reach another computer.

## Build from source

Run two profiles on one computer with three terminals. The default local server requires no account, beta key or TURN configuration. For a second computer, follow the [LAN instructions](docs/self-hosting.md#two-computers-on-a-trusted-lan) before making an invite.

Install stable Rust with Cargo, CMake and a native C/C++ toolchain for Opus. On Windows, use Visual Studio Build Tools with Desktop development with C++ and the Windows SDK. Use a short checkout path such as `C:\src\harmny` to avoid long paths in CMake. On macOS, install Xcode Command Line Tools. Grant audio permissions only if you want to test voice.

1. From the repository root, start the signaling service and leave it running.

   ```sh
   cargo run --locked -p rip-signaling
   ```

2. In another terminal, start the desktop app.

   ```sh
   cargo run --locked -p rip-gui -- --profile Mira
   ```

3. Create a group, select it, create an invite and copy it. Join **general** and keep the owner connected.
4. Start a second client in another terminal.

   ```sh
   cargo run --locked -p rip-gui -- --profile Theo
   ```

5. Paste the invitation under **Join via invite**, then select the group and **general**. Send a test message. Use headphones or keep both microphones muted when testing on one computer.

If a server asks for a key, check the address and the [server configuration](docs/self-hosting.md#configuration). A loopback invitation only works on the same machine.

## How it works

![Three participants coordinate through signaling while a single participant hosts audio forwarding](docs/architecture.svg)

A signaling service handles discovery, invitations and session coordination. A participant runs the selective forwarding unit (SFU) that forwards encrypted audio. The group can reconnect through another host if the first leaves. A TURN relay can help when direct connectivity fails. The signaling service still needs to be available.

- Profiles hold local identities, saved group credentials, settings and chat history.
- Owners manage membership through single-use invitations and roles.
- Each listener can adjust speaker volumes independently. Voice activation, push-to-talk and audio setup are available in Settings.
- The desktop client uses Rust and Iced. The audio pipeline uses CPAL and Opus. WebRTC transport uses str0m.

[Set up a server](docs/self-hosting.md) · [Engineering decisions](docs/engineering.md) · [Roadmap and limitations](ROADMAP.md) · [Test guide](docs/testing.md)

[Explore the code](docs/architecture.md) · [See the interface](docs/screenshots/) · [Contribute](CONTRIBUTING.md)

## Status and licensing

Experimental beta. Read the [security notes](SECURITY.md) before using it outside a local test. The screenshots are edited illustrations from the beta build. The community build skips the startup key prompt, defaults to local signaling and has no configured updater.

Released under the [MIT license](LICENSE). See [third-party software](THIRD_PARTY.md) for dependency details.
