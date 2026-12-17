# Supported platforms

AgentCenter runs on Linux with Rust 1.99, GTK 4.20 and libadwaita 1.8, on
Wayland or X11. Ubuntu 26.04 LTS is the only distribution in CI. macOS and
Windows are out of scope for v1.0.

## Distribution matrix

The minimums come from `Cargo.toml` (`rust-version = "1.99"`) and
`crates/agentcenter/Cargo.toml` (`gtk4` feature `v4_20`, `libadwaita` feature
`v1_8`). The package versions below were read from the distribution archives
on 2026-12-17.

| Distribution | GTK4 | libadwaita | Rust | Display | Status |
|---|---|---|---|---|---|
| Ubuntu 26.04 LTS | 4.22.4 | 1.9.1 | 1.99 | Wayland, X11 | Supported, in CI |
| Ubuntu 24.04 LTS | 4.14.5 | 1.5.0 | 1.99 | Wayland, X11 | Below floor |
| Debian 13 Trixie | 4.18.6 | 1.7.6 | 1.99 | Wayland, X11 | Below floor |
| Debian 14 (forky, sid) | 4.24.1 | 1.10.0 | 1.99 | Wayland, X11 | Meets floor, not in CI |
| Fedora 42 | 4.18.6 | 1.7.12 | 1.99 | Wayland, X11 | Below floor |
| Fedora 43 | 4.20.4 | 1.8.8 | 1.99 | Wayland, X11 | Meets floor, not in CI |
| Fedora 44 | 4.22.5 | 1.9.4 | 1.99 | Wayland, X11 | Meets floor, not in CI |
| Arch Linux | 4.24.2 | 1.10.0 | 1.99 | Wayland, X11 | Meets floor, not in CI |

"Meets floor" means the archive versions satisfy GTK 4.20 and libadwaita 1.8.
Only Ubuntu 26.04 LTS runs the build in CI. The runtime captures below were
executed on GTK 4.22.4 and libadwaita 1.9.1 (Ubuntu 26.04), while the
compile-time checks pinned the `v4_20` and `v1_8` features.

Broadway is the headless backend the GUI tests use, not a desktop target.

Ubuntu 24.04 LTS ships GTK 4.14 and libadwaita 1.5, and Debian 13 ships GTK
4.18.6, so both stay below the GTK 4.20 floor even though Debian 13 reaches
libadwaita 1.7. Fedora 42 fails on both minimums.

`ubuntu-26.04` is the only GitHub-hosted Ubuntu image that meets the floor.
The `ubuntu-24.04` image ships GTK 4.14.5 and libadwaita 1.5.0, so the
workflow keeps both jobs on `ubuntu-26.04`.

## API floor

GTK 4.20 is the lowest version that compiles `crates/agentcenter`. The code
calls these 4.20 APIs:

- `gtk::InterfaceColorScheme` and `gtk::CssProvider::set_prefers_color_scheme`
  in `app.rs`, `token_map.rs`, `machine_strip.rs`,
  `examples/pi_controls_fixture.rs` and `examples/memory_map_render.rs`,
  including the tests.
- `gtk::InterfaceContrast` and `gtk::CssProvider::set_prefers_contrast` in
  `app.rs` only.

A probe with the `v4_18` feature fails to compile with `cannot find
InterfaceColorScheme in gtk`. The `v4_20` feature compiles with zero errors.
No 4.22 API is called.

libadwaita 1.8 is the lowest version. `adw::WrapBox::remove_all` in
`map_page.rs` was added in 1.8. A probe with the `v1_7` feature fails with
`no method named remove_all found for struct WrapBox`. The 1.7 widgets
`adw::ToggleGroup` in `map_page.rs` and `adw::InlineViewSwitcher` in
`window.rs` set the floor at 1.7; `remove_all` raises it to 1.8. No 1.9 API is
called.

The final pair, GTK 4.20 and libadwaita 1.8, builds with zero errors and the
crate suite passes: 566 passed, 0 failed, 3 ignored. `cargo clippy --workspace
--all-targets -- -D warnings` also passes.

## Display backends

Both captures run the `tipico-40` fixture at 1280x800 through the mechanism in
`scripts/capture-gui.sh`: `AGENTCENTER_SNAPSHOT_JSON` feeds the window and
`AGENTCENTER_SCREENSHOT` writes the PNG. The temporary files were deleted
after the dimensions were read.

| Backend | Environment | Result |
|---|---|---|
| Wayland | `GDK_BACKEND=wayland`, GTK 4.22.4, libadwaita 1.9.1 | PNG 1280x800, 156441 bytes, `band_px=102` |
| X11 | `GDK_BACKEND=x11`, GTK 4.22.4, libadwaita 1.9.1 | PNG 1280x800, 159388 bytes, `band_px=102`; `libEGL` reported no DRI3 device and rendered in software |
| Broadway | private `gtk4-broadwayd` with `scripts/broadway-browser.py` at 1920x1080, no Wayland or X11 display | 566 passed, 0 failed, 3 ignored, 212.63 s |

### Broadway in CI

`scripts/ci.sh` checks for `DISPLAY`, `WAYLAND_DISPLAY` and `BROADWAY_DISPLAY`
before the workspace tests. When none is set, it starts a private
`gtk4-broadwayd` on a loopback port, with a display name unique to the PID, and
runs `scripts/broadway-browser.py` as a stand-in browser at 1920x1080 that
acknowledges frames. The tests then run with `GDK_BACKEND=broadway`. A
Broadway backend with no browser stalls at about one frame per second, which
the GUI tests cannot use, so the stand-in browser stays in the gate. The
`libgtk-4-bin` package installed by the workflow provides `gtk4-broadwayd`.

## CI

`.github/workflows/ci.yml` runs the jobs `ci` and `install-smoke` on
`ubuntu-26.04`, and keeps the APT fallback to the `resolute` archive when the
runner image does not publish `libgtk-4-dev` yet.

`scripts/ci.sh` is the single gate. It requires `gtk4 >= 4.20` and
`libadwaita-1 >= 1.8` through pkg-config, and it runs
`scripts/test-platform-matrix.sh`, which fails when this file, `README.md`,
`install.sh`, `Cargo.toml`, `crates/agentcenter/Cargo.toml`, `scripts/ci.sh`
and the workflow stop agreeing on a minimum. It also fails when `install.sh`
or `scripts/ci.sh` names a `gtk4:` or `libadwaita-1:` version other than the
floor, and when `README.md` or `install.sh` states a different GTK or
libadwaita requirement.

### Debian package

`scripts/release-deb.sh` pins `libgtk-4-1 (>= 4.22)` and
`libadwaita-1-0 (>= 1.9)` in the `.deb` control file on purpose: the package
targets Ubuntu 26.04 LTS only, which ships GTK 4.22.4 and libadwaita 1.9.1.
Source builds keep the lower floor of GTK 4.20 and libadwaita 1.8, because
the crate features and the `install.sh` check target the oldest libraries
that compile the code. `scripts/test-release-workflow.sh` asserts both `.deb`
bounds.
