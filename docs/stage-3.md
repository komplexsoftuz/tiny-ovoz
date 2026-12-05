# Этап 3. Упаковка

Итог: Docker-образ (многостадийная сборка, пользователь без root), загрузка моделей с проверкой SHA-256 при первом
старте, пример docker-compose, `/metrics` для Prometheus, README с запуском и примерами `curl`. Приёмка проверена:
`docker compose up` с пустым volume поднимает сервис, после загрузки моделей он работает с `--network none`; 4
параллельные часовые записи в контейнере с лимитом 1 ГБ — пик 867 МБ, без OOM.

## Образ

`Dockerfile`, три стадии:

| Стадия | Что | Размер |
|---|---|---|
| `build` | `rust:1-bookworm`, `cargo build --release --locked` (кеш registry и target — BuildKit) | — |
| `runtime` (по умолчанию) | `debian:bookworm-slim` + ffmpeg, curl; модели — в volume `/models` | 551 МБ |
| `bundled` | то же + модели внутри образа | 636 МБ |

- **Под любой x86-64.** Сборка без `-C target-cpu`: tinyasr сам выбирает AVX / AVX2 / AVX-512 / VNNI во время работы
  (`is_x86_feature_detected`). Открытый вопрос ТЗ про AVX2 / AVX-512 на флаги сборки не влияет — только на скорость
  и выбор `WORKERS`.
- **Пользователь** `ovoz` (uid 10001); `/models` принадлежит ему, так что именованный volume получает права из образа.
- **Entrypoint** перед стартом вызывает `fetch-models.sh`: недостающие модели качает с коммита `fd5849b`, все — сверяет
  по `models.sha256` (каждый старт, ~0,3 с). Нет модели и нет сети — понятная ошибка и выход, а не сервис без
  моделей. `MODELS_FETCH=0` — пропустить.
- **Healthcheck** — `curl /readyz`, `start-period` 120 с на первую загрузку.
- Логи в Docker — JSON (`LOG_FORMAT=json`).
- Большая часть размера — ffmpeg из Debian со всеми зависимостями. Если размер важен, следующий шаг — собрать
  ffmpeg только с нужными демуксерами и декодерами (ogg, opus, mp3, aac, wav, webm): ~15 МБ вместо ~400.

`docker-compose.yml` — пример: `API_TOKEN` из `.env` (без него compose не стартует), порт только на `127.0.0.1`,
именованный volume для моделей, `read_only`, `tmpfs /tmp`, `cap_drop: ALL`, `no-new-privileges`, лимит памяти 1 ГБ.

## Метрики (`GET /metrics`, без токена)

| Метрика | Тип | |
|---|---|---|
| `tiny_ovoz_requests_total{route,status}` | counter | `route` — шаблон маршрута (`/v1/jobs/{id}`), не путь: id задач в метки не попадают |
| `tiny_ovoz_errors_total{code}` | counter | коды ошибок API, включая упавшие долгие задачи |
| `tiny_ovoz_transcriptions_total{model,lang}` | counter | |
| `tiny_ovoz_audio_seconds_total` | counter | |
| `tiny_ovoz_rtf` | histogram | время обработки / длительность записи |
| `tiny_ovoz_processing_seconds` | histogram | |
| `tiny_ovoz_queue_length` | gauge | ждут воркера |
| `tiny_ovoz_workers`, `tiny_ovoz_workers_busy` | gauge | |
| `tiny_ovoz_in_flight`, `tiny_ovoz_audio_in_memory_seconds` | gauge | то, по чему сервис отвечает 429 |
| `tiny_ovoz_jobs_queued`, `tiny_ovoz_jobs_running` | gauge | |
| `tiny_ovoz_ready` | gauge | 1 — модели загружены |

Формат — текстовый Prometheus 0.0.4, без внешних библиотек.

## Проверки

**`scripts/docker-smoke.sh AUDIO [ОЖИДАЕМЫЙ_ТЕКСТ]`** — приёмка упаковки, она же задача `docker` в CI на чистом раннере:
1. `docker compose up` с пустым volume: модели качаются и проверяются, контейнер становится healthy;
2. расшифровка, `/healthz` с хоста, процесс не от root;
3. тот же volume в контейнере с `--network none`, `--read-only`, `--cap-drop ALL`: в контейнере нет интерфейсов, кроме
   `lo`; расшифровка работает, метрики считаются.

В CI также собирается `bundled` и проверяется без сети с первого старта.

**Память в контейнере.** Compose-лимит 1 ГиБ (cgroup), `WORKERS=4`, 4 одновременные записи по 60 мин:

| Время | Пик памяти cgroup | Отказы выделения (`failcnt`) | OOM |
|---|---|---|---|
| 116 с | 867 МБ | 0 | нет |

**Тесты:** 31 (+2 к этапу 2: рендер метрик; метрики на живом сервере — счётчики, ошибки, шаблон маршрута вместо id).

## Особенности и что дальше

- На машине разработки (Docker в WSL) у контейнеров в bridge-сети не работает DNS: модели при первом старте отсюда не
  скачать. Это свойство машины, не образа. Для локальной проверки — `SMOKE_HOST_NETWORK=1 scripts/docker-smoke.sh …`
  (первая загрузка тем же entrypoint, но с сетью хоста) и `docker build --network host`. В CI — обычная сеть.
- `/metrics` и `/healthz` без токена, как принято для проб и сбора метрик во внутренней сети. Если метрики нужно
  закрыть — отдельный токен или порт.
- Открытый вопрос ТЗ — параметры целевого сервера — нужен теперь только для `WORKERS` / `THREADS_PER_JOB` и проверки
  RTF на его процессоре: `scripts/bench.sh` в контейнере или `scripts/load.sh` против сервиса.
