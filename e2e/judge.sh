#!/usr/bin/env bash
# The judge: what did the KVM's keyboard really type on THIS computer? Run it on the computer the KVM controls.
# It opens a window that covers the screen and takes the keys (so they land nowhere else), listens to the
# KVM's USB keyboard only, and compares what arrived with the line that was meant, character by character,
# capitals and symbols included. It also says which keys were never let go.
#
#   judge.sh [--line "text"] [--label NAME] [--seconds 60] [--device "part of the keyboard's xinput name"]
#            [--done-file PATH]   stop listening a second after PATH appears (the typist says it has finished)
#
# By hand: start it, click the KVM's picture, type the line in the window's title. No Enter, no Backspace.
# With no hands: live.sh starts it and lets kvmdeck do the typing.
# The report is printed and kept in e2e/reports/. Exit 0 only when every character arrived and no key is down.
set -u
export DISPLAY=${DISPLAY:-:0} XAUTHORITY=${XAUTHORITY:-/run/user/$(id -u)/gdm/Xauthority}
secs=60; label=""; donefile=""; line="the quick brown fox jumps over the lazy dog 1234567890"; want=Glinet
while [ $# -gt 0 ]; do case $1 in --seconds) secs=$2; shift 2 ;; --label) label=$2; shift 2 ;; --line) line=$2; shift 2 ;; --device) want=$2; shift 2 ;; --done-file) donefile=$2; shift 2 ;; *) echo "judge: unknown option $1"; exit 64 ;; esac; done
here=$(cd "$(dirname "$(readlink -f "$0")")" && pwd); reports=${KVMDECK_REPORTS:-$here/reports}; mkdir -p "$reports"
out="$reports/$(date +%F-%H%M%S)${label:+-$label}.txt"
id=$(xinput list 2>/dev/null | grep -i "$want" | grep -i 'slave *keyboard' | sed -n 's/.*id=\([0-9]*\).*/\1/p' | head -1)
[ -n "$id" ] || { echo "judge: no keyboard named like \"$want\" is plugged in here. Is the KVM's USB cable in?"; exit 1; }
held() { xinput query-state "$id" 2>/dev/null | sed -n 's/.*key\[\([0-9]*\)\]=down.*/\1/p' | tr '\n' ' '; }
held_before=$(held)

# A window of our own takes the keyboard for the test, so the keys are typed into nothing that matters.
before=$(xdotool getwindowfocus 2>/dev/null || true)
zenity --text-info --editable --title="kvmdeck judge: TYPE THIS, no Enter:   $line" --width=1200 --height=400 >/dev/null 2>&1 & sink=$!
raw=$(mktemp); cleanup() { kill "$sink" 2>/dev/null; wait "$sink" 2>/dev/null; [ -n "${cap:-}" ] && kill "$cap" 2>/dev/null; [ -n "$before" ] && xdotool windowactivate "$before" 2>/dev/null; rm -f "$raw" "$raw.map"; }
trap cleanup EXIT
w=""; for _ in $(seq 1 40); do w=$(xdotool search --name "kvmdeck judge: TYPE THIS" 2>/dev/null | head -1); [ -n "$w" ] && break; sleep 0.1; done
[ -n "$w" ] || { echo "judge: the catching window did not open: stopping before any key is typed"; exit 1; }
xdotool windowmove "$w" 0 0 windowsize "$w" 100% 100% 2>/dev/null; xdotool windowactivate --sync "$w" 2>/dev/null; sleep 0.3
[ "$(xdotool getwindowfocus 2>/dev/null)" = "$w" ] || { echo "judge: the catching window could not take the keyboard here: stopping before any key is typed"; exit 1; }

xmodmap -pke > "$raw.map" 2>/dev/null
# Shift and the like are presses too, but they are not characters: the wait below counts characters.
mods=" $(awk '$4 ~ /^(Shift|Control|Alt|Meta|Super|Hyper)_[LR]$|^ISO_Level3_Shift$|^Caps_Lock$|^Num_Lock$/ { printf "%s ", $2 }' "$raw.map")"
AWK=awk; awk -W version 2>&1 | grep -qi mawk && AWK="awk -W interactive"
timeout "$secs" stdbuf -oL xinput test-xi2 --root 2>/dev/null | $AWK -v id="$id" '
  /^EVENT type/ { kind = ($0 ~ /RawKeyPress/) ? "P" : ($0 ~ /RawKeyRelease/) ? "R" : "" }
  kind && /device:/ { split($0, a, /[ ()]+/); mine = (a[4] == id) }
  kind && mine && /time:/ { t = $2 }
  kind && mine && /detail:/ { print kind, $2, t; fflush(); kind = "" }' > "$raw" & cap=$!

n=${#line}
echo "READY. Type this line into the KVM (no Enter). Listening for $secs seconds, or until it has all arrived:"
echo; echo "    $line"; echo
arrived() { awk -v mods="$mods" '$1=="P" && index(mods, " " $2 " ") == 0 { if (!($2 in d)) { d[$2] = 1; c++ } } $1=="R" { delete d[$2] } END { print c + 0 }' "$raw"; }
for _ in $(seq 1 "$((secs * 4))"); do sleep 0.25; [ "$(arrived)" -ge "$n" ] && { sleep 1; break; }
  [ -n "$donefile" ] && [ -e "$donefile" ] && { sleep 1; break; }
  [ "$(xdotool getwindowfocus 2>/dev/null)" = "$w" ] || xdotool windowactivate "$w" 2>/dev/null   # something else took the keyboard: take it back
done
kill "$cap" 2>/dev/null; sleep 0.2
held_after=$(held)

python3 - "$raw" "$raw.map" "$line" "$out" "$(hostname)${label:+, run \"$label\"}" "$held_before" "$held_after" <<'EOF'
import sys, difflib, time
raw, mapf, line, out, who, held_before, held_after = sys.argv[1:8]
SYM = {"space": " ", "exclam": "!", "at": "@", "numbersign": "#", "dollar": "$", "percent": "%", "asciicircum": "^", "ampersand": "&",
       "asterisk": "*", "parenleft": "(", "parenright": ")", "minus": "-", "underscore": "_", "equal": "=", "plus": "+",
       "bracketleft": "[", "braceleft": "{", "bracketright": "]", "braceright": "}", "backslash": "\\", "bar": "|",
       "semicolon": ";", "colon": ":", "apostrophe": "'", "quotedbl": '"', "grave": "`", "asciitilde": "~", "comma": ",",
       "less": "<", "period": ".", "greater": ">", "slash": "/", "question": "?", "Return": "\n", "Tab": "\t"}
SHOWN = {" ": "space", "\n": "Enter", "\t": "Tab"}
names = {}                                                 # keycode -> (plain, with Shift)
for l in open(mapf):
    f = l.split()
    if len(f) >= 4 and f[0] == "keycode": names[f[1]] = (f[3], f[4] if len(f) > 4 and f[4] != "NoSymbol" else f[3])
plain = lambda code: names.get(code, ("key" + code,))[0]
is_mod = lambda sym: sym.endswith(("_L", "_R")) or sym in ("ISO_Level3_Shift", "Caps_Lock", "Num_Lock")
char = lambda sym: SYM.get(sym, sym if len(sym) == 1 else "<" + sym + ">")
down, got, holds = {}, [], []
for l in open(raw):
    k, code, t = l.split(); t = int(t)
    if k == "P":
        if code in down: continue                          # the second copy of one press
        down[code] = t
        if is_mod(plain(code)): continue
        mods = {plain(c) for c in down if is_mod(plain(c))}
        shift = any(m.startswith("Shift") for m in mods)
        other = sorted(m for m in mods if not m.startswith("Shift"))
        c = char(names[code][1] if shift and code in names else plain(code))
        got.append("<" + "+".join(other + [c]) + ">" if other else c)   # a letter with Ctrl held is not that letter
    elif code in down: holds.append(t - down.pop(code))
want = list(line)
missing, extra, ok = [], [], 0
for tag, i1, i2, j1, j2 in difflib.SequenceMatcher(a=want, b=got, autojunk=False).get_opcodes():
    if tag == "equal": ok += i2 - i1
    else: missing += want[i1:i2]; extra += got[j1:j2]
show = lambda xs: " ".join(SHOWN.get(x, x) for x in xs) if xs else "none"
uniq = lambda xs: sorted(set(xs), key=xs.index)
still = [plain(c) for c in held_after.split()]
passed = ok == len(want) and not extra and not still and not down
rep = [f"kvmdeck judge on {who}, {time.strftime('%Y-%m-%d %H:%M:%S')}",
       f"line: {len(want)} characters. Arrived here from the KVM: {len(got)}. In the right place: {ok}.",
       "PASS: every character arrived, in order, and no key is left down." if passed else "FAIL.",
       f"did not arrive: {show(uniq(missing))}" + (f"   ({len(missing)} in all)" if missing else ""),
       f"arrived and was not meant (or arrived twice): {show(extra)}",
       f"keys still down at the end (never let go): {show(still or [plain(c) for c in down])}",
       f"keys already down before the test: {show([plain(c) for c in held_before.split()])}",
       (f"how long keys were down: {min(holds)} to {max(holds)} ms, middle {sorted(holds)[len(holds) // 2]} ms" if holds else "no key was let go"),
       "what arrived: " + repr("".join(got))]
open(out, "w").write("\n".join(rep) + "\n"); print("\n".join(rep)); print(f"(kept in {out})")
sys.exit(0 if passed else 1)
EOF
