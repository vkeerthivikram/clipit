# Building and testing Linux packages

Run from a clean x86-64 checkout on the oldest distribution you intend to support. Use the same toolchain, system packages, checkout path and commit for comparison. Cargo.lock does not pin libc or the linker.

The script uses Bash, GNU binutils (`readelf`), GNU coreutils, GNU tar, awk, grep, gzip, zstd and dpkg-deb. The `--rpm` option also needs rpmbuild, rpmdb and rpm. RPM builds and queries use a temporary database.

```sh
cargo build --locked --release
packaging/build --rpm
cp target/packages/SHA256SUMS /tmp/clipit-first
packaging/build --rpm
diff /tmp/clipit-first target/packages/SHA256SUMS
(cd target/packages && sha256sum -c SHA256SUMS)
```

The packager reads the staged binary's ELF version requirements across all libraries, including libm. It takes the newest mandatory numeric GLIBC version, skips optional weak imports and stops if it cannot determine a minimum. It checks the dependency in each finished Debian, Arch and RPM package. For example, a binary importing `atan2f@GLIBC_2.43` requires glibc 2.43 even if its libc imports alone would permit an earlier version. The tarball has no package manager to enforce this minimum. Record the printed version alongside it.

All formats use the same staged binary and desktop entry. The script compares the extracted Debian and Arch binaries with the input, reads Arch metadata if pacman is available, and lists RPM payloads. The archive contains a usr tree. Source timestamps come from SOURCE_DATE_EPOCH or the commit. SHA256SUMS covers only the current run. Repacking identical input and independently rebuilding identical binaries are separate checks. No signing keys, publishing, network downloads or maintainer scripts are used by the packager. These are evaluation packages using the repository version. Check distro dependencies and test installs before distribution.

## Upgrade and uninstall

First remove the applet from the panel in the target test account. Preserve a private copy of the entire Clipit data folder and cosmic config if rollback is required. A backup contains clipboard material. Do not upload it. Avoid having both a user-local binary and a system package on PATH.

In target/packages choose only the command matching the disposable system.

```sh
sudo apt install ./clipit_*_amd64.deb
sudo dnf install ./clipit-*.x86_64.rpm
sudo pacman -U ./clipit-*.pkg.tar.zst
```

For a local archive extract into a fresh directory and copy the usr/bin and usr/share contents to the corresponding directories under ~/.local. Verify `command -v clipit` and add the applet again. The previous history schema loads in place. v4 settings fall back to v3. Older binaries can discard new snippet fields on save, so restore the private backup with the applet stopped when downgrading.

To uninstall, remove the applet, remove only its shortcut in Settings and use the matching package manager (`sudo apt remove clipit`, `sudo dnf remove clipit`, or `sudo pacman -R clipit`). For source installs use the just uninstall targets. For archive installs remove only the three files listed by the archive. Uninstallation preserves user data. Purge first if desired and review exports, saved conversions and backups separately.

## Flatpak assessment

A standalone sandbox would need a tested way for the host COSMIC panel to discover and spawn the applet, access to Wayland data-control globals and approved D-Bus and settings integration. A Wayland socket alone does not guarantee these. Offline helper binaries and language data would need bundling or an explicit portal design. No Flatpak support is claimed.
