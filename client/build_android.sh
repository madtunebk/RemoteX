#!/bin/bash
# Build the RemoteX APK (or Play Store AAB with --aab). Run from client/:
#   cd client && bash build_android.sh [--clean] [--aab]
#
# Pipeline (no Gradle): cargo-ndk -> libtvremote.so,
# javac + d8 -> classes.dex (tiny NativeActivity photo-picker subclass),
# aapt2 link (manifest) -> pack classes.dex + lib/<abi>/*.so -> zipalign -> apksigner.
#
# Env overrides:
#   ABIS="arm64-v8a armeabi-v7a"   (default: arm64-v8a)
#   VERSION_CODE=1  VERSION_NAME=1.0
#   KEYSTORE_PASS=...  KEY_PASS=...
set -euo pipefail

# Non-login SSH shells skip ~/.bashrc
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"

export ANDROID_HOME="${ANDROID_HOME:-$HOME/android-sdk}"
if [ -z "${ANDROID_NDK_HOME:-}" ]; then
    if [ -d "$ANDROID_HOME/ndk/27.0.12077973" ]; then
        ANDROID_NDK_HOME="$ANDROID_HOME/ndk/27.0.12077973"
    elif [ -d "/opt/android-ndk" ]; then
        ANDROID_NDK_HOME="/opt/android-ndk"
    else
        ANDROID_NDK_HOME="$ANDROID_HOME/ndk/27.0.12077973"
    fi
fi
export ANDROID_NDK_HOME
export PATH="$HOME/.cargo/bin:$PATH"

PLATFORM="${ANDROID_PLATFORM:-android-35}"
if [ -z "${ANDROID_BUILD_TOOLS:-}" ]; then
    if [ -d "$ANDROID_HOME/build-tools/35.0.0" ]; then
        BUILD_TOOLS="$ANDROID_HOME/build-tools/35.0.0"
    elif [ -d "/usr/lib/android-sdk/build-tools/34.0.0" ]; then
        BUILD_TOOLS="/usr/lib/android-sdk/build-tools/34.0.0"
    else
        BUILD_TOOLS="$ANDROID_HOME/build-tools/35.0.0"
    fi
else
    BUILD_TOOLS="$ANDROID_BUILD_TOOLS"
fi
ANDROID_JAR="$ANDROID_HOME/platforms/$PLATFORM/android.jar"
AAPT2="$BUILD_TOOLS/aapt2"
D8="$BUILD_TOOLS/d8"
ZIPALIGN="$BUILD_TOOLS/zipalign"
APKSIGNER="$BUILD_TOOLS/apksigner"

ABIS="${ABIS:-arm64-v8a}"
VERSION_CODE="${VERSION_CODE:-1}"
VERSION_NAME="${VERSION_NAME:-1.0}"
KEYSTORE_PASS="${KEYSTORE_PASS:-tvremote1234}"
KEY_PASS="${KEY_PASS:-$KEYSTORE_PASS}"

for tool in "$AAPT2" "$D8" "$ZIPALIGN" "$APKSIGNER" "$ANDROID_JAR" "$ANDROID_NDK_HOME"; do
    [ -e "$tool" ] || { echo "Missing Android build input: $tool"; exit 1; }
done
for tool in python3 javac keytool cargo; do
    command -v "$tool" >/dev/null 2>&1 || { echo "Missing command on PATH: $tool"; exit 1; }
done

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
WORKSPACE_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
BUILD_DIR="$SCRIPT_DIR/build"
DIST="$SCRIPT_DIR/dist"
KEYSTORE="$SCRIPT_DIR/remotex.keystore"

CLEAN=0
BUILD_AAB=0
for arg in "$@"; do
    [[ "$arg" == "--clean" ]] && CLEAN=1
    [[ "$arg" == "--aab" ]] && BUILD_AAB=1
done
[[ "$CLEAN" == "1" ]] && rm -rf "$BUILD_DIR"
rm -rf "$BUILD_DIR/stage" "$BUILD_DIR/classes" "$BUILD_DIR/dex" "$BUILD_DIR/unsigned.apk" "$BUILD_DIR/aligned.apk" "$BUILD_DIR/proto.apk" "$BUILD_DIR/base.zip"
mkdir -p "$BUILD_DIR/stage/lib" "$BUILD_DIR/classes" "$BUILD_DIR/dex" "$DIST"

# 1. Rust -> .so (align ELF load segments to 16 KB for Android 15+ devices)
NDK_TARGETS=()
for abi in $ABIS; do NDK_TARGETS+=(-t "$abi"); done
echo "[1/6] cargo ndk build ($ABIS)..."
(
    cd "$WORKSPACE_DIR"
    RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,-z,max-page-size=16384" \
        cargo ndk "${NDK_TARGETS[@]}" -o "$BUILD_DIR/stage/lib" build -p client --release --lib
)

# 2. Tiny Java NativeActivity subclass (photo picker + WindowInsets) -> classes.dex
echo "[2/6] Compiling TvRemoteActivity.java -> classes.dex..."
javac -source 8 -target 8 -Xlint:-options \
    -classpath "$ANDROID_JAR" \
    -d "$BUILD_DIR/classes" \
    "$SCRIPT_DIR/android/java/ro/nobus/remotex/TvRemoteActivity.java"
"$D8" --min-api 23 --lib "$ANDROID_JAR" --output "$BUILD_DIR/dex" \
    "$BUILD_DIR/classes/ro/nobus/remotex/"*.class

# 3. Keystore
if [ ! -f "$KEYSTORE" ]; then
    echo "[3/6] Generating signing keystore..."
    keytool -genkey -v -keystore "$KEYSTORE" -alias tvremote \
        -keyalg RSA -keysize 2048 -validity 10000 \
        -storepass "$KEYSTORE_PASS" -keypass "$KEY_PASS" \
        -dname "CN=RemoteX,OU=Dev,O=RemoteX,L=Bucharest,S=B,C=RO" -noprompt
else
    echo "[3/6] Keystore already exists."
fi

# 4. Resources + Manifest -> base APK
echo "[4/6] Compiling resources & linking manifest (v${VERSION_NAME}, code ${VERSION_CODE})..."
"$AAPT2" compile --dir "$SCRIPT_DIR/android/res" -o "$BUILD_DIR/res.zip"
"$AAPT2" link -o "$BUILD_DIR/unsigned.apk" \
    -I "$ANDROID_JAR" \
    "$BUILD_DIR/res.zip" \
    --manifest "$SCRIPT_DIR/android/AndroidManifest.xml" \
    --min-sdk-version 23 --target-sdk-version 35 \
    --version-code "$VERSION_CODE" --version-name "$VERSION_NAME"

# 5. Add classes.dex + native libs (libs stored uncompressed) and align (16 KB when supported)
echo "[5/6] Adding dex + libs + aligning..."
python3 - "$BUILD_DIR/unsigned.apk" "$BUILD_DIR/stage" "$BUILD_DIR/dex/classes.dex" << 'PY'
import os, sys, zipfile
apk, stage, dex = sys.argv[1], sys.argv[2], sys.argv[3]
with zipfile.ZipFile(apk, "a") as z:
    z.write(dex, "classes.dex", compress_type=zipfile.ZIP_DEFLATED)
    for root, _, files in os.walk(os.path.join(stage, "lib")):
        for f in sorted(files):
            path = os.path.join(root, f)
            z.write(path, os.path.relpath(path, stage), compress_type=zipfile.ZIP_STORED)
PY
if "$ZIPALIGN" -f -P 16 4 "$BUILD_DIR/unsigned.apk" "$BUILD_DIR/aligned.apk" 2>/dev/null; then
    echo "    aligned with 16 KB page boundary (-P 16)."
else
    "$ZIPALIGN" -f -p 4 "$BUILD_DIR/unsigned.apk" "$BUILD_DIR/aligned.apk"
fi

# 6. Sign
echo "[6/6] Signing..."
"$APKSIGNER" sign --ks "$KEYSTORE" --ks-key-alias tvremote \
    --ks-pass "pass:$KEYSTORE_PASS" --key-pass "pass:$KEY_PASS" \
    --out "$DIST/remotex.apk" "$BUILD_DIR/aligned.apk"
"$APKSIGNER" verify "$DIST/remotex.apk"
cp "$DIST/remotex.apk" "$SCRIPT_DIR/remotex.apk"

if [ "$BUILD_AAB" == "1" ]; then
    BUNDLETOOL_JAR="${BUNDLETOOL_JAR:-$HOME/android-sdk/bundletool.jar}"
    [ -f "$BUNDLETOOL_JAR" ] || { echo "Missing bundletool.jar (set BUNDLETOOL_JAR or place at $HOME/android-sdk/bundletool.jar)"; exit 1; }
    command -v jarsigner >/dev/null 2>&1 || { echo "Missing jarsigner on PATH"; exit 1; }

    echo "[7/7] Building signed Google Play App Bundle (.aab)..."
    "$AAPT2" link --proto-format -o "$BUILD_DIR/proto.apk" \
        -I "$ANDROID_JAR" \
        "$BUILD_DIR/res.zip" \
        --manifest "$SCRIPT_DIR/android/AndroidManifest.xml" \
        --min-sdk-version 23 --target-sdk-version 35 \
        --version-code "$VERSION_CODE" --version-name "$VERSION_NAME"

    python3 - "$BUILD_DIR/proto.apk" "$BUILD_DIR/stage" "$BUILD_DIR/dex/classes.dex" "$BUILD_DIR/base.zip" << 'PY'
import os, sys, zipfile
proto_apk, stage, dex, out_zip = sys.argv[1:5]
with zipfile.ZipFile(proto_apk, "r") as src, zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED) as dst:
    for info in src.infolist():
        data = src.read(info.filename)
        name = "manifest/AndroidManifest.xml" if info.filename == "AndroidManifest.xml" else info.filename
        dst.writestr(name, data)
    dst.write(dex, "dex/classes.dex")
    for root, _, files in os.walk(os.path.join(stage, "lib")):
        for f in sorted(files):
            path = os.path.join(root, f)
            dst.write(path, os.path.relpath(path, stage))
PY
    rm -f "$DIST/remotex.aab"
    java -jar "$BUNDLETOOL_JAR" build-bundle --modules="$BUILD_DIR/base.zip" --output="$DIST/remotex.aab"
    jarsigner -sigalg SHA256withRSA -digestalg SHA-256 \
        -keystore "$KEYSTORE" -storepass "$KEYSTORE_PASS" -keypass "$KEY_PASS" \
        "$DIST/remotex.aab" tvremote
fi

echo ""
echo "============================================"
echo " Build complete!  ->  $DIST/remotex.apk"
echo " Copied to:       ->  $SCRIPT_DIR/remotex.apk"
[ "$BUILD_AAB" == "1" ] && echo " Play Bundle:     ->  $DIST/remotex.aab"
echo "============================================"
