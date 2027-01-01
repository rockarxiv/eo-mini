#!/usr/bin/env bash
# loop.sh early|settled SECONDS: try-release.sh again and again, with what the trays say.
set -uo pipefail
mode="$1"; secs="$2"
dir="$(cygpath -m "$PWD/eom-x86_64-pc-windows-msvc")"
reg query 'HKLM\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}' //v pv || true
runs=0; bad=0; SECONDS=0
while [ $SECONDS -lt "$secs" ]; do
  runs=$((runs+1))
  tmp="$(cygpath -m "$(mktemp -d)")"
  export EOM_DATA_DIR="$tmp/data" EOM_CONFIG_DIR="$tmp/config" EOM_TRAY_PROBE="$tmp/probe.log"
  mkdir "$tmp/bin"; cp "$dir"/eom* "$tmp/bin/"
  "$tmp/bin/eom" install >/dev/null
  "$tmp/bin/eom-tray" 2>"$tmp/old.err" &
  old=$!
  for _ in $(seq 100); do [ -s "$tmp/data/tray.running" ] && break; sleep 0.2; done
  [ "$mode" = settled ] && sleep 6
  "$tmp/bin/eom" self-update --from "$dir.zip" >"$tmp/said" 2>&1
  if grep -q "and started it again" "$tmp/said"; then ok=1; else ok=0; fi
  wait "$old"; code=$?
  closed="$("$tmp/bin/eom-tray" --close 2>&1)"
  [ "$closed" = tray ] || ok=0
  if [ $ok = 0 ]; then
    bad=$((bad+1))
    echo "=== FAILED run $runs (old tray's code $code, closed: $closed)"
    grep tray "$tmp/said"; cat "$tmp/probe.log" "$tmp/old.err"
    powershell -NoProfile -Command "Get-CimInstance Win32_Process -Filter \"Name='msedgewebview2.exe'\" | ForEach-Object { \$_.ProcessId.ToString() + ' parent ' + \$_.ParentProcessId + ' ' + \$_.CreationDate.ToString('HH:mm:ss.fff') + ' ' + (\$_.CommandLine -replace '^.*?(--type=\S+|--embedded-browser-webview=1).*--user-data-dir=(\S+).*\$','\$1 \$2') }"
  elif [ $((runs % 20)) = 1 ]; then
    echo "--- run $runs fine"; cat "$tmp/probe.log"
  fi
done
echo "TOTAL $mode: $bad of $runs failed"
