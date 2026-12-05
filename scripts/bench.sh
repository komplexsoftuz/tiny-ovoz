#!/usr/bin/env bash
# Замер RTF и пиковой памяти CLI: записи FLEURS каждого языка склеиваются в одну (~2-2,5 мин),
# прогон по языкам/письменностям × beam × потоки. Итог — Markdown-таблица в stdout.
#
#   scripts/bench.sh [BEAMS] [THREADS]      по умолчанию "1 4" и "1 4"
set -euo pipefail
HERE="$(cd "$(dirname "$0")/.." && pwd)"
CLI="${CLI:-$HERE/target/release/tiny-ovoz-cli}"
DATA="$HERE/testdata/fleurs"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
BEAMS="${1:-1 4}"
THREADS="${2:-1 4}"

for l in uz ru en; do
  ls "$DATA/$l"/*.wav | sed "s/^/file '/; s/$/'/" > "$WORK/$l.txt"
  ffmpeg -v error -f concat -safe 0 -i "$WORK/$l.txt" -c:a libopus -b:a 24k "$WORK/$l.ogg"
done

echo "| Язык | Код | Аудио, с | beam | Потоки | Время, с | RTF | Пик RSS, МБ |"
echo "|---|---|---|---|---|---|---|---|"
run() { # язык, аргументы
  local l="$1"; shift
  for b in $BEAMS; do for t in $THREADS; do
    "$CLI" "$WORK/$l.ogg" "$@" --beam "$b" --threads "$t" --stats --no-words |
      python3 -I -c '
import json, sys
d = json.load(sys.stdin)
s = d["stats"]
print("| %s | %s | %.0f | %d | %d | %.2f | %.3f | %s |" % (sys.argv[1], d["lang"], d["duration_sec"], s["beam"], s["threads"], d["processing_ms"] / 1000, s["rtf"], s["peak_rss_mb"]))' "$l"
  done; done
}
run uz --lang uz --script latn
run uz --lang uz --script mixed
run uz --lang uz --script cyrl
run ru --lang ru
run en --lang en
run uz --lang auto
