#!/usr/bin/env bash
# Run from the workspace root with Linux amd64 release binaries.
set -euo pipefail
bin=${1:-target/release}
out=${2:-dist}
version=$(sed -nE 's/^version *= *"([^"]+)".*/\1/p' crates/link/Cargo.toml | head -1)
test -n "$version"
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
mkdir -p "$out"
for name in szut-link szut-link-server; do
    install -Dm755 "$bin/$name" "$stage/usr/local/bin/$name"
done
install -Dm755 gui/client.py "$stage/usr/local/bin/szut-link-gui"
install -Dm644 deploy/szut-link.desktop "$stage/usr/share/applications/szut-link.desktop"
install -Dm644 deploy/szut-link-server.service "$stage/etc/systemd/system/szut-link-server.service"
install -d "$stage/usr/share/doc/szut-link/examples"
install -m644 examples/*.toml "$stage/usr/share/doc/szut-link/examples/"
install -m644 README.md "$stage/usr/share/doc/szut-link/"
tar --owner=0 --group=0 -czf "$out/szut-link-linux-amd64.tar.gz" -C "$stage" usr etc

# Independent client, desktop and server packages. No automatic listener on install.
for name in szut-link szut-link-server szut-link-gui; do
    root="$stage/$name"
    install -d "$root/DEBIAN"
    install -Dm755 "$stage/usr/local/bin/$name" "$root/usr/bin/$name"
    section="Section: net"
    arch=amd64
    deps='libc6 (>= 2.36)'
    case "$name" in
        szut-link)
            deps+=', iproute2'
            install -d "$root/usr/share/doc/$name/examples"
            install -m644 examples/{client,webvpn}.toml "$root/usr/share/doc/$name/examples/"
            ;;
        szut-link-server)
            install -Dm644 examples/server.toml "$root/usr/share/doc/$name/examples/server.toml"
            install -Dm644 deploy/szut-link-server.service "$root/lib/systemd/system/$name.service"
            sed -i 's|/usr/local/bin/|/usr/bin/|' "$root/lib/systemd/system/$name.service"
            ;;
        szut-link-gui)
            deps="szut-link (= $version), python3 (>= 3.11), python3-tk, pkexec"
            section="Suggests: python3-pyqt6.qtwebengine"
            arch=all
            install -Dm644 deploy/szut-link.desktop "$root/usr/share/applications/szut-link.desktop"
            ;;
    esac
    cat > "$root/DEBIAN/control" <<CONTROL
Package: $name
Version: $version
Architecture: $arch
Maintainer: szut-link contributors <noreply@localhost>
Depends: $deps
$section
Description: $name for IPv4 TCP and UDP forwarding over WebSocket
CONTROL
    dpkg-deb --root-owner-group --build "$root" "$out/${name}_${version}_${arch}.deb"
done
(cd "$out" && sha256sum szut-link-linux-amd64.tar.gz "szut-link_${version}_amd64.deb" "szut-link-server_${version}_amd64.deb" "szut-link-gui_${version}_all.deb" > SHA256SUMS)
