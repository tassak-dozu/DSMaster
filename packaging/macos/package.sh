#!/bin/sh
# Run from the repository root after `cargo build --locked --release`.
# Usage: package.sh TAG [ARCH [BIN]]
#   ARCH defaults to $DSMASTER_ARCH or `uname -m` (normalized: arm64 -> aarch64, amd64 -> x86_64).
#   BIN defaults to $DSMASTER_BIN or target/release/dsmaster.
set -eu

tag=${1:?usage: package.sh TAG [ARCH [BIN]]}
case "$tag" in
    */*) echo "The archive tag must be a single path component: $tag" >&2; exit 1 ;;
esac

raw_arch=${2:-${DSMASTER_ARCH:-$(uname -m)}}
case "$raw_arch" in
    arm64) arch=aarch64 ;;
    amd64) arch=x86_64 ;;
    */* | "") echo "Invalid architecture: $raw_arch" >&2; exit 1 ;;
    *) arch=$raw_arch ;;
esac

bin=${3:-${DSMASTER_BIN:-target/release/dsmaster}}
if [ ! -f "$bin" ]; then
    echo "Binary not found: $bin" >&2
    exit 1
fi

version=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)
version=${version:-0.5.1}

name="DSMaster-$tag-macos-$arch"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
stage="$work/$name"
app="$stage/DSMaster.app"

mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" dist
install -m 0755 "$bin" "$app/Contents/MacOS/dsmaster"
sed "s/@VERSION@/$version/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"
install -m 0644 docs/README.md LICENSE ATTRIBUTIONS.md "$stage/"

# Build DSMaster.icns from the embedded PNGs in assets/icon.ico when macOS tools are present.
if [ -f assets/icon.ico ] && command -v iconutil >/dev/null 2>&1 && command -v sips >/dev/null 2>&1 && command -v python3 >/dev/null 2>&1; then
    iconset="$work/DSMaster.iconset"
    mkdir -p "$iconset"
    python3 - "$iconset" <<'PY'
import os, struct, sys

iconset = sys.argv[1]
with open("assets/icon.ico", "rb") as f:
    data = f.read()
_, _, count = struct.unpack_from("<HHH", data, 0)
pngs = {}
for i in range(count):
    w, h, _, _, _, _, size, off = struct.unpack_from("<BBBBHHII", data, 6 + i * 16)
    dim = w or 256
    chunk = data[off : off + size]
    if chunk[:4] == b"\x89PNG":
        pngs[dim] = chunk

mapping = {
    "icon_16x16.png": 16,
    "icon_16x16@2x.png": 32,
    "icon_32x32.png": 32,
    "icon_32x32@2x.png": 64,
    "icon_128x128.png": 128,
    "icon_128x128@2x.png": 256,
    "icon_256x256.png": 256,
}
for name, dim in mapping.items():
    if dim in pngs:
        with open(os.path.join(iconset, name), "wb") as out:
            out.write(pngs[dim])
PY
    if [ -f "$iconset/icon_256x256.png" ]; then
        sips -z 512 512 "$iconset/icon_256x256.png" --out "$iconset/icon_256x256@2x.png" >/dev/null
        cp "$iconset/icon_256x256@2x.png" "$iconset/icon_512x512.png"
        iconutil -c icns "$iconset" -o "$app/Contents/Resources/DSMaster.icns"
    fi
fi

# Ad-hoc sign on macOS so Apple Silicon allows launching the bundle.
if command -v codesign >/dev/null 2>&1; then
    codesign --force --deep --sign - "$app"
fi

tar -C "$work" -czf "dist/$name.tar.gz" "$name"

if command -v shasum >/dev/null 2>&1; then
    (cd dist && shasum -a 256 "$name.tar.gz") > "dist/SHA256SUMS-macos-$arch.txt"
else
    (cd dist && sha256sum "$name.tar.gz") > "dist/SHA256SUMS-macos-$arch.txt"
fi
