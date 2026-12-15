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
install -m 0644 README.md LICENSE "$stage/"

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
