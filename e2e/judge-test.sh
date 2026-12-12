#!/usr/bin/env bash
# Tests the judge itself, with no KVM: generated keys (X's own test keyboard) stand in for the KVM's keyboard.
# Each case types something into the judge's window and checks the verdict and the words of the report.
# It never types unless the judge's own window has the keyboard.
#   judge-test.sh
set -u
export DISPLAY=${DISPLAY:-:0} XAUTHORITY=${XAUTHORITY:-/run/user/$(id -u)/gdm/Xauthority}
here=$(cd "$(dirname "$0")" && pwd); tmp=$(mktemp -d); export KVMDECK_REPORTS=$tmp/reports; pass=0; fail=0
# Held-key cases use the right Shift key: held down it types nothing, so nothing can leak into a real window.
# (xdotool presses the left Shift along with it, so the reports name both.)
trap 'xdotool keyup Shift_R keyup Control_L 2>/dev/null; rm -rf "$tmp"' EXIT

# run NAME WANT_EXIT 'WORDS THE REPORT MUST HOLD' TYPED 'XDOTOOL WORDS BEFORE TYPING' 'XDOTOOL WORDS AFTER' [judge options...]
run() {
  local name=$1 want_exit=$2 words=$3 typed=$4 pre=$5 post=$6; shift 6; local log=$tmp/log
  env -i HOME="$HOME" PATH="$PATH" KVMDECK_REPORTS="$KVMDECK_REPORTS" bash "$here/judge.sh" --device "XTEST keyboard" --seconds 12 "$@" > "$log" 2>&1 & local j=$!
  for _ in $(seq 1 80); do grep -q '^READY' "$log" && break; kill -0 $j 2>/dev/null || break; sleep 0.1; done
  local w; w=$(xdotool search --name 'kvmdeck judge: TYPE THIS' 2>/dev/null | head -1)
  if grep -q '^READY' "$log" && [ -n "$w" ] && [ "$(xdotool getwindowfocus)" = "$w" ]; then
    [ -n "$pre" ] && xdotool $pre
    [ -n "$typed" ] && xdotool type --delay 45 "$typed"
    [ -n "$post" ] && xdotool $post
  fi
  wait $j; local got=$?
  xdotool keyup Shift_R keyup Control_L 2>/dev/null
  if [ "$got" = "$want_exit" ] && grep -qF -- "$words" "$log"; then pass=$((pass + 1)); echo "ok    $name"
  else fail=$((fail + 1)); echo "FAIL  $name (exit $got, wanted $want_exit; report must hold: $words)"; sed 's/^/        /' "$log" | cut -c1-200; fi
}

plain="the quick brown fox jumps over the lazy dog 1234567890"
all='The Quick Brown Fox ~!@#$%^&*()_+{}|:"<>? `-=[]\;'"'"',./ 0123456789'
run "a whole plain line passes"                      0 "PASS" "$plain" "" ""
run "capitals and every symbol pass"                 0 "In the right place: ${#all}." "$all" "" "" --line "$all"
run "characters left out are named"                  1 "did not arrive: e c o   (8 in all)" "th quik brwn fx jumps vr th lazy dg 1234567890" "" ""
run "a capital that arrives small is a miss"         1 "did not arrive: T" "the" "" "" --line "The"
run "a character that arrives twice is named"        1 "arrived and was not meant (or arrived twice): 0" "${plain}0" "" ""
run "a key never let go fails, and is named"         1 "keys still down at the end (never let go): Shift_L Shift_R" "$plain" "" "keydown Shift_R"
xdotool keydown Shift_R; out=$(env -i HOME="$HOME" PATH="$PATH" KVMDECK_REPORTS="$KVMDECK_REPORTS" bash "$here/judge.sh" --device "XTEST keyboard" --seconds 3 --line "" 2>&1); rc=$?; xdotool keyup Shift_R
if [ "$rc" = 1 ] && echo "$out" | grep -qF "keys already down before the test: Shift_L Shift_R"; then pass=$((pass + 1)); echo "ok    a key already down before the test is named"; else fail=$((fail + 1)); echo "FAIL  a key already down before the test is named (exit $rc)"; echo "$out" | sed 's/^/        /' | cut -c1-200; fi
run "letters with Ctrl held are not those letters"   1 "<Control_L+a>" "ab" "keydown Control_L" "keyup Control_L" --line "ab"
run "nothing typed fails"                            1 "Arrived here from the KVM: 0." "" "" "" --seconds 3
start=$(date +%s); : > "$tmp/log"; rm -f "$tmp/done"
env -i HOME="$HOME" PATH="$PATH" KVMDECK_REPORTS="$KVMDECK_REPORTS" bash "$here/judge.sh" --device "XTEST keyboard" --seconds 30 --done-file "$tmp/done" > "$tmp/log" 2>&1 & j=$!
for _ in $(seq 1 80); do grep -q '^READY' "$tmp/log" && break; sleep 0.1; done; touch "$tmp/done"; wait $j; rc=$?; took=$(( $(date +%s) - start ))
if [ "$rc" = 1 ] && [ "$took" -le 8 ]; then pass=$((pass + 1)); echo "ok    it stops listening soon after the typist says it is done (${took}s, not 30)"; else fail=$((fail + 1)); echo "FAIL  the done-file did not end the listening early (exit $rc, ${took}s)"; fi
out=$(bash "$here/judge.sh" --device "No Such Keyboard" 2>&1); rc=$?
if [ "$rc" = 1 ] && echo "$out" | grep -q "no keyboard named like"; then pass=$((pass + 1)); echo "ok    a missing KVM keyboard is said plainly"; else fail=$((fail + 1)); echo "FAIL  a missing KVM keyboard is said plainly"; fi
left=$(xdotool search --name 'kvmdeck judge: TYPE THIS' 2>/dev/null | wc -l)
if [ "$left" = 0 ]; then pass=$((pass + 1)); echo "ok    no catching window is left open"; else fail=$((fail + 1)); echo "FAIL  $left catching window(s) left open"; fi
echo "judge-test: $pass passed, $fail failed"; [ "$fail" = 0 ]
