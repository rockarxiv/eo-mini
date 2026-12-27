#!/usr/bin/env bash
# Tries what build-release.sh packed on this desktop: installs eom and the
# tray from its folder, starts the tray, has eom self-update from the archive,
# and checks that a new tray runs in the old one's place.
#
#   .github/scripts/try-release.sh x86_64-unknown-linux-musl
set -euo pipefail
dir="$PWD/eom-$1"
tmp="$(mktemp -d)"
if command -v cygpath >/dev/null; then tmp="$(cygpath -m "$tmp")"; dir="$(cygpath -m "$dir")"; fi
export EOM_DATA_DIR="$tmp/data" EOM_CONFIG_DIR="$tmp/config"
mkdir "$tmp/bin"
cp "$dir"/eom* "$tmp/bin/"
"$tmp/bin/eom" install
"$tmp/bin/eom-tray" --version
"$tmp/bin/eom-tray" &
old=$!
for _ in $(seq 100); do [ -s "$tmp/data/tray.running" ] && break; sleep 0.2; done

archive="$(ls "$dir".tar.gz "$dir".zip 2>/dev/null || true)"
"$tmp/bin/eom" self-update --from "$archive" | tee "$tmp/said"
grep -q "and started it again" "$tmp/said"
wait "$old"   # it closed itself, so this gives its exit code

closed="$("$tmp/bin/eom-tray" --close)"
echo "running after the update: $closed"
[ "$closed" = tray ]
