#!/bin/sh
# Check that a release binary starts on a clean Ubuntu system: it must open its
# window on lavapipe and still be running afterwards. Run as root in a
# throwaway container: smoke-linux.sh BINARY
set -eu
binary=$1

apt-get update -qq
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
  xvfb x11-utils libvulkan1 mesa-vulkan-drivers libxkbcommon-x11-0 \
  libxcursor1 libxi6 libxrandr2 libx11-xcb1 >/dev/null

export DISPLAY=:99
Xvfb "$DISPLAY" -screen 0 1280x800x24 &
sleep 3

"$binary" --software-gpu &
app=$!
# Device creation follows window creation, so give a failure time to surface.
sleep 15
if ! kill -0 "$app" 2>/dev/null; then
  status=0
  wait "$app" || status=$?
  echo "the app exited with status $status instead of staying open" >&2
  exit 1
fi
if ! xwininfo -root -tree | grep -F '"Photo Filter Studio"'; then
  echo "the app opened no window" >&2
  exit 1
fi
echo "the app started and opened its window"
