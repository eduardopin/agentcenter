#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

tarball="${1:-}"
[ -f "$tarball" ] || { echo "usage: $0 <release.tar.gz>" >&2; exit 2; }
tarball="$(cd "$(dirname "$tarball")" && pwd)/$(basename "$tarball")"
dist="${RELEASE_DIST:-dist}"

APP_ID=io.github.eduardopin.AgentCenter
tarball_name="$(basename "$tarball")"
if ! [[ "$tarball_name" =~ ^agentcenter-(.+)-[^-]+-linux\.tar\.gz$ ]]; then
    echo "release-deb: invalid tarball filename: $tarball_name" >&2
    exit 2
fi
version="${BASH_REMATCH[1]}"
deb_version="${version/-/\~}"
case "$(uname -m)" in
    x86_64) arch=amd64 ;;
    aarch64) arch=arm64 ;;
    *) echo "release-deb: no Debian architecture for $(uname -m)" >&2; exit 2 ;;
esac

if [ -z "${SOURCE_DATE_EPOCH:-}" ]; then
    SOURCE_DATE_EPOCH="$(git log -1 --format=%ct 2>/dev/null || echo 0)"
fi
export SOURCE_DATE_EPOCH

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
tar -xzf "$tarball" -C "$stage"
src="$(find "$stage" -mindepth 1 -maxdepth 1 -type d | head -n1)"
pkg="$stage/pkg"

install -d "$pkg/DEBIAN" "$pkg/usr/bin" "$pkg/usr/share/doc/agentcenter" \
    "$pkg/usr/share/applications" "$pkg/usr/share/metainfo" \
    "$pkg/usr/share/glib-2.0/schemas" "$pkg/usr/share/man/man1"
install -m 0755 "$src/agentcenter" "$src/agentcenter-cli" "$pkg/usr/bin/"
install -m 0644 "$src/THIRD_PARTY_LICENSES.html" "$src/LICENSE" "$src/NOTICE" "$pkg/usr/share/doc/agentcenter/"
commercial=""
if [ -f "$src/COMMERCIAL_LICENSE.md" ]; then
    install -m 0644 "$src/COMMERCIAL_LICENSE.md" "$pkg/usr/share/doc/agentcenter/"
    commercial=$'\n Commercial use: see /usr/share/doc/agentcenter/COMMERCIAL_LICENSE.md.'
fi
cat > "$pkg/usr/share/doc/agentcenter/copyright" <<COPYRIGHT
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: AgentCenter
Source: https://github.com/eduardopin/agentcenter

Files: *
Copyright: 2026 Eduardo José Pin and the AgentCenter contributors
License: PolyForm-Noncommercial-1.0.0
 See /usr/share/doc/agentcenter/LICENSE, /usr/share/doc/agentcenter/NOTICE,
 and /usr/share/doc/agentcenter/THIRD_PARTY_LICENSES.html for the full
 license text and bundled third-party notices.$commercial
 .
 The Pi integration carries the MIT notice of Pi in
 /usr/share/agentcenter/integrations/pi-guarded-compaction/LICENSE.pi.
COPYRIGHT
chmod 0644 "$pkg/usr/share/doc/agentcenter/copyright"
install -m 0644 "$src/data/$APP_ID.desktop" "$pkg/usr/share/applications/"
install -m 0644 "$src/data/$APP_ID.metainfo.xml" "$pkg/usr/share/metainfo/"
install -m 0644 "$src/data/$APP_ID.gschema.xml" "$pkg/usr/share/glib-2.0/schemas/"
gzip -n -9 -c "$src/man/agentcenter-cli.1" > "$pkg/usr/share/man/man1/agentcenter-cli.1.gz"
chmod 0644 "$pkg/usr/share/man/man1/agentcenter-cli.1.gz"
(cd "$src/data/icons" && find . -type f -print0 | while IFS= read -r -d '' f; do
    install -D -m 0644 "$f" "$pkg/usr/share/icons/$f"
done)
# The integration pack keeps the tarball's layout, so its relative links hold.
install -d "$pkg/usr/share/agentcenter"
cp -r "$src/docs" "$src/extensions" "$src/integrations" "$src/tools" "$pkg/usr/share/agentcenter/"
chmod -R u=rwX,go=rX "$pkg"

# From the file sizes, not du: allocated blocks depend on the build filesystem.
size_kb="$(find "$pkg" -path "$pkg/DEBIAN" -prune -o -type f -printf '%s\n' \
    | awk '{ kb += int(($1 + 1023) / 1024) } END { print kb + 0 }')"
cat > "$pkg/DEBIAN/control" <<CONTROL
Package: agentcenter
Version: $deb_version
Architecture: $arch
Maintainer: AgentCenter maintainers <noreply@users.noreply.github.com>
Installed-Size: $size_kb
Depends: libgtk-4-1 (>= 4.22), libadwaita-1-0 (>= 1.9)
Section: utils
Priority: optional
Homepage: https://github.com/eduardopin/agentcenter
Description: See what each AI coding session costs your machine
 AgentCenter is a GTK4 + libadwaita resource monitor for AI coding
 sessions, with a companion command line tool, agentcenter-cli.
CONTROL

find "$pkg" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
mkdir -p "$dist"
out="$dist/agentcenter_${deb_version}_${arch}.deb"
dpkg-deb --root-owner-group -Zxz --build "$pkg" "$out" >/dev/null
echo "release: $out"
