#!/usr/bin/env bash
# The window's end-to-end tests, on a private hidden screen (Xvfb): the real `kvmdeck view`, real key
# presses and mouse clicks, a stand-in KVM. Nothing shows on your desktop and nothing is typed into it.
# Also e2e/one-command.sh's tests, which watch the window on a hidden screen of the script's own.
#   bash e2e/view-test.sh
set -u
cd "$(dirname "$0")/.."
for tool in xvfb-run xdotool xwininfo xprop python3 zenity xclip; do
  command -v "$tool" >/dev/null || { echo "view-test: needs $tool"; exit 1; }
done
python3 -c "from PIL import ImageGrab" 2>/dev/null || { echo "view-test: needs python3 with PIL (python3-pil)"; exit 1; }
cargo build --release || exit 1
# Two private screens, and no way back to yours: one for the window, and one that stands in for the far
# computer's desktop (the shared clipboard needs a second clipboard to share with).
# The tests refuse to run without KVMDECK_PRIVATE_SCREEN.
env -u WAYLAND_DISPLAY xvfb-run -a -s "-screen 0 800x600x24" sh -c '
  KVMDECK_FAR_DISPLAY=$DISPLAY KVMDECK_FAR_XAUTHORITY=$XAUTHORITY KVMDECK_PRIVATE_SCREEN=1 \
    exec xvfb-run -a -s "-screen 0 1600x900x24" cargo test --release --test view --test one_command -- --ignored --test-threads 1'
