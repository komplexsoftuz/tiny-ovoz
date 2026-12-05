#!/usr/bin/env bash
# Приёмка упаковки: docker compose up с пустым volume (модели качаются при первом старте), расшифровка,
# затем тот же volume в контейнере без сети (--network none) — расшифровка всё ещё работает.
#
#   scripts/docker-smoke.sh AUDIO_FILE [EXPECTED_SUBSTRING]
#
# Образ tiny-ovoz:latest должен быть собран (docker compose build или docker build -t tiny-ovoz:latest .).
# SMOKE_HOST_NETWORK=1 — первую загрузку моделей сделать тем же entrypoint в разовом контейнере с сетью хоста
# (если у Docker на машине не работает DNS в bridge-сети, как в WSL).
set -euo pipefail
AUDIO="$(realpath "$1")"; WANT="${2:-}"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
PROJECT=ovoz-smoke
WORK="$(mktemp -d)"
export API_TOKEN="smoke-$RANDOM$RANDOM"
OFFLINE=ovoz-smoke-offline

cleanup() {
  docker rm -f "$OFFLINE" >/dev/null 2>&1 || true
  (cd "$WORK" && docker compose -p "$PROJECT" down -v >/dev/null 2>&1) || true
  docker volume rm -f "${PROJECT}_models" >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT

wait_healthy() { # контейнер
  for _ in $(seq 90); do
    s="$(docker inspect "$1" --format '{{.State.Health.Status}}' 2>/dev/null || echo missing)"
    [[ "$s" == healthy ]] && return 0
    [[ "$(docker inspect "$1" --format '{{.State.Status}}' 2>/dev/null)" == exited ]] && break
    sleep 2
  done
  echo "контейнер $1 не стал healthy ($s)" >&2
  docker logs "$1" 2>&1 | tail -20 >&2
  return 1
}

transcribe() { # контейнер → JSON (запрос изнутри контейнера: у офлайн-контейнера нет портов)
  docker exec -i "$1" curl -fsS -H "Authorization: Bearer $API_TOKEN" -F "file=@-;filename=audio" -F words=false \
    http://127.0.0.1:8080/v1/transcribe < "$AUDIO"
}

check() { # JSON, этап
  echo "$2: $1"
  python3 -I -c 'import json,sys; d=json.loads(sys.argv[1]); assert d["text"], "пустой текст"; assert sys.argv[2] in d["text"], "нет «%s»" % sys.argv[2]' "$1" "$WANT"
}

cp "$HERE/docker-compose.yml" "$WORK/"
cd "$WORK"
echo "API_TOKEN=$API_TOKEN" > .env
echo "PORT=18089" >> .env

echo "== docker compose up (пустой volume: модели качаются)"
if [[ "${SMOKE_HOST_NETWORK:-0}" == 1 ]]; then
  docker volume create "${PROJECT}_models" > /dev/null
  docker run --rm --network host -v "${PROJECT}_models:/models" tiny-ovoz:latest true
fi
docker compose -p "$PROJECT" up -d --no-build
C="$(docker compose -p "$PROJECT" ps -q tiny-ovoz)"
wait_healthy "$C"
check "$(transcribe "$C")" "online"
curl -fsS "http://127.0.0.1:18089/healthz" > /dev/null
[[ "$(docker exec "$C" id -u)" != 0 ]] || { echo "контейнер работает от root" >&2; exit 1; }

echo "== тот же volume, --network none"
VOLUME="${PROJECT}_models"
docker compose -p "$PROJECT" stop >/dev/null
docker run -d --name "$OFFLINE" --network none -e API_TOKEN="$API_TOKEN" -v "$VOLUME:/models" \
  --read-only --tmpfs /tmp --cap-drop ALL --security-opt no-new-privileges:true tiny-ovoz:latest > /dev/null
wait_healthy "$OFFLINE"
# интерфейсы, кроме выключенных (sit0, tunl0 в WSL): должен остаться только lo
ifaces="$(docker exec "$OFFLINE" sh -c 'for i in /sys/class/net/*; do [ -f $i/operstate ] && [ "$(cat $i/operstate)" != down ] && basename $i; done; true' | tr '\n' ' ')"
[[ "$ifaces" == "lo " ]] || { echo "в офлайн-контейнере есть сеть: $ifaces" >&2; exit 1; }
check "$(transcribe "$OFFLINE")" "offline"
docker exec "$OFFLINE" curl -fsS http://127.0.0.1:8080/metrics | grep -E '^tiny_ovoz_transcriptions_total'
echo "== ok"
