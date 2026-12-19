#!/usr/bin/env bash
# Smoke the .deb through install, upgrade and purge on a clean Ubuntu.
#
#   bash scripts/test-deb-smoke.sh            build both packages and run dpkg
#                                             inside a fresh ubuntu:26.04
#   bash scripts/test-deb-smoke.sh --static   build both packages and inspect
#                                             them with dpkg-deb, no docker
#
# Both packages are built by scripts/release-deb.sh: a previous version
# (0.1.0-alpha.0) and the version in Cargo.toml. Container mode copies real
# ELF binaries from AGENTCENTER_DEB_BINARIES (default CARGO_TARGET_DIR/release,
# else target/release) so agentcenter-cli --version runs inside the image.
# --static builds with stub binaries and checks only the package metadata and
# file list, which is what the ordinary CI job does without a release build.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
root="$(pwd)"

mode=container
case "${1:-}" in
    --static) mode=static ;;
    "") ;;
    *) echo "usage: $0 [--static]" >&2; exit 2 ;;
esac

APP_ID=io.github.eduardopin.AgentCenter
target="${CARGO_TARGET_DIR:-$root/target}"
binaries="${AGENTCENTER_DEB_BINARIES:-$target/release}"
alpha_version=0.1.0-alpha.0
alpha_deb_version="${alpha_version/-/\~}"

command -v dpkg-deb >/dev/null 2>&1 || { echo "test-deb-smoke: dpkg-deb not found (apt install dpkg)" >&2; exit 2; }
command -v cargo >/dev/null 2>&1 || { echo "test-deb-smoke: cargo not found" >&2; exit 2; }
current_version="$(cargo metadata --format-version 1 --no-deps |
    python3 -I -c 'import json, sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "agentcenter"))')"
current_deb_version="${current_version/-/\~}"
host_arch="$(uname -m)"

fail() { echo "test-deb-smoke: FAIL: $*" >&2; exit 1; }
ok() { echo "ok: $*"; }

mkdir -p "$target"
work="$(mktemp -d "$target/deb-smoke.XXXXXX")"
trap 'rm -rf "$work"' EXIT

# The tarball comes from the real packer, fed from a scratch target directory.
make_tarball() {
    local out=$1 fake="$work/target" binary
    mkdir -p "$fake/release"
    if [[ $mode == static ]]; then
        printf '#!/bin/sh\nprintf "agentcenter-cli %s\\n"\n' "$current_version" >"$fake/release/agentcenter-cli"
        printf '#!/bin/sh\nexit 0\n' >"$fake/release/agentcenter"
        chmod 0755 "$fake/release/agentcenter" "$fake/release/agentcenter-cli"
    else
        for binary in agentcenter agentcenter-cli; do
            [[ -f $binaries/$binary ]] ||
                fail "missing $binaries/$binary; build with cargo build --release -p agentcenter -p agentcenter-cli"
            [[ "$(head -c 4 "$binaries/$binary")" == $'\x7fELF' ]] ||
                fail "$binaries/$binary is not an ELF binary; build it with cargo build --release"
        done
        install -m 0755 "$binaries/agentcenter" "$binaries/agentcenter-cli" "$fake/release/"
    fi
    printf '<!doctype html><title>licences fixture</title>\n' >"$fake/THIRD_PARTY_LICENSES.html"
    CARGO_TARGET_DIR="$fake" RELEASE_DIST="$(dirname "$out")" bash scripts/release-build.sh --package-only >/dev/null
    [[ -f $out ]] || fail "release-build.sh did not write $out"
}

build_deb() {
    local tarball=$1 dist=$2 out
    mkdir -p "$dist"
    out="$(RELEASE_DIST="$dist" bash scripts/release-deb.sh "$tarball" | sed -n 's/^release: //p' | tail -n1)"
    [[ -n $out && -f $out ]] || fail "release-deb.sh did not report a .deb for $tarball"
    printf '%s\n' "$out"
}

check_deb() {
    local deb=$1 version=$2 path field
    [[ -f $deb ]] || fail "missing .deb $deb"
    [[ "$(dpkg-deb -f "$deb" Package)" == agentcenter ]] || fail "$deb: wrong Package field"
    [[ "$(dpkg-deb -f "$deb" Version)" == "$version" ]] || fail "$deb: Version is $(dpkg-deb -f "$deb" Version), want $version"
    [[ "$(dpkg-deb -f "$deb" Architecture)" == "$(dpkg-deb -f "$alpha_deb" Architecture)" ]] ||
        fail "$deb: Architecture differs from the previous package"
    for field in libgtk-4-1 libadwaita-1-0; do
        dpkg-deb -f "$deb" Depends | grep -qF "$field" || fail "$deb: Depends does not name $field"
    done
    for path in usr/bin/agentcenter usr/bin/agentcenter-cli usr/share/applications/$APP_ID.desktop \
        usr/share/agentcenter/extensions/pi-control/index.ts \
        usr/share/agentcenter/integrations/pi-guarded-compaction/prepare.mjs; do
        dpkg-deb -c "$deb" | awk '{print $6}' | grep -qx "./$path" || fail "$deb: missing /$path"
    done
}

tarballs="$work/tarballs"
mkdir -p "$tarballs"
alpha_tarball="$tarballs/agentcenter-$alpha_version-$host_arch-linux.tar.gz"
current_tarball="$tarballs/agentcenter-$current_version-$host_arch-linux.tar.gz"
make_tarball "$current_tarball"
# Same contents under the previous version's name: release-deb.sh reads the
# version from the file name.
cp "$current_tarball" "$alpha_tarball"
alpha_deb="$(build_deb "$alpha_tarball" "$work/dist-alpha")"
current_deb="$(build_deb "$current_tarball" "$work/dist-current")"

dpkg --compare-versions "$alpha_deb_version" lt "$current_deb_version" ||
    fail "$alpha_deb_version is not older than $current_deb_version"
check_deb "$alpha_deb" "$alpha_deb_version"
check_deb "$current_deb" "$current_deb_version"
ok "previous $alpha_deb_version and current $current_deb_version packages carry the expected metadata and files"

if [[ $mode == static ]]; then
    echo "test-deb-smoke: ok (static)"
    exit 0
fi

command -v docker >/dev/null 2>&1 || fail "docker is required for the container smoke (use --static to skip it)"
docker info >/dev/null 2>&1 || fail "docker daemon is not reachable"

cat >"$work/container-smoke.sh" <<'CONTAINER'
#!/usr/bin/env bash
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y --no-install-recommends libgtk-4-1 libadwaita-1-0

dpkg -i "$ALPHA_DEB"
[[ "$(dpkg-query -W -f='${Version}' agentcenter)" == "$ALPHA_VERSION" ]]
[[ -f /usr/share/applications/$APP_ID.desktop ]]
agentcenter-cli --version | grep -qx "agentcenter-cli $CLI_VERSION"
[[ -f /usr/share/agentcenter/extensions/pi-control/index.ts ]]
[[ -f /usr/share/agentcenter/integrations/pi-guarded-compaction/prepare.mjs ]]
ldd /usr/bin/agentcenter >/tmp/ldd
if grep 'not found' /tmp/ldd; then exit 1; fi

export XDG_STATE_HOME=/root/.local/state
mkdir -p "$XDG_STATE_HOME/agentcenter"
printf 'keep this state\n' >"$XDG_STATE_HOME/agentcenter/smoke-state"
state_before="$(sha256sum <"$XDG_STATE_HOME/agentcenter/smoke-state")"

dpkg -i "$CURRENT_DEB"
[[ "$(dpkg-query -W -f='${Version}' agentcenter)" == "$CURRENT_VERSION" ]]
agentcenter-cli --version | grep -qx "agentcenter-cli $CLI_VERSION"
[[ "$(sha256sum <"$XDG_STATE_HOME/agentcenter/smoke-state")" == "$state_before" ]]
echo "ok: upgrade kept the user state file"

dpkg --purge agentcenter
[[ ! -e /usr/bin/agentcenter ]]
[[ ! -e /usr/bin/agentcenter-cli ]]
[[ ! -e /usr/share/applications/$APP_ID.desktop ]]
[[ ! -e /usr/share/agentcenter ]]
[[ -z "$(dpkg-query -W agentcenter 2>/dev/null)" ]]
[[ -f "$XDG_STATE_HOME/agentcenter/smoke-state" ]]
[[ "$(sha256sum <"$XDG_STATE_HOME/agentcenter/smoke-state")" == "$state_before" ]]
echo "ok: purge removed the package files and kept the user state file"
CONTAINER
chmod 0755 "$work/container-smoke.sh"

docker run --rm -v "$work:/smoke:ro" \
    -e ALPHA_DEB="/smoke/dist-alpha/$(basename "$alpha_deb")" \
    -e CURRENT_DEB="/smoke/dist-current/$(basename "$current_deb")" \
    -e ALPHA_VERSION="$alpha_deb_version" \
    -e CURRENT_VERSION="$current_deb_version" \
    -e CLI_VERSION="$current_version" \
    -e APP_ID="$APP_ID" \
    ubuntu:26.04 bash /smoke/container-smoke.sh

echo "test-deb-smoke: ok (clean container: install, upgrade, purge)"
