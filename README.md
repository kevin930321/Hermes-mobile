# Hermes Mobile

An unofficial **native Android client for [Hermes Agent](https://github.com/NousResearch/hermes-agent)**, written in pure Rust ([Slint](https://slint.dev) for the interface, Tokio for networking). It connects to the Webapp listener of your Hermes gateway and gives you the Hermes Desktop workspace in its compact, phone-sized form: conversations, streaming replies, tool calls, reasoning, approvals and questions from the agent, model switching, rename / pin / delete.

The look follows Hermes Desktop's *Portal* design language: its colour tokens (computed from the desktop app's `color-mix()` formulas), type scale, radii, launch artwork, wordmark and fonts.

## Set up the gateway

On the machine that runs Hermes:

```bash
hermes webapp password --username admin      # or: hermes webapp register --lan  (Nous Portal)
hermes webapp --host 0.0.0.0 --no-open        # default port 9120
```

Then open the app and enter `<that machine's IP>:9120`. Supported sign-ins: username and password, any browser sign-in provider (Nous Portal, self-hosted OIDC), and deployment session tokens. Use it over your LAN or a VPN such as Tailscale, or behind HTTPS.

## Build

Everything is built and tested by GitHub Actions (`.github/workflows/ci.yml`):

| Job | What it does |
|---|---|
| Core tests | Unit and integration tests of the client core against stand-in gateways |
| Interface check and screenshots | Compiles the interface for the host, runs its tests, renders every screen to PNG (artifact `screenshots`) |
| Android APK (arm64) | `cargo apk build --release` → artifact `hermes-mobile-arm64-apk` (attached to the release for `v*` tags) |
| Emulator smoke test | Installs an x86_64 build on an Android 14 emulator, starts it, captures screens (artifact `emulator`) |

The APK is signed with the repository's **debug** key (`android/debug.keystore`, password `android`) so that each build installs over the previous one. It is not suitable for store distribution.

## Layout

- `crates/core` — no UI: sign-in (native PKCE flow), the `hermes-gateway-v1` JSON-RPC socket, the transcript reducer, Markdown block splitting, persistence.
- `crates/app` — the Slint interface (`ui/`), the bridge from engine updates to interface state, Android entry point.

## Credits

Interface artwork, icons and fonts come from Hermes Agent (MIT, © Nous Research), Pixelarticons (MIT, © Gerrit Halfmann, the icon set the Hermes Webapp draws with), Oswald and JetBrains Mono (OFL), and Mona Sans (OFL; shipped here renamed *HM Sans* as its licence requires for modified versions). See `crates/app/assets`.
