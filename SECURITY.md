# Reporting a security issue

Harmny is experimental. Its cryptography and networking have not undergone an independent security audit. Use test profiles and avoid sensitive conversations.

If the repository offers **Security → Report a vulnerability**, use that private channel. Otherwise, open an issue asking for a private contact method without describing the vulnerability. Share reproduction steps privately with the version, platform, expected behavior and observed behavior.

Keep private keys, beta keys, invitations, chat history, media, ICE candidates, raw logs and network addresses out of public reports. Use synthetic examples.

## Deployment boundaries

- The native signaling server listens on loopback by default. Access is open by default. Keep development deployments local.
- A signaling service can observe connection metadata. A participant hosting the call is still a participant and can hear it. Other participants may learn network addresses.
- Treat invitations as sensitive. They specify a server to contact. Only accept them from trusted sources and use a separate profile for each operator. A saved beta key can be sent to other servers contacted by the same profile.
- Protect your local profile directory. It contains identity keys, saved credentials, settings and local chat history. Transport encryption does not protect those files.
- This repository contains no signing credentials. Leave updates unconfigured unless you operate a separate, signed release channel.
