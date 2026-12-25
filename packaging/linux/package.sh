#!/bin/sh
# Run from the repository root after cargo build --locked --release.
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

name="DSMaster-$tag-linux-$arch"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
stage="$work/$name"
mkdir -p "$stage" dist
install -m 0755 "$bin" "$stage/dsmaster"
install -m 0755 packaging/linux/install.sh "$stage/"
install -m 0644 packaging/linux/70-dsmaster.rules packaging/linux/dsmaster-modules.conf \
    packaging/linux/dsmaster.desktop packaging/linux/dsmaster.svg docs/README.md LICENSE ATTRIBUTIONS.md "$stage/"

tar -C "$work" --owner=0 --group=0 --numeric-owner --sort=name -czf "dist/$name.tar.gz" "$name"
(cd dist && sha256sum "$name.tar.gz") > "dist/SHA256SUMS-linux-$arch.txt"
