#!/usr/bin/env bash
# The live suite, with no hands: kvmdeck types through the real KVM, and the judge counts what arrives on this
# PC, character by character. For when this PC is the one the KVM controls (its USB keyboard is plugged in here).
# The judge's window covers the screen while a round runs, so keep your hands off this PC until it ends.
#   live.sh HOST [ROUNDS]      ROUNDS for each case, default 5
set -u
host=${1:?usage: live.sh HOST [ROUNDS]}; rounds=${2:-5}
export DISPLAY=${DISPLAY:-:0} XAUTHORITY=${XAUTHORITY:-/run/user/$(id -u)/gdm/Xauthority}
here=$(cd "$(dirname "$0")" && pwd); bin=$here/../target/release/kvmdeck; judge=$here/judge.sh; tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
kbd=${KVM_KEYBOARD:-Glinet}; roadmap='ROADMAP.md, "The live keyboard suite cannot run as it is written"'
# Everything this computer can check alone comes first: on the wrong computer, nothing reaches the KVM at all.
[ -x "$bin" ] || { echo "live: build first: cargo build --release"; exit 1; }
for t in xinput xmodmap xdotool zenity; do
  command -v "$t" >/dev/null || { echo "live: $t is missing here, and the judge needs it to count what arrives. Nothing was sent to $host."; exit 1; }
done
xinput list >/dev/null 2>&1 || { echo "live: cannot read this computer's keyboards on DISPLAY=$DISPLAY: run it from the desktop session. Nothing was sent to $host."; exit 1; }
id=$(xinput list 2>/dev/null | grep -i "$kbd" | grep -i 'slave *keyboard' | sed -n 's/.*id=\([0-9]*\).*/\1/p' | head -1)
[ -n "$id" ] || { cat <<EOF
live: the KVM's keyboard is not plugged in here: xinput lists no keyboard named like "$kbd" (KVM_KEYBOARD names
      another). Nothing was sent to $host.
      Why: the judge counts what the KVM types by listening to that keyboard, so it can only run on the computer
      the KVM controls, and live.sh types nothing that no judge is waiting for. Run live.sh on that computer.
      If that computer cannot reach $host itself, live.sh cannot run on either one yet:
      see $roadmap.
      What can be done by hand: whoever sits at the controlled computer starts the judge there,
        bash e2e/judge.sh --line "the quick brown fox"
      and only once its window covers the screen is the same line typed from the computer that reaches the KVM,
        kvmdeck type $host "the quick brown fox"
EOF
  exit 1; }
said=$("$bin" check "$host" 2>&1) || {
  echo "live: $host is not ready. ${said//$'\n'/ }"
  case $said in *"cannot reach"* | *"cannot find"*) echo "      If only another computer can reach $host, see $roadmap." ;; esac
  exit 1; }
held() { local names; names=$(xmodmap -pke); xinput query-state "$id" 2>/dev/null | sed -n 's/.*key\[\([0-9]*\)\]=down.*/\1/p' | while read -r c; do echo "$names" | awk -v c="$c" '$2==c {printf "%s ", $4}'; done; }
plain="the quick brown fox jumps over the lazy dog 1234567890"
all='The Quick Brown Fox ~!@#$%^&*()_+{}|:"<>? `-=[]\;'"'"',./ 0123456789'
must_fail=0

echo "== 1. let go of every key =="
before=$(held); "$bin" release "$host" > "$tmp/release" 2>&1 || { echo "   kvmdeck release failed: $(cat "$tmp/release")"; must_fail=1; }; sleep 0.5; after=$(held)
echo "   down before: ${before:-none} | down after: ${after:-none}"; [ -z "$after" ] || must_fail=1

# one case: NAME LINE [kvmdeck options...]: ROUNDS rounds, then one summary line. Sets $passed.
run_case() {
  local name=$1 line=$2; shift 2; passed=0; local r log last=""
  for r in $(seq 1 "$rounds"); do
    log=$tmp/log; rm -f "$tmp/done"
    bash "$judge" --device "$kbd" --label "$(echo "$name" | tr -c 'a-z0-9\n' '-')-$r" --seconds 60 --line "$line" --done-file "$tmp/done" > "$log" 2>&1 & local j=$!
    for _ in $(seq 1 100); do grep -q '^READY' "$log" && break; kill -0 $j 2>/dev/null || break; sleep 0.1; done
    # type only once the judge's window has the keyboard: otherwise the keys would land in a real window
    if grep -q '^READY' "$log"; then "$bin" type "$host" "$line" "$@" > "$tmp/typed" 2>&1 || echo "   round $r: kvmdeck could not send: $(cat "$tmp/typed")"; fi
    touch "$tmp/done"
    if wait $j; then passed=$((passed + 1)); else sed -n '/^kvmdeck judge on/,$p' "$log" | sed -n '2p;4,6p' | sed "s/^/   round $r: /" | cut -c1-200; fi
    last=$(grep -m1 '^how long keys were down' "$log")
  done
  printf '   %-34s %s of %s rounds passed%s\n' "$name" "$passed" "$rounds" "${last:+   ($last)}"
}

echo "== 2. the usual speed (each key down 40 ms, 20 ms apart) =="
run_case "plain line" "$plain"; [ "$passed" = "$rounds" ] || must_fail=1
run_case "capitals and every symbol" "$all"; [ "$passed" = "$rounds" ] || must_fail=1

echo "== 3. stopped part-way (Ctrl+C): the held key must be let go =="
passed=0
for r in $(seq 1 "$rounds"); do
  log=$tmp/log; rm -f "$tmp/done"
  bash "$judge" --device "$kbd" --label "stopped-$r" --seconds 30 --line "a" --done-file "$tmp/done" > "$log" 2>&1 & j=$!
  for _ in $(seq 1 100); do grep -q '^READY' "$log" && break; kill -0 $j 2>/dev/null || break; sleep 0.1; done
  if grep -q '^READY' "$log"; then "$bin" type "$host" "ab" --hold 5000 > "$tmp/typed" 2>&1 & t=$!; sleep 1.5; kill -INT $t; wait $t; fi
  touch "$tmp/done"
  if wait $j; then passed=$((passed + 1)); else sed -n '/^kvmdeck judge on/,$p' "$log" | sed -n '2p;4,6p' | sed "s/^/   round $r: /" | cut -c1-200; fi
done
printf '   %-34s %s of %s rounds passed\n' "a held, b never sent" "$passed" "$rounds"; [ "$passed" = "$rounds" ] || must_fail=1

echo "== 4. how fast can it go? (finding the limit: a miss here is a finding, not a failure) =="
for pace in "20 10" "10 5" "5 2" "2 1" "0 0"; do set -- $pace; run_case "down $1 ms, $2 ms apart" "$plain" --hold "$1" --gap "$2"; done

after=$(held); echo "== keys down at the very end: ${after:-none} =="; [ -z "$after" ] || must_fail=1
[ "$must_fail" = 0 ] && echo "LIVE SUITE PASSED (parts 1 to 3)" || echo "LIVE SUITE FAILED"
exit $must_fail
