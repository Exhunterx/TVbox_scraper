#!/data/data/com.termux/files/usr/bin/sh
# Build, install and enable harvest inside Termux (no proot, no systemd).
set -eu

APP_DIR="${APP_DIR:-$HOME/.harvest}"
BIN="$PREFIX/bin/harvest"
SERVICE="$PREFIX/var/service/harvest"
SRC_DIR="$(cd "$(dirname "$0")" && pwd)"

echo ">> building release for $(uname -m)"
cd "$SRC_DIR"
cargo build --release

echo ">> installing to $BIN"
install -Dm755 target/release/harvest "$BIN"

echo ">> preparing $APP_DIR"
mkdir -p "$APP_DIR/data" "$APP_DIR/out" "$APP_DIR/logs"
if [ ! -f "$APP_DIR/config.json" ]; then
    cp config.example.json "$APP_DIR/config.json"
    echo "   created $APP_DIR/config.json (edit it to add your token)"
fi
chmod 600 "$APP_DIR/config.json"

echo ">> installing runit service"
mkdir -p "$SERVICE/log"
cp deploy/runit/run "$SERVICE/run"
cp deploy/runit/log-run "$SERVICE/log/run"
chmod +x "$SERVICE/run" "$SERVICE/log/run"

export SVDIR="$PREFIX/var/service"
if ! pgrep -f runsvdir >/dev/null 2>&1; then
    echo ">> starting runsvdir"
    nohup runsvdir -P "$PREFIX/var/service" >/dev/null 2>&1 &
    sleep 1
fi

sv up harvest 2>/dev/null || true
sleep 1
sv status harvest || true

echo
echo ">> quick check"
"$BIN" --config "$APP_DIR/config.json" --dry-run
