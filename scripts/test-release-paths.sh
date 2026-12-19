#!/usr/bin/env bash
# Checks the release build keeps local paths and licences straight:
#   1. the release config exists (remap flags, cargo-about config, workflow);
#   2. the release binaries carry no /home or /root path (`strings`);
#   3. the tarball ships THIRD_PARTY_LICENSES.html and packs byte-for-byte
#      the same twice;
#   4. the tarball and the .deb carry the whole product: app, CLI, data files,
#      man page and exactly the integration files listed below.
# `--compare A.tar.gz B.tar.gz` checks two builds of one commit (made in
# different checkout paths) hold byte-identical binaries; release.yml uses it.
# `--static` stops after step 1 (fast, no build; what scripts/ci.sh runs).
# Without it the script builds with scripts/release-build.sh, or reuses the
# tarball in RELEASE_DIST when RELEASE_SKIP_BUILD=1 (the pack-twice step is
# then skipped unless the built binaries are still in the target dir).
# No network.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

if [ "${1:-}" = "--compare" ]; then
    [ $# -eq 3 ] && [ -f "$2" ] && [ -f "$3" ] \
        || { echo "usage: $0 --compare <first.tar.gz> <second.tar.gz>" >&2; exit 2; }
    cmp_dir="$(mktemp -d)"
    trap 'rm -rf "$cmp_dir"' EXIT
    mkdir "$cmp_dir/a" "$cmp_dir/b"
    tar -xzf "$2" -C "$cmp_dir/a"
    tar -xzf "$3" -C "$cmp_dir/b"
    status=0
    for bin in agentcenter agentcenter-cli; do
        fa="$(find "$cmp_dir/a" -type f -name "$bin" | head -n1)"
        fb="$(find "$cmp_dir/b" -type f -name "$bin" | head -n1)"
        [ -n "$fa" ] && [ -n "$fb" ] || { echo "FAIL: $bin missing from a tarball"; status=1; continue; }
        sa="$(sha256sum < "$fa" | cut -d' ' -f1)"
        sb="$(sha256sum < "$fb" | cut -d' ' -f1)"
        echo "$bin first=$sa second=$sb"
        [ "$sa" = "$sb" ] || { echo "FAIL: $bin differs between the two builds"; status=1; }
    done
    [ "$status" -eq 0 ] && echo "ok: both builds hold identical binaries"
    exit "$status"
fi

APP_ID=io.github.eduardopin.AgentCenter
# The integration pack, written out by hand: the packer picks its files from
# git, so this list is what notices one that went missing or slipped in.
integration_files=(
    docs/INSTALL_RELEASE.md
    docs/pi-guarded-compaction.md
    docs/slm/model.md
    extensions/pi-control/README.md
    extensions/pi-control/git-snapshot.mjs
    extensions/pi-control/index.ts
    extensions/pi-control/operations.mjs
    extensions/pi-control/transport.mjs
    integrations/pi-guarded-compaction/LICENSE.pi
    integrations/pi-guarded-compaction/NOTICE
    integrations/pi-guarded-compaction/README.md
    integrations/pi-guarded-compaction/guarded-source.mjs
    integrations/pi-guarded-compaction/manifest.json
    integrations/pi-guarded-compaction/package-lock.json
    integrations/pi-guarded-compaction/package.json
    integrations/pi-guarded-compaction/prepare.mjs
    tools/slm/train/verify_model.sh
)
icon_files=("icons/hicolor/scalable/apps/$APP_ID.svg")
for size in 16 32 48 128 256; do
    icon_files+=("icons/hicolor/${size}x${size}/apps/$APP_ID.png")
done

# check_contents LABEL DIR FILE...: every FILE is a non-empty file under DIR.
check_contents() {
    local label=$1 dir=$2 f
    shift 2
    for f in "$@"; do
        [ -s "$dir/$f" ] || fail "$label: missing $f"
    done
}

# check_integrations LABEL DIR: the integration directories under DIR hold the
# listed files and nothing else (no tests, .gitignore or node_modules).
check_integrations() {
    local label=$1 dir=$2 line
    while IFS= read -r line; do
        case "$line" in
            '<'*) fail "$label: missing ${line#< }" ;;
            '>'*) fail "$label: unexpected ${line#> }" ;;
        esac
    done < <(diff <(printf '%s\n' "${integration_files[@]}" | LC_ALL=C sort) \
        <(cd "$dir" 2>/dev/null && find docs extensions integrations tools ! -type d 2>/dev/null | LC_ALL=C sort))
    [ -x "$dir/tools/slm/train/verify_model.sh" ] || fail "$label: verify_model.sh is not executable"
}

fails=0
fail() { echo " - $*"; fails=$((fails + 1)); }
need() { [ -f "$1" ] || fail "missing: $1"; }

echo "release: static checks"
need scripts/release-build.sh
need scripts/release.sh
need scripts/release-deb.sh
need about.toml
need about.hbs
need .github/workflows/release.yml
if [ -f scripts/release-build.sh ]; then
    grep -q -- '--remap-path-prefix' scripts/release-build.sh \
        || fail "scripts/release-build.sh: no --remap-path-prefix"
    grep -q 'cargo about\|cargo-about' scripts/release-build.sh \
        || fail "scripts/release-build.sh: does not run cargo-about"
    grep -q 'THIRD_PARTY_LICENSES.html' scripts/release-build.sh \
        || fail "scripts/release-build.sh: does not pack THIRD_PARTY_LICENSES.html"
fi
if [ -f .github/workflows/release.yml ]; then
    grep -q 'scripts/release.sh' .github/workflows/release.yml \
        || fail "release.yml: does not call scripts/release.sh"
    grep -q 'release-build.sh' scripts/release.sh \
        || fail "scripts/release.sh: does not call scripts/release-build.sh"
    grep -q 'scripts/test-release-paths.sh' .github/workflows/release.yml \
        || fail "release.yml: does not run scripts/test-release-paths.sh"
    grep -q 'test-release-paths.sh --compare' .github/workflows/release.yml \
        || fail "release.yml: does not compare the two builds with --compare"
    if grep -Eq 'gh release (edit|publish)|--draft=false|softprops/action-gh-release' .github/workflows/release.yml; then
        fail "release.yml: publishes the release (it must stay a draft)"
    fi
    if grep -q 'secrets\.' .github/workflows/release.yml; then
        fail "release.yml: reads a repository secret (only github.token is allowed)"
    fi
fi

if [ "$fails" -ne 0 ]; then
    echo "FAIL ($fails)"
    exit 1
fi
[ "${1:-}" = "--static" ] && { echo "ok: release config present (static)"; exit 0; }

dist="${RELEASE_DIST:-dist}"
if [ "${RELEASE_SKIP_BUILD:-0}" != "1" ]; then
    echo "release: building"
    RELEASE_DIST="$dist" bash scripts/release-build.sh
fi

# The exact file this checkout builds, not whatever older release dist/ holds.
version="$(cargo metadata --format-version 1 --no-deps \
    | python3 -I -c 'import json, sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "agentcenter"))')"
tarball="$dist/agentcenter-$version-$(uname -m)-linux.tar.gz"
[ -f "$tarball" ] || { echo "FAIL: $tarball not found"; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
tar -xzf "$tarball" -C "$work"

echo "release: licences in $tarball"
[ -n "$(find "$work" -name THIRD_PARTY_LICENSES.html -size +1k)" ] \
    || fail "tarball has no THIRD_PARTY_LICENSES.html (or it is empty)"

echo "release: tarball contents"
top="$work/$(basename "$tarball" .tar.gz)"
licence_files=(LICENSE NOTICE THIRD_PARTY_LICENSES.html)
[ ! -f COMMERCIAL_LICENSE.md ] || licence_files+=(COMMERCIAL_LICENSE.md)
check_contents tarball "$top" agentcenter agentcenter-cli install.sh "${licence_files[@]}" \
    man/agentcenter-cli.1 "data/$APP_ID.desktop" "data/$APP_ID.gschema.xml" "data/$APP_ID.metainfo.xml" \
    "${icon_files[@]/#/data/}"
check_integrations tarball "$top"

echo "release: strings on the binaries"
bins=0
for name in agentcenter agentcenter-cli; do
    bin="$(find "$work" -type f -name "$name" | head -n1)"
    [ -n "$bin" ] || { fail "tarball has no $name binary"; continue; }
    bins=$((bins + 1))
    hits="$(strings -a "$bin" | grep -E '/(home|root)/' | head -n5 || true)"
    [ -z "$hits" ] || fail "$name embeds a local path: $(echo "$hits" | tr '\n' ' ')"
done

deb="$(find "$dist" -maxdepth 1 -name "agentcenter_*.deb" | head -n1)"
if [ -n "$deb" ]; then
    echo "release: strings on the .deb binaries (same check as the tarball)"
    mkdir "$work/deb"
    dpkg-deb -x "$deb" "$work/deb"
    check_contents .deb "$work/deb/usr" bin/agentcenter bin/agentcenter-cli \
        "${licence_files[@]/#/share/doc/agentcenter/}" share/doc/agentcenter/copyright \
        share/man/man1/agentcenter-cli.1.gz "share/applications/$APP_ID.desktop" \
        "share/glib-2.0/schemas/$APP_ID.gschema.xml" "share/metainfo/$APP_ID.metainfo.xml" \
        "${icon_files[@]/#/share/}"
    check_integrations .deb "$work/deb/usr/share/agentcenter"
    for name in agentcenter agentcenter-cli; do
        bin="$work/deb/usr/bin/$name"
        [ -f "$bin" ] || { fail ".deb has no $name binary"; continue; }
        hits="$(strings -a "$bin" | grep -E '/(home|root)/' | head -n5 || true)"
        [ -z "$hits" ] || fail ".deb $name embeds a local path: $(echo "$hits" | tr '\n' ' ')"
    done
else
    echo "release: no .deb in $dist, skipped"
fi

target_dir="${CARGO_TARGET_DIR:-target}"
if [ -f "$target_dir/release/agentcenter" ] && [ -f "$target_dir/THIRD_PARTY_LICENSES.html" ]; then
    echo "release: packing twice gives the same bytes"
    sum1="$(sha256sum < "$tarball")"
    RELEASE_DIST="$dist" bash scripts/release-build.sh --package-only >/dev/null
    sum2="$(sha256sum < "$tarball")"
    [ "$sum1" = "$sum2" ] || fail "tarball differs between two packs"
else
    echo "release: pack-twice skipped (no built binaries in $target_dir)"
fi

if [ "$fails" -ne 0 ]; then
    echo "FAIL ($fails)"
    exit 1
fi
echo "ok: release binaries are path-free, ship licences and carry the integrations"
