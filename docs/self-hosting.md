# Self-hosting Harmny

## One computer

Start the service with `cargo run --locked -p rip-signaling`. It listens on `127.0.0.1:8080` by default. Open [the local directory](http://127.0.0.1:8080/api/groups) to check connectivity. An empty list is normal. Local identity-based groups are saved by clients.

## Two computers on a trusted LAN

1. Find the host computer's LAN IPv4 address. Use your own address in place of the example below.
2. Start the service bound to that interface.

   ```sh
   cargo run --locked -p rip-signaling -- --bind 192.168.1.20 --port 8080
   ```

3. Verify that the second computer can reach `http://192.168.1.20:8080/api/groups`. Keep access limited to the trusted network. Voice also needs a working peer media path.
4. On the owner's client, choose **+ Add Server**, enter `http://192.168.1.20:8080` (substitute your address) and connect. **Create a new group after connecting.** Groups and invitations remember their original server address.
5. Create an invite, join **general** and share the invitation privately. On the other computer, use a separate profile and paste the invite into **Join via invite**. Select the group and the same channel. Generate another link if it expires or has already been redeemed.

Local invitations are normally valid for ten minutes. If the guest is awaiting credentials, keep the owner online in the channel. If chat connects but audio does not, check mute state, audio devices and the Stats panel. TURN is optional on networks where the peers can communicate directly.

## Configuration

The service reads the process environment at startup. [.env.example](../.env.example) documents variable names. No dotenv loader runs automatically.

| Variable | Purpose |
| --- | --- |
| `PORT` | Overrides the listening port when valid. |
| `BETA_KEYS` | Comma-separated access keys. Takes priority over the file. |
| `BETA_KEYS_FILE` | Local file with one key per line. Blank lines and comments beginning with # are ignored. |
| `TURN_SERVER` and `TURN_SECRET` | Optional TURN address and shared secret for issuing temporary credentials. Keep the secret on the server. |
| `SERVER_TOKEN` | Optional legacy signaling token. Leave unset for the local walkthrough. |

With neither beta key setting present, the service is open. If configured with no usable keys, it rejects requests. A protected server can prompt for a key after an HTTP 401 response. Enter the key and retry the original action if needed. Cancel returns you to the home screen. A saved key belongs to the entire profile. Use separate profiles for different server operators. Never send reusable keys over untrusted plaintext networks. Before any public deployment, arrange TLS for HTTPS and WebSocket traffic, limit access and request rates, protect relay credentials, and review [security considerations](../SECURITY.md). This project does not provide a hardened public deployment.

Desktop profiles default to Google's public STUN service at `stun.l.google.com:19302`. For a LAN-only test, close the client and set `"stun_server": null` in its profile's `settings.json`. The profile directory lives under the platform configuration folder in `harmny-community/profiles/<name>`.

## Optional container

The Dockerfile builds only the signaling service. From the repository root, run

```sh
docker build -t harmny-signaling .
docker run --rm -p 127.0.0.1:8080:8080 harmny-signaling
```

The container listens on all internal interfaces. The example publishes only on host loopback. Pass secrets at runtime, never as image build arguments.
