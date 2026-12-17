#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

fail() {
    echo "platform-matrix: $*" >&2
    exit 1
}

rust=$(sed -n 's/^rust-version = "\([0-9][0-9.]*\)"/\1/p' Cargo.toml)
[[ -n $rust ]] || fail "Cargo.toml has no rust-version"

gtk=$(sed -n 's/^gtk = .*"v4_\([0-9][0-9]*\)".*/4.\1/p' crates/agentcenter/Cargo.toml)
[[ -n $gtk ]] || fail "crates/agentcenter/Cargo.toml has no gtk4 v4_NN feature flag"

adw=$(sed -n 's/^adw = .*"v1_\([0-9][0-9]*\)".*/1.\1/p' crates/agentcenter/Cargo.toml)
[[ -n $adw ]] || fail "crates/agentcenter/Cargo.toml has no libadwaita v1_N feature flag"

for doc in docs/PLATFORMS.md README.md; do
    [[ -f $doc ]] || fail "missing $doc"
    grep -Fq "GTK $gtk" "$doc" || fail "$doc does not state GTK $gtk"
    grep -Fq "libadwaita $adw" "$doc" || fail "$doc does not state libadwaita $adw"
    grep -Fq "Rust $rust" "$doc" || fail "$doc does not state Rust $rust"
done

grep -Fq "Wayland" README.md || fail "README.md does not name Wayland"
grep -Fq "X11" README.md || fail "README.md does not name X11"
grep -Fq "docs/PLATFORMS.md" README.md || fail "README.md does not link docs/PLATFORMS.md"

grep -Fq "gtk4:$gtk" scripts/ci.sh || fail "scripts/ci.sh requires gtk4 $gtk"
grep -Fq "libadwaita-1:$adw" scripts/ci.sh || fail "scripts/ci.sh requires libadwaita-1 $adw"
grep -Fq "test-platform-matrix.sh" scripts/ci.sh || fail "scripts/ci.sh does not run this check"

grep -Fq "gtk4:$gtk" install.sh || fail "install.sh requires gtk4 $gtk"
grep -Fq "libadwaita-1:$adw" install.sh || fail "install.sh requires libadwaita-1 $adw"
grep -Fq "GTK >= $gtk and libadwaita >= $adw" install.sh \
    || fail "install.sh error message does not state the GTK $gtk / libadwaita $adw floor"

for file in install.sh scripts/ci.sh; do
    [[ -f $file ]] || fail "missing $file"
    while IFS= read -r pair; do
        [[ -n $pair ]] || continue
        case $pair in
            "gtk4:$gtk" | "libadwaita-1:$adw") ;;
            *) fail "$file requires $pair, the floor is gtk4:$gtk and libadwaita-1:$adw" ;;
        esac
    done <<< "$(grep -oE '(gtk4|libadwaita-1):[0-9]+\.[0-9]+' "$file" || true)"
done

for file in README.md install.sh; do
    while IFS= read -r claim; do
        [[ -n $claim ]] || continue
        case $claim in
            "GTK >= $gtk" | "libadwaita >= $adw") ;;
            *) fail "$file states the stale floor '$claim', the floor is GTK >= $gtk and libadwaita >= $adw" ;;
        esac
    done <<< "$(grep -ohE '(GTK|libadwaita) >= [0-9]+\.[0-9]+' "$file" || true)"
done

grep -Fq "RUST_TOOLCHAIN: \"$rust" .github/workflows/ci.yml \
    || fail ".github/workflows/ci.yml does not pin Rust $rust"
grep -Fq "runs-on: ubuntu-26.04" .github/workflows/ci.yml \
    || fail ".github/workflows/ci.yml does not run on ubuntu-26.04"
if grep -Fq "runs-on: ubuntu-24.04" .github/workflows/ci.yml; then
    fail ".github/workflows/ci.yml runs on ubuntu-24.04, below the GTK4 floor"
fi
grep -Fq "ubuntu-resolute-fallback.sources" .github/workflows/ci.yml \
    || fail ".github/workflows/ci.yml lost the Ubuntu resolute APT fallback"
grep -Fq "test-platform-matrix.sh" .github/workflows/ci.yml \
    || fail ".github/workflows/ci.yml does not run this check"

grep -Fq "out of scope" docs/PLATFORMS.md || fail "docs/PLATFORMS.md does not scope out other platforms"
grep -Fq "macOS" docs/PLATFORMS.md || fail "docs/PLATFORMS.md does not name macOS"
grep -Fq "Windows" docs/PLATFORMS.md || fail "docs/PLATFORMS.md does not name Windows"

echo "platform-matrix: Rust $rust, GTK $gtk, libadwaita $adw agree across docs, Cargo.toml and CI"
