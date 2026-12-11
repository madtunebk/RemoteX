# RemoteX

A fast, lightweight, native Rust (`egui`) remote control for **Philips Smart TVs & Android TVs** supporting **JointSpace v6** — running on **Android** and **Desktop** (Linux / Windows) with **zero ADB** and **zero Gradle**.

> **Disclaimer:** This is an unofficial source-available project and is not affiliated with, endorsed by, or connected to Philips or TP Vision.

## Features

- **Native JointSpace v6 transport** — supports both HTTPS + Digest Auth + PIN pairing (`:1926`, Philips Android TVs) and plain HTTP (`:1925`, Philips Smart TVs).
- **Automatic LAN discovery** — zero-dependency mDNS + subnet fallback, plus manual IP entry.
- **Full remote layout** — D-pad with corner Vol/Ch controls, hold-to-repeat, 0–9 numpad, media playback, volume slider, Ambilight modes, Screen Off (audio-only), Wake-on-LAN, and TV app launcher with cached icons.
- **Customizable themes** — dark glass presets, accent swatches, and custom background photos (native Android photo picker + drag-and-drop on desktop).
- **Battery & CPU friendly** — 0 FPS when idle, capped frame pacing when interacting, ~5.8 MB native Android APK.

## Building

### Desktop

```bash
cargo run --release -p client --bin tvremote-desktop
```

### Android APK (Gradle-free)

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
