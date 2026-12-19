# Install a release

This page covers releases that carry the integrations. If the
[releases page](https://github.com/eduardopin/agentcenter/releases) is empty,
none is published yet: [build from source](https://github.com/eduardopin/agentcenter#quick-install). A
release has three files:

| File | What it is |
| --- | --- |
| `agentcenter_VERSION_amd64.deb` | Package for Ubuntu 26.04 LTS |
| `agentcenter-VERSION-x86_64-linux.tar.gz` | The same programs and files, installed for your user only |
| `SHA256SUMS` | Checksums of the other two |

Both packages hold the desktop app (`agentcenter`), the command line tool
(`agentcenter-cli`), the menu entry, icons, settings schema, man page and the
[integrations](#integrations). Linux only.

## Check the download

Put the files in one directory and run:

```sh
sha256sum --ignore-missing -c SHA256SUMS
```

Every file you downloaded must print `OK`. The checksum shows the download is
intact. The build attestation shows that this repository's release workflow
built the file; checking it needs the [GitHub CLI](https://cli.github.com/),
signed in:

```sh
gh attestation verify agentcenter-VERSION-x86_64-linux.tar.gz \
  --repo eduardopin/agentcenter \
  --signer-workflow eduardopin/agentcenter/.github/workflows/release.yml
```

Run it again with the name of the `.deb` if that is the file you downloaded.

## Install

### Debian package

```sh
sudo apt install ./agentcenter_VERSION_amd64.deb
```

apt installs GTK and libadwaita if they are missing. Install a newer `.deb` the
same way to update.

### Tarball

The programs are built on Ubuntu 26.04 and need its GTK 4 and libadwaita
libraries (`sudo apt install libgtk-4-1 libadwaita-1-0`).

```sh
tar -xzf agentcenter-VERSION-x86_64-linux.tar.gz
cd agentcenter-VERSION-x86_64-linux
bash install.sh
```

This copies the bundled programs to `~/.local/bin` and adds the menu entry,
icons, settings schema and man page under `~/.local/share`. It compiles nothing
and does not use `sudo`. `--prefix DIR` installs somewhere else. The integrations
stay in the unpacked directory, so keep it if you use them.

## Remove

| Installed from | Command |
| --- | --- |
| Debian package | `sudo apt remove agentcenter` |
| Tarball | `bash install.sh --uninstall` in the unpacked directory, with the same `--prefix` if you used one |

Neither command deletes your own files, such as the handoffs in
`~/.local/state/agentcenter`.

## Integrations

The integrations are optional and nothing turns them on for you. In the tarball
they are in the unpacked directory. The `.deb` puts them in
`/usr/share/agentcenter`, with the same layout:

| Path | What it is |
| --- | --- |
| `extensions/pi-control/` | Pi extension behind the Handoff and Compact buttons |
| `integrations/pi-guarded-compaction/` | Builds the private Pi 0.87.0 runtime that extension needs |
| `tools/slm/train/verify_model.sh` | Checks the optional local model file, described in `docs/slm/model.md` |

Preparing the Pi runtime writes files next to the integration, and
`/usr/share/agentcenter` belongs to root. After installing the `.deb`, work
from a copy:

```sh
cp -rT /usr/share/agentcenter ~/agentcenter-integrations
cd ~/agentcenter-integrations
```

Then follow `integrations/pi-guarded-compaction/README.md` and
`extensions/pi-control/README.md` from that directory. Where they say
"checkout", read "this directory", and keep it in place: the prepared runtime
loads its verifier from there. The test suites and the model training scripts
those pages mention are only in the source repository. The model file itself is
not part of either package.
