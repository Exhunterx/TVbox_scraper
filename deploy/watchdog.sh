#!/data/data/com.termux/files/usr/bin/sh
# Watchdog: restart the service if the heartbeat goes stale.
# Suggested check interval: every 15 minutes (see README).
set -eu

APP_DIR="${APP_DIR:-$HOME/.harvest}"
BEAT="$APP_DIR/out/state/heartbeat.json"
MAX_AGE_MIN="${MAX_AGE_MIN:-30}"

if [ ! -f "$BEAT" ]; then
    echo "watchdog: no heartbeat yet, leaving service alone"
    exit 0
fi

AGE_S=$(python3 - "$BEAT" <<'PY'
import json, sys, time
try:
    with open(sys.argv[1]) as fh:
        beat = json.load(fh)
    print(int(time.time() - float(beat.get("ts_epoch", 0))))
except Exception:
    print(999999)
PY
)

if [ "$AGE_S" -gt $((MAX_AGE_MIN * 60)) ]; then
    echo "watchdog: heartbeat is ${AGE_S}s old, restarting harvest"
    SVDIR="$PREFIX/var/service" sv restart harvest || true
else
    echo "watchdog: ok (heartbeat ${AGE_S}s old)"
fi
