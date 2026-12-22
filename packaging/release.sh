#!/bin/sh
# Builds everything for a release into target/dist: .deb, binary tarball(s), SHA256SUMS.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
dist=target/dist
rm -rf "$dist"
mkdir -p "$dist"

cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked

packaging/build-deb.sh
cp target/avowatt_"${version}"_*.deb "$dist/"

tarball() { # $1 = binary, $2 = name
    dir=$(mktemp -d)
    stage="$dir/$2"
    mkdir -p "$stage"
    install -m755 "$1" "$stage/avowatt"
    strip "$stage/avowatt"
    install -m644 README.md LICENSE docs/avowatt.1 docs/energy-methodology.md "$stage/"
    tar -C "$dir" --owner=0 --group=0 --sort=name -czf "$dist/$2.tar.gz" "$2"
    rm -rf "$dir"
}
tarball target/release/avowatt "avowatt-$version-x86_64-linux-gnu"
if rustup target list --installed 2>/dev/null | grep -q x86_64-unknown-linux-musl; then
    cargo build --release --locked --target x86_64-unknown-linux-musl
    tarball target/x86_64-unknown-linux-musl/release/avowatt "avowatt-$version-x86_64-linux-musl"
fi
python3 -I packaging/sbom.py "$dist/avowatt-$version.sbom.cdx.json"
(cd "$dist" && sha256sum -- * > SHA256SUMS)
ls -l "$dist"
