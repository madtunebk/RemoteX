# RemoteX

A fast, native Rust (`egui`) remote control for **Philips Smart TVs & Android TVs** supporting **JointSpace v6** — running on **Android**, **Linux**, and **Windows** with **zero ADB**, **zero Gradle**, and **zero cloud tracking**.

> **Disclaimer:** This is an unofficial source-available project and is not affiliated with, endorsed by, or connected to Philips or TP Vision.

## Screenshots

*Shown below using the **OLED** theme + **Cyan** accent + a custom translucent background photo:*

| Remote | Apps | Media | Settings |
| :---: | :---: | :---: | :---: |
| ![Remote](assets/screenshots/remote.png) | ![Apps](assets/screenshots/apps.png) | ![Media](assets/screenshots/media.png) | ![Settings](assets/screenshots/settings.png) |

## Make It Yours — Full Theme & Custom Glass Backgrounds

RemoteX is built to look and feel like *your* remote, not a generic grey grid:

- **Custom Background Photos** — pick any photo from your phone gallery (native Android photo picker with automatic EXIF rotation & mobile GPU texture scaling) or drag & drop any PNG/JPG/WebP onto the desktop window.
- **Live Frosted-Glass Tuning** — dial in **Button Opacity** (`35%–100%`) and **Background Dim** (`0%–85%`) in real time so your wallpaper shines through while every button stays razor-sharp and legible.
- **6 Built-in Dark Themes** — `Midnight`, `OLED`, `Crimson`, `Forest`, `Sunset`, and `Nord`.
- **8 Accent Colors** — `Blue`, `Cyan`, `Emerald`, `Violet`, `Pink`, `Orange`, `Red`, and `Gold` (automatically tints active controls, switches, icons, and the floating navigation dock).
- **Custom Quick Apps** — pin your top 3 TV apps directly onto the main Remote screen.

## Features

- **Native JointSpace v6 transport** — supports both encrypted HTTPS + Digest Auth + PIN pairing (`:1926`, Philips Android TVs) and plain HTTP (`:1925`, Philips Smart TVs).
- **Automatic LAN discovery** — zero-dependency mDNS + subnet fallback, plus manual IP entry.
- **All-in-one Remote** — Power/Source/Mute, Top 3 Quick Apps, D-pad with corner Vol/Ch hold-to-repeat, Back/Home/Options, and 0–9 numpad on one no-scroll screen.
- **Dedicated Media Hub** — Playback controls, live Volume slider & Mute, Screen Off (audio-only mode), native Android **Cast Screen** shortcut, Ambilight (`Off / Video / Audio / Lounge`), and Broadcast/Colour keys.
- **TV App Launcher** — paged grid of installed TV apps with cached icons.
- **Ultra-light & Battery Friendly** — `0 FPS` when idle, capped active frame pacing, `~5.8 MB` native Android APK, native `WindowInsets` safe-area support, Predictive Back gesture, and tactile haptic feedback.
- **100% Local & Private** — zero analytics, zero ads, zero cloud servers. See [PRIVACY.md](PRIVACY.md).

## Download

Grab pre-built **Android APK**, **Linux**, and **Windows** binaries from [GitHub Releases](https://github.com/madtunebk/RemoteX/releases).

## Building from Source

### Desktop

```bash
cargo run --release -p client --bin tvremote-desktop
```

### Android APK / Play Bundle (Gradle-free)

Prerequisites:
- Rust target: `rustup target add aarch64-linux-android`
- `cargo-ndk`: `cargo install --locked cargo-ndk`
- Android NDK r27+ (`ANDROID_NDK_HOME` or `/opt/android-ndk`)
- Android SDK build-tools (`aapt2`, `d8`, `zipalign`, `apksigner`) and `android-35` platform (`android.jar`)

```bash
cd client
bash build_android.sh          # builds client/remotex.apk
bash build_android.sh --aab    # also builds Play Store client/dist/remotex.aab (requires bundletool.jar)
sh install.sh
```

Environment overrides for `build_android.sh`:
- `ABIS="arm64-v8a armeabi-v7a"` (default: `arm64-v8a`)
- `VERSION_CODE=1`, `VERSION_NAME=1.0`
- `KEYSTORE_PASS=...`, `KEY_PASS=...`

## Testing

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

[PolyForm Noncommercial License 1.0.0](LICENSE) — free for personal and non-commercial use. Commercial use, resale, or ad monetization requires written permission from the author.
