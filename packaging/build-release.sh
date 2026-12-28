#!/bin/sh
# Builds dist/quack-x86_64-linux.tar.gz and its checksum.
# Run it on the oldest system the release supports: the program needs a glibc
# at least as new as the one it was built with.
set -eu
cd "$(dirname "$0")/.."
target=${CARGO_TARGET_DIR:-target}
name=quack-x86_64-linux

[ ! -e .cargo/config.toml ] || { echo "Set .cargo/config.toml aside: it can ask for a newer processor than the release supports."; exit 1; }
cargo build --release --locked
rm -rf "${target:?}/$name"
mkdir -p "$target/$name" dist
python3 packaging/third-party.py > "$target/$name/THIRD-PARTY-LICENSES.txt"
cp "$target/release/quack" install.sh LICENSE README.md "$target/$name/"
cp -r packaging "$target/$name/packaging"
rm -rf "$target/$name/packaging/aur" "$target/$name/packaging/"*.py "$target/$name/packaging/build-release.sh"
tar -C "$target" --owner=0 --group=0 --sort=name -czf "dist/$name.tar.gz" "$name"
cd dist
sha256sum "$name.tar.gz" | tee "$name.tar.gz.sha256"
