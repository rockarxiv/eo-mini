#!/usr/bin/env bash
# Builds eom and the tray for a target and packs them into its release
# archive, with a checksum. release.yml publishes the result and ci.yml runs
# the same on every push, so a release isn't the first time it's tried.
#
#   .github/scripts/build-release.sh x86_64-unknown-linux-musl
set -euo pipefail
target="$1"
# eom is static on Linux. The tray can't be: it uses the desktop's own GTK and
# WebKitGTK, so it's built for glibc.
tray_target="${target/linux-musl/linux-gnu}"
cargo build --locked --release --target "$target"
cargo build --locked --release -p eom-tray --target "$tray_target"

dir="eom-$target"
exe=""
case "$target" in *windows*) exe=".exe" ;; esac
rm -rf "$dir"
mkdir "$dir"
cp "target/$target/release/eom$exe" "target/$tray_target/release/eom-tray$exe" LICENSE README.md INSTALL.md "$dir/"
if [ -n "$exe" ]; then
  # Windows' own tar (bsdtar) writes the zip that eom self-update unpacks with it.
  /c/Windows/System32/tar.exe -a -cf "$dir.zip" "$dir"
  sha256sum "$dir.zip" > "$dir.zip.sha256"
else
  tar -czf "$dir.tar.gz" "$dir"
  shasum -a 256 "$dir.tar.gz" > "$dir.tar.gz.sha256"
fi
