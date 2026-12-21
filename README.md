<div align="center">

<img src="assets/icon-256.png" width="110" alt="ShareScreen icon">

# ShareScreen

**🖥️ Meet-style screen sharing for your local network.**
Start a room, share the PIN, and everyone can present: no accounts, no cloud, no lag.

[![Build](https://github.com/AliBiws/sharescreen/actions/workflows/build.yml/badge.svg)](https://github.com/AliBiws/sharescreen/actions/workflows/build.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-5B7CFF.svg)](LICENSE)
![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux-34D399)
![Rust](https://img.shields.io/badge/made%20with-Rust-F5B04C?logo=rust)

<img src="docs/meeting.png" width="760" alt="A ShareScreen meeting: one person's screen in the grid, the People panel on the right">

</div>

---

## ✨ Features

| | |
| --- | --- |
| 🏠 **Rooms** | Anyone can start a room. It shows up on every computer on the network within a second. |
| 🔒 **PIN protection** | Each room gets a random 6-digit PIN. Wrong guesses are rate-limited (5 tries, then a 1-minute wait). |
| 🙋 **Everyone can present** | Any number of people can share their screen at the same time. |
| 🧩 **Grid and spotlight** | See every shared screen in a grid. Click one to focus on it, or double-click for full screen. |
| 👑 **Host controls** | Stop someone's presentation, remove someone, or lock the room so nobody new can join. |
| 📡 **Auto-discovery** | Rooms are found over Wi-Fi and wired Ethernet. You can also join by IP address. |
| 🛡️ **Ignores VPNs** | VPN tunnels and virtual adapters are never used, so traffic stays on your LAN even with a VPN on. |
| ⚡ **Fast** | Only the parts of the screen that changed are sent, encoded on all CPU cores. Slow viewers skip frames instead of lagging. |
| 📦 **Standalone** | One `.exe`, one `.app` or one `.AppImage`. Nothing else to install. |

## 📸 Screenshots

| Lobby: start or join a room | Meeting: everyone can present |
| --- | --- |
| <img src="docs/lobby.png" alt="Lobby"> | <img src="docs/meeting.png" alt="Meeting"> |

## ⬇️ Download

Get the latest version from **[Releases](https://github.com/AliBiws/sharescreen/releases)**.
Builds of every commit are also under **[Actions](https://github.com/AliBiws/sharescreen/actions)** → a run → *Artifacts*.

| Platform | File |
| --- | --- |
| 🪟 Windows (Intel/AMD) | `ShareScreen-<ver>-windows-x64.exe` |
| 🪟 Windows on ARM | `ShareScreen-<ver>-windows-arm64.exe` |
| 🍎 macOS (Apple Silicon + Intel) | `ShareScreen-<ver>-macos-universal.dmg` |
| 🐧 Linux (Ubuntu 24.04+, Debian 13+, Fedora 40+) | `ShareScreen-<ver>-linux-x86_64.AppImage` |

> [!NOTE]
> The apps are not code-signed yet.
> - **Windows:** on the SmartScreen warning, click *More info*, then *Run anyway*.
> - **macOS:** right-click the app, choose *Open*, then *Open*. If macOS says the app is "damaged", run `xattr -cr /Applications/ShareScreen.app`.

## 🚀 How to use

1. **🏠 Start a room.** Type your name and a room name, then click **Start room**. The PIN is shown at the top of the room.
2. **🔑 Share the PIN.** Others open ShareScreen, see your room under **Join a room**, click **Join** and type the PIN.
3. **🖥️ Present.** Anyone clicks **Present screen**. Everyone else sees it immediately.
4. **👀 Watch.** Shared screens appear in a grid. Click one to spotlight it, and double-click (or press `F`) for full screen. `Esc` leaves full screen.
5. **👑 Manage.** The host opens **⋯** next to a person to stop their presentation or remove them, and can **Lock** the room.

When the host clicks **End room**, everyone is disconnected.

## 🧰 First run

**🪟 Windows:** when the firewall asks, allow ShareScreen on **Private networks**. Your Wi-Fi or Ethernet network must also be set to *Private* (*Settings → Network → Properties*). If you dismissed the prompt, run this in an admin terminal:

```bat
netsh advfirewall firewall add rule name="ShareScreen" dir=in action=allow program="C:\path\to\ShareScreen.exe" enable=yes profile=private
```

**🍎 macOS:** the first time you present, allow **Screen Recording**. Allow **Local Network** access too, if asked.

**🐧 Linux:** needs a 2024-or-newer distro with PipeWire 1.0+ (Ubuntu 24.04, Debian 13, Fedora 40, or newer). Works on X11. On Wayland, whether screen capture works depends on your desktop environment.

## 🔐 Security

- 🔢 **PIN:** rooms are protected by a PIN (you can turn it off). After 5 wrong PINs, that address has to wait a minute.
- 🔒 **Lock:** the host can lock the room so nobody new can join, even with the PIN.
- 🏠 **Local only:** only computers on your local network can connect. Connections that arrive through a VPN are refused.
- ⚠️ **No encryption:** traffic is **not encrypted**. ShareScreen is meant for networks you trust, like home and office LANs. Don't use it on public Wi-Fi for sensitive content.

## 🏗️ How it works

```
 presenter                         host (room)                        viewers
 ─────────                         ───────────                        ───────
 capture (ScreenCaptureKit/DXGI/X11)
 → downscale (SIMD)
 → diff 256×128 tiles
 → JPEG changed tiles, in parallel ──TCP──► keeps newest tiles   ──TCP──► decode in parallel
                                           per presenter, sends           → upload changed
                                           each viewer only what            regions to the GPU
                                           it hasn't seen yet
                    UDP broadcast probe on each Wi-Fi / Ethernet adapter ◄── room announces itself
```

| Port | Use |
| --- | --- |
| `47800/tcp` | Room (falls back to a free port if taken) |
| `47801/udp` | Discovery |

| Module | Role |
| --- | --- |
| `src/room.rs` | 🏠 Room host: PIN, roster, host controls, relay |
| `src/client.rs` | 🙋 Participant: join, present, watch |
| `src/encoder.rs` | ⚡ Capture → diff → parallel JPEG |
| `src/scene.rs` | 🧩 Versioned tiles: newest-only delivery |
| `src/discovery.rs` | 📡 UDP probe/announce |
| `src/netif.rs` | 🛡️ Finds Wi-Fi/Ethernet adapters, filters out VPNs |
| `src/capture.rs` | 🖥️ Per-OS screen capture, plus a test pattern |
| `src/app.rs`, `src/theme.rs` | 🎨 The interface |

## 🛠️ Build from source

```sh
cargo run --release                  # run it
cargo run --release -- --selftest    # headless end-to-end meeting test (exit code 0 = pass)
```

| Platform | Package command | Output |
| --- | --- | --- |
| 🍎 macOS | `./scripts/package-macos.sh` | `.dmg` and `.zip` (universal) |
| 🐧 Linux | `./scripts/install-linux-deps.sh && ./scripts/package-linux.sh` | `.AppImage` and `.tar.gz` |
| 🪟 Windows | `pwsh scripts/package-windows.ps1` | `.exe` and `.zip` (static C runtime) |

## 🤖 Continuous integration

Every push runs **[GitHub Actions](.github/workflows/build.yml)**:

| Check | What it does |
| --- | --- |
| ✅ **Lint & test** | `rustfmt`, `clippy -D warnings` and the unit tests |
| 🧪 **Self-test** | A full headless meeting on Windows, macOS and Linux: discovery, PIN refusal, two people presenting at once, and the host stopping, removing and locking |
| ⚖️ **Licenses** | `cargo-deny` checks that every dependency is compatible with MIT (policy in [`deny.toml`](deny.toml)); copyleft-only dependencies fail the build |
| 🛡️ **Advisories** | Reports known vulnerabilities in dependencies |
| 📦 **Packages** | Standalone builds for Windows x64 and ARM64, macOS universal and Linux x86_64 |
| 🚀 **Release** | Pushing a `v*` tag publishes everything to GitHub Releases |

To make a release:

```sh
git tag v0.1.0 && git push origin v0.1.0
```

## ⚖️ License

ShareScreen is released under the **[MIT License](LICENSE)** © 2026 Ali Hosseini.

Third-party notices:
- 🖼️ This software is based in part on the work of the Independent JPEG Group (via [`jpeg-encoder`](https://crates.io/crates/jpeg-encoder)).
- 🔤 The interface fonts bundled by [egui](https://github.com/emilk/egui) are under the SIL Open Font License 1.1 and the Ubuntu Font Licence 1.0.
- 📚 All other dependencies use permissive licenses (MIT, Apache-2.0, BSD, ISC, Zlib, and similar). They are checked on every build with `cargo deny check licenses`.

<div align="center">

Made with 🦀 Rust and ❤️

</div>
