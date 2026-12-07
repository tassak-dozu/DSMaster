#!/bin/sh
# Run from the repository root after cargo build --locked --release.
set -eu

tag=${1:?usage: package.sh TAG}
case "$tag" in
    */*) echo "The archive tag must be a single path component: $tag" >&2; exit 1 ;;
esac

name="DSMaster-$tag-linux-x86_64"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
stage="$work/$name"
mkdir -p "$stage" dist
install -m 0755 target/release/dsmaster packaging/linux/install.sh "$stage/"
install -m 0644 packaging/linux/70-dsmaster.rules packaging/linux/dsmaster-modules.conf \
    packaging/linux/dsmaster.desktop packaging/linux/dsmaster.svg README.md LICENSE "$stage/"

tar -C "$work" --owner=0 --group=0 --numeric-owner --sort=name -czf "dist/$name.tar.gz" "$name"
{
    (cd dist && sha256sum "$name.tar.gz")
    (cd "$stage" && sha256sum dsmaster)
} > dist/SHA256SUMS-linux.txt
