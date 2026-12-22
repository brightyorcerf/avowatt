#!/bin/sh
# Builds target/avowatt_VERSION_ARCH.deb
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
arch=$(dpkg --print-architecture)
cargo build --release --locked
bin=target/release/avowatt
libc=$(objdump -T "$bin" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -Vu | tail -n1)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
chmod 755 "$root"
install -Dm755 "$bin" "$root/usr/bin/avowatt"
strip "$root/usr/bin/avowatt"
install -Dm755 packaging/setup-access "$root/usr/libexec/avowatt/setup-access"
install -Dm755 packaging/powercap-grant "$root/usr/libexec/avowatt/powercap-grant"
install -d "$root/usr/share/man/man1" "$root/usr/share/doc/avowatt" "$root/DEBIAN"
gzip -9nc docs/avowatt.1 > "$root/usr/share/man/man1/avowatt.1.gz"
chmod 644 "$root/usr/share/man/man1/avowatt.1.gz"
install -m644 README.md LICENSE docs/energy-methodology.md "$root/usr/share/doc/avowatt/"
cat > "$root/DEBIAN/control" <<CONTROL
Package: avowatt
Version: $version
Architecture: $arch
Maintainer: brightyorcerf <220958118+brightyorcerf@users.noreply.github.com>
Depends: libc6 (>= $libc), libgcc-s1
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Section: utils
Priority: optional
Homepage: https://github.com/brightyorcerf/avowatt
Description: per-process CPU, memory, disk and energy profiler
 Ranks processes by resource use, estimates the energy of each from the
 CPU's own energy counter, and recommends ways to save resources.
CONTROL
out="target/avowatt_${version}_${arch}.deb"
dpkg-deb --root-owner-group --build "$root" "$out"
