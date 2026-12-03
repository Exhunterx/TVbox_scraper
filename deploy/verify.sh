#!/data/data/com.termux/files/usr/bin/sh
# End-to-end verification. Run after deploy.sh.
#   sh deploy/verify.sh
set -eu

BIN="${BIN:-$PREFIX/bin/harvest}"
APP="${APP_DIR:-$HOME/.harvest}"
cd "$APP" || { echo "missing $APP (run deploy.sh first)"; exit 1; }

pass=0
fail=0
check() {
    if [ "$1" = "0" ]; then echo "  PASS  $2"; pass=$((pass + 1));
    else echo "  FAIL  $2"; fail=$((fail + 1)); fi
}

echo "== 1. dry run (no network) =="
"$BIN" --config config.json --dry-run >/dev/null 2>&1
check $? "dry-run exits 0"

echo "== 2. binary size =="
SIZE=$(wc -c < "$BIN")
echo "        $SIZE bytes"
[ "$SIZE" -lt 12582912 ]
check $? "binary under 12 MB"

echo "== 3. full cycle (this talks to GitHub) =="
START=$(date +%s)
"$BIN" --config config.json --once -v > run1.log 2>&1
check $? "first cycle exits 0"
echo "        $(( $(date +%s) - START ))s"

echo "== 4. idempotency =="
BEFORE=$("$BIN" --config config.json --stats | tr '\n' ' ')
"$BIN" --config config.json --once > run2.log 2>&1
AFTER=$("$BIN" --config config.json --stats | tr '\n' ' ')
echo "        before: $BEFORE"
echo "        after : $AFTER"
[ "$BEFORE" = "$AFTER" ]
check $? "second cycle added no duplicate rows"

echo "== 5. outputs exist =="
for f in out/latest.md out/index.html out/state/heartbeat.json; do
    [ -s "$f" ]; check $? "$f non-empty"
done
"$BIN" --config config.json --stats | grep -E '^(repos|items|skills):' | sed 's/^/        /'

echo "== 6. heartbeat fields =="
python3 - <<'PY'
import json
b = json.load(open("out/state/heartbeat.json"))
need = ["ts", "ts_epoch", "pid", "cycle", "next_due", "repos", "items"]
missing = [k for k in need if k not in b]
print("        ", {k: b.get(k) for k in need})
raise SystemExit(1 if missing else 0)
PY
check $? "heartbeat has required keys"

echo "== 7. service state =="
SVDIR="$PREFIX/var/service" sv status harvest 2>&1 | head -2

echo
echo "== digest preview =="
head -25 out/latest.md

echo
echo "verification: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
