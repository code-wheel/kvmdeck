#!/usr/bin/env bash
# One command on the far computer, typed into a terminal there through the KVM: for when nothing but the KVM
# reaches that computer. It looks before each step, asks you, and stops at anything it did not expect:
#   1. it watches the far screen in a `kvmdeck view` window on a hidden screen of its own (nothing shows on
#      yours, and nothing is pressed in it), and goes on only if the far screen holds still and you say it is
#      the desktop, unlocked, with nobody at it;
#   2. it opens a terminal there (Ctrl+Alt+T), and goes on only if a window came up and you say it is a
#      terminal waiting at an empty prompt;
#   3. it types the command and Enter, and once the screen settles shows you what came of it;
#   4. on your yes it types `exit` and Enter, and checks the far screen is back as it was found.
# Each look is a picture of the far screen, kept in a private folder that is deleted at the end, whatever
# happens. Answer at the prompt, or, with no terminal to answer in, by writing yes or no into the file it names.
# It types on someone's computer: run it only when that computer's owner has said yes to this one command.
#   one-command.sh HOST 'COMMAND'
#   OPEN_TERMINAL  the keys that open a terminal there, as `kvmdeck key` names them (default ControlLeft+AltLeft+KeyT)
#   KVMDECK        the kvmdeck to use (default: the one on PATH, else this checkout's release build)
# Ends 0 when the command ran and the far screen is as found, 2 when it ran and the screen is not, 1 when it stopped.
set -u
[ $# = 2 ] && [ -n "$1" ] && [ -n "$2" ] || { echo "usage: one-command.sh HOST 'COMMAND'"; exit 1; }
host=$1 command=$2
here=$(cd "$(dirname "$0")" && pwd)
bin=${KVMDECK:-$(command -v kvmdeck || echo "$here/../target/release/kvmdeck")}
opener=${OPEN_TERMINAL:-ControlLeft+AltLeft+KeyT}
no_key="No key was sent to $host."

if [ -z "${ONE_COMMAND_SCREEN:-}" ]; then
  for tool in xvfb-run xwininfo python3; do
    command -v "$tool" >/dev/null || { echo "one-command: needs $tool. $no_key"; exit 1; }
  done
  python3 -c "from PIL import ImageGrab" 2>/dev/null || { echo "one-command: needs python3 with PIL (python3-pil). $no_key"; exit 1; }
  [ -x "$bin" ] || { echo "one-command: no kvmdeck at $bin: put one on PATH, build this checkout, or name one in KVMDECK. $no_key"; exit 1; }
  for share in "${XDG_CONFIG_HOME:-$HOME/.config}"/kvmdeck/*.clipboard; do
    [ -e "$share" ] || continue
    echo "one-command: a shared clipboard is set up ($share): the window would start it on the far computer, and"
    echo "             this script changes nothing there but the one command. $no_key"
    exit 1
  done
  # A hidden screen of its own: room for a far screen of up to 3840x2160 at full size, and for the pointer
  # beside it, so that no mouse move reaches the far computer.
  exec env -u WAYLAND_DISPLAY ONE_COMMAND_SCREEN=1 xvfb-run -a -s "-screen 0 4000x2400x24" bash "$0" "$@"
fi

# From here on, on the hidden screen.
look() {
  python3 -I -c '
import ctypes, sys
from PIL import Image, ImageChops, ImageGrab
what, args = sys.argv[1], sys.argv[2:]
if what in ("park", "resize"):
    x = ctypes.CDLL("libX11.so.6")
    x.XOpenDisplay.restype = ctypes.c_void_p
    x.XDefaultRootWindow.argtypes, x.XDefaultRootWindow.restype = [ctypes.c_void_p], ctypes.c_ulong
    x.XWarpPointer.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong] + [ctypes.c_int] * 2 + [ctypes.c_uint] * 2 + [ctypes.c_int] * 2
    x.XResizeWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_uint, ctypes.c_uint]
    x.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
    display = x.XOpenDisplay(None)
    if what == "park":
        x.XWarpPointer(display, 0, x.XDefaultRootWindow(display), 0, 0, 0, 0, int(args[0]), int(args[1]))
    else:
        x.XResizeWindow(display, int(args[0], 0), int(args[1]), int(args[2]))
    x.XSync(display, 0)
elif what == "grab":
    left, top, width, height = map(int, args[:4])
    ImageGrab.grab(bbox=(left, top, left + width, top + height)).save(args[4])
elif what == "differ":
    # How many dots differ by more than video noise, in any colour, and how many there are.
    a, b = (Image.open(path).convert("RGB") for path in args)
    if a.size != b.size:
        print(1, 1)
    else:
        r, g, b = ImageChops.difference(a, b).split()
        print(ImageChops.lighter(ImageChops.lighter(r, g), b).point(lambda v: 255 if v > 40 else 0).histogram()[255], a.size[0] * a.size[1])
' "$@"
}
dir=$(mktemp -d) view=
finish() {
  if [ -n "$view" ]; then
    kill "$view" 2>/dev/null
    for _ in $(seq 1 50); do kill -0 "$view" 2>/dev/null || break; sleep 0.1; done
    kill -9 "$view" 2>/dev/null
  fi
  rm -rf "$dir"
}
trap finish EXIT
trap 'exit 130' INT TERM HUP

# A look at the far screen, as a picture. Says where it is. (A name of its own: this runs in a subshell.)
grab() { local path; path=$(mktemp --suffix=.png "$dir/look-XXXXXX") && look grab "$left" "$top" "$width" "$height" "$path" && echo "$path"; }
# The same picture: at most one dot in a thousand differs (a blinking cursor, a clock).
same() { local count all; read -r count all < <(look differ "$1" "$2"); [ $((count * 1000)) -le "$all" ]; }
# Something came up: at least one dot in fifty differs.
moved() { local count all; read -r count all < <(look differ "$1" "$2"); [ $((count * 50)) -ge "$all" ]; }
# Wait up to $1 seconds for the far screen to hold still for a second. Says its last look either way.
settle() {
  local before after
  before=$(grab)
  for _ in $(seq 1 "$1"); do
    sleep 1; after=$(grab)
    if same "$before" "$after"; then rm -f "$before"; echo "$after"; return 0; fi
    rm -f "$before"; before=$after
  done
  echo "$before"; return 1
}
# Ask QUESTION about PICTURE. The answer is left in $answer; yes gives 0.
answer=
ask() {
  answer=
  echo "ASK  $1"
  echo "     the picture: $2"
  if [ -t 0 ]; then
    read -r -p "     yes or no: " answer
  else
    echo "     answer by writing yes or no into $dir/answer"
    for _ in $(seq 1 600); do [ -s "$dir/answer" ] && break; sleep 1; done
    answer=$(cat "$dir/answer" 2>/dev/null); rm -f "$dir/answer"
    echo "     answered: ${answer:-nothing in 10 minutes}"
  fi
  [ "$answer" = yes ]
}

look park 3999 2399
said=$("$bin" check "$host" 2>&1) || { echo "one-command: $host is not ready. ${said//$'\n'/ } $no_key"; exit 1; }
"$bin" view "$host" --full-title > "$dir/view.log" 2>&1 & view=$!
size='\|  ([0-9]+)x([0-9]+),' line=
for _ in $(seq 1 300); do
  line=$(xwininfo -root -tree 2>/dev/null | grep -F "\"kvmdeck: $host" | head -1)
  [[ $line =~ $size ]] && break
  kill -0 "$view" 2>/dev/null || break
  sleep 0.1
done
[[ $line =~ $size ]] || { echo "one-command: no picture came from $host in 30 seconds. $(tr '\n' ' ' < "$dir/view.log")$no_key"; exit 1; }
id=$(awk '{print $1}' <<< "$line") width=${BASH_REMATCH[1]} height=${BASH_REMATCH[2]}
# The picture at the far screen's own size, so its text can be read (a bigger screen is shown smaller). The window
# has a strip of its own under the picture (src/strip.rs), which the looks below leave out.
strip=28
[ "$width" -le 3840 ] && [ "$height" -le 2160 ] || { width=3840 height=2160; }
look resize "$id" "$width" $((height + strip))
sleep 1
where=$(xwininfo -id "$id")
left=$(sed -n 's/.*Absolute upper-left X: *//p' <<< "$where") top=$(sed -n 's/.*Absolute upper-left Y: *//p' <<< "$where")

# 1. The desktop, unlocked and still, with nobody at it.
found=$(grab)
for _ in $(seq 1 6); do
  sleep 0.5; now=$(grab)
  same "$found" "$now" || { echo "one-command: the far screen changed within 3 seconds: someone may be at it. $no_key"; exit 1; }
  rm -f "$now"
done
ask "Is this the far computer's desktop, unlocked, with nobody at it?" "$found" || { echo "one-command: stopped at the first look. $no_key"; exit 1; }

# 2. A terminal, at an empty prompt.
said=$("$bin" key "$host" "$opener" 2>&1) || { echo "one-command: could not send $opener: ${said//$'\n'/ }"; exit 1; }
came=
for _ in $(seq 1 20); do
  sleep 0.5; now=$(grab)
  if moved "$found" "$now"; then came=$now; break; fi
  rm -f "$now"
done
[ -n "$came" ] || { echo "one-command: no window came up within 10 seconds of $opener. Nothing was typed after it."; exit 1; }
shown=$(settle 10)
ask "Is this a terminal, waiting at an empty prompt?" "$shown" ||
  { echo "one-command: stopped before typing. $opener was sent and nothing after it: what it opened is still open."; exit 1; }

# 3. The command.
said=$("$bin" type "$host" "$command" 2>&1 && "$bin" key "$host" Enter 2>&1) ||
  { echo "one-command: the command could not be typed in full: ${said//$'\n'/ } The terminal there is left as it is."; exit 1; }
sleep 1
while :; do
  result=$(settle 60)
  ask "This is what came of it: read it now, as the pictures are deleted at the end. Is the command done, with the prompt back? (yes types exit; again looks once more; no stops here)" "$result" && break
  [ "$answer" = again ] || { echo "one-command: stopped with the terminal still open on the far computer."; exit 1; }
done

# 4. Close the terminal, and leave the desktop as it was found.
said=$("$bin" type "$host" exit 2>&1 && "$bin" key "$host" Enter 2>&1) || { echo "one-command: could not close the terminal: ${said//$'\n'/ }"; exit 1; }
sleep 1
last=$(settle 10)
if same "$found" "$last"; then
  echo "one-command: done. \"$command\" ran on the far computer, and its screen is as it was found."
  exit 0
fi
ask "The far screen is not as it was found ($found). Look, then answer anything to finish." "$last"
echo "one-command: \"$command\" ran, but the far screen is not as it was found."
exit 2
