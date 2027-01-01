#!/usr/bin/env bash
# loop.sh early|settled SECONDS OLD_FOLDER NEW_ZIP: an update of a running
# tray again and again, with what the trays say. OWN=1: the new tray gets a
# web view folder of its own.
set -uo pipefail
mode="$1"; secs="$2"; old_dir="$(cygpath -m "$3")"; zip="$(cygpath -m "$4")"
logs=1; grep -qa EOM_TRAY_PROBE "$(dirname "$zip")"/eom-*/eom-tray.exe || logs=0
runs=0; bad=0; waited=0; longest=0; SECONDS=0
while [ $SECONDS -lt "$secs" ]; do
  runs=$((runs+1))
  tmp="$(cygpath -m "$(mktemp -d)")"
  log="$tmp/probe.log"; : > "$log"
  export EOM_DATA_DIR="$tmp/data" EOM_CONFIG_DIR="$tmp/config" EOM_TRAY_PROBE="$log"
  mkdir "$tmp/bin"; cp "$old_dir"/eom*.exe "$tmp/bin/"
  "$tmp/bin/eom" install >/dev/null
  "$tmp/bin/eom-tray" 2>"$tmp/old.err" &
  old=$!
  for _ in $(seq 100); do [ -s "$tmp/data/tray.running" ] && break; sleep 0.2; done
  [ "$mode" = settled ] && sleep 6
  own=(); [ "${OWN:-}" = 1 ] && own=(env "WEBVIEW2_USER_DATA_FOLDER=$tmp/own")
  "${own[@]}" "$tmp/bin/eom" self-update --from "$zip" >"$tmp/said" 2>&1
  if grep -q "and started it again" "$tmp/said"; then ok=1; else ok=0; fi
  wait "$old"; code=$?
  if [ $logs = 1 ] && [ $ok = 1 ]; then
    new="$(grep claimed "$log" | tail -1 | awk '{print $3}')"
    for _ in $(seq 200); do grep -q "pid $new web view made" "$log" && break; sleep 0.2; done
    grep -q "pid $new web view made" "$log" || ok=0
    if grep -q "pid $new no web view" "$log"; then
      waited=$((waited+1))
      took=$(( $(grep "pid $new web view made" "$log" | awk '{print $1}') - $(grep "pid $new web view begins" "$log" | awk '{print $1}') ))
      [ $took -gt $longest ] && longest=$took
    fi
  fi
  closed="$("$tmp/bin/eom-tray" --close 2>&1)"
  [ "$closed" = tray ] || ok=0
  if [ $ok = 0 ]; then
    bad=$((bad+1))
    echo "=== FAILED run $runs (old tray's code $code, closed: $closed)"
    grep tray "$tmp/said"; grep -v "asked\|loop closes" "$log"; cat "$tmp/old.err"
  elif [ $((runs % 40)) = 1 ]; then
    echo "--- run $runs fine"; grep -v "asked\|loop closes" "$log"
  fi
done
echo "TOTAL $mode own=${OWN:-0}: $bad of $runs failed; $waited waited for the folder, $longest ms at most (logs=$logs)"
