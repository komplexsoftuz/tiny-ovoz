#!/usr/bin/env bash
# Нагрузка на запущенный сервис: N одновременных запросов с одним файлом; ждёт завершения задач (202).
# Печатает общее время и пик памяти процесса сервиса (VmHWM).
#
#   API_TOKEN=... scripts/load.sh FILE N [URL] [PID]  — PID процесса сервиса для замера памяти (по умолчанию pgrep)
set -euo pipefail
FILE="$1"; N="$2"; URL="${3:-http://127.0.0.1:8080}"; PID="${4:-$(pgrep -f 'target/release/tiny-ovoz$' | head -1)}"
H="Authorization: Bearer ${API_TOKEN:?API_TOKEN}"
T0=$(date +%s.%N)
OUT="$(mktemp -d)"; trap 'rm -rf "$OUT"' EXIT
for i in $(seq "$N"); do
  curl -s -H "$H" -F "file=@$FILE" -F lang=ru -F words=false "$URL/v1/transcribe" > "$OUT/$i.json" &
done
wait
for i in $(seq "$N"); do
  id=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("job_id",""))' "$OUT/$i.json")
  if [[ -n "$id" ]]; then
    until curl -s -H "$H" "$URL/v1/jobs/$id" | grep -qE '"status":"(done|failed)"'; do sleep 1; done
    curl -s -H "$H" "$URL/v1/jobs/$id" > "$OUT/$i.json"
  fi
done
T1=$(date +%s.%N)
ok=$(grep -lE '"text"' "$OUT"/*.json | wc -l)
echo "запросов: $N, успешно: $ok, время: $(python3 -I -c "print(round($T1-$T0,1))") с, пик RSS сервиса: $(awk '/VmHWM/ {print int($2/1024)}' /proc/$PID/status) МБ"
