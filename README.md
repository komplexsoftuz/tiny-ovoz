# tiny-ovoz

Локальный сервис распознавания речи (узбекский, русский, английский) на движке
[tinyasr](https://github.com/dkaraush/tinyasr). Принимает голосовое (ogg/opus, mp3, m4a, wav, webm)
и возвращает текст с таймкодами слов. Облачные ASR не используются.

- Техническое задание — внутренний документ (в репозиторий не входит)
- План работ: [PLAN.md](PLAN.md)

Статус: этап 3 — Docker ([отчёт](docs/stage-3.md)); раньше — [HTTP-сервис](docs/stage-2.md),
[CLI-прототип](docs/stage-1.md). Следующий — оценка качества на своих записях.

## Запуск в Docker

```bash
echo "API_TOKEN=$(openssl rand -hex 24)" > .env
docker compose up -d --build            # первый старт качает модели (~85 МБ) в volume и сверяет SHA-256
docker compose ps                       # healthy — модели загружены
curl -H "Authorization: Bearer $(cut -d= -f2 .env)" -F file=@voice.ogg http://127.0.0.1:8080/v1/transcribe
```

- Порт открыт только на `127.0.0.1` хоста: сервис — для внутренней сети.
- После первого старта сеть не нужна: тот же volume работает в контейнере с `--network none`.
- Образ с моделями внутри (сеть не нужна вовсе): `docker build --target bundled -t tiny-ovoz:bundled .`
- Контейнер: пользователь без root, корневая ФС только для чтения, без capabilities, лимит памяти 1 ГБ.
- Проверка упаковки: `scripts/docker-smoke.sh voice.wav` (compose с пустым volume → расшифровка → `--network none`
  → расшифровка).

## Сборка без Docker

Нужны Rust ≥ 1.88 и ffmpeg.

```bash
scripts/fetch-models.sh                 # модели (~85 МБ) в ./models, проверка SHA-256
cargo build --release
API_TOKEN=secret MODELS_DIR=models target/release/tiny-ovoz      # сервис на :8080
target/release/tiny-ovoz-cli voice.ogg --lang uz --script latn  # или CLI, JSON в stdout
```

## API

Авторизация `/v1/*`: `Authorization: Bearer <API_TOKEN>`. Полная спецификация — [docs/openapi.json](docs/openapi.json)
(и `GET /v1/openapi.json` у сервиса).

| Метод | Путь | |
|---|---|---|
| POST | `/v1/transcribe` | multipart: `file` + параметры; запись ≤ `SYNC_MAX_SEC` — 200 с результатом, длиннее — 202 и `job_id` |
| GET | `/v1/jobs/{id}` | состояние задачи: `queued`, `running` + `progress`, `done` + `result`, `failed` + `error` |
| GET | `/v1/models` | модели, их коды языков, настройки |
| GET | `/healthz`, `/readyz` | процесс жив / модели загружены (без токена) |
| GET | `/metrics` | метрики Prometheus (без токена) |

Параметры `/v1/transcribe` — полями формы или в query:

| Параметр | Значения | По умолчанию |
|---|---|---|
| `lang` | `auto`, `uz`, `ru`, `en` | `auto` |
| `uz_script` | `latn`, `mixed` (латиница с русскими вставками), `cyrl` | `cyrl` |
| `beam` | 1–8 (1 — быстрее) | 4 |
| `paragraphs` | `true` / `false` | `false` |
| `words` | `true` / `false` — слова с таймкодами | `true` |
| `uz_latin_raw` | `true` — латиница как пишет модель (`ş ç ö ğ`), без приведения к `sh ch oʻ gʻ` | `false` |
| `callback_url` | http(s): POST состояния задачи по завершении (до 3 попыток) | — |

```bash
curl -H "Authorization: Bearer $API_TOKEN" -F file=@voice.ogg -F uz_script=latn http://localhost:8080/v1/transcribe
```

```json
{
  "lang": "uz-Latn", "lang_detected": "uz", "lang_confidence": 0.96, "model": "uz",
  "duration_sec": 13.68, "processing_ms": 857,
  "text": "Siz shuningdek oʻzingiznikidan boshqa hukumatlar maslahatini olishni xohlashingiz mumkin. ...",
  "words": [{"text": "Siz", "start": 1.12, "end": 1.16}, ...]
}
```

Ошибки — `{"error": "<code>", "message": "…"}`:

| HTTP | `error` |
|---|---|
| 400 | `bad_request` (параметр), `bad_audio` (файл не декодируется) |
| 401 | `unauthorized` |
| 404 | `not_found` (задача неизвестна или старше `JOB_TTL_SEC`) |
| 413 | `too_long` (дольше `MAX_DURATION_SEC`), `file_too_large` (больше `MAX_UPLOAD_MB`) |
| 422 | `unsupported_language` |
| 429 | `busy` (очередь полна или звука в работе больше `MAX_AUDIO_IN_MEMORY_SEC`) |
| 503 | `model_not_ready` |

## Настройки (переменные окружения)

| Переменная | По умолчанию | |
|---|---|---|
| `API_TOKEN` | — (обязательна) | Bearer-токен |
| `PORT`, `BIND` | `8080`, `0.0.0.0` | |
| `MODELS_DIR` | `models` | каталог моделей (`scripts/fetch-models.sh`) |
| `WORKERS` | физические ядра / 2 | одновременных расшифровок |
| `THREADS_PER_JOB` | 2 | потоков на расшифровку |
| `QUEUE_MAX` | 16 | запросов, ждущих воркера; больше — 429 |
| `DEFAULT_LANG` | `uz` | язык, если tinylid не уверен |
| `MAX_DURATION_SEC` | 3600 | |
| `MAX_UPLOAD_MB` | 100 | |
| `SYNC_MAX_SEC` | 120 | длиннее — задача (202) |
| `MAX_AUDIO_IN_MEMORY_SEC` | 14400 | звука в работе по всем запросам (час ≈ 115 МБ) |
| `JOB_TTL_SEC` | 86400 | сколько хранить результат задачи |
| `PARAGRAPHS` | `true` | грузить tinypar (+~90 МБ) |
| `LID_MIN_CONFIDENCE` | — | свой порог tinylid вместо порога по длине речи |
| `CALLBACK_TIMEOUT_SEC` | 10 | |
| `RUST_LOG`, `LOG_FORMAT` | `info`, текст (в Docker — `json`) | |
| `MODELS_FETCH` | `1` | Docker: при старте скачать недостающие модели и сверить SHA-256; `0` — не трогать |

В логах — только id запроса, длительность, язык и время; аудио и текст не пишутся ни на диск, ни в логи.

## Тесты

```bash
python3 -I scripts/fetch-fleurs.py 10   # 10 записей FLEURS на uz / ru / en → testdata/ (в git не входит)
REQUIRE_MODELS=1 cargo test --release   # юнит, сквозные, API, нагрузка
scripts/bench.sh                        # RTF и память CLI
API_TOKEN=... scripts/load.sh FILE N    # N одновременных запросов к запущенному сервису
```

## Качество

FLEURS (test), по 50 записей на язык, beam 4; узбекский распознаётся в каждой из трёх письменностей и сравнивается
с латинским эталоном (кириллица переводится в латиницу). Подробности — [docs/stage-4.md](docs/stage-4.md).

| | en | ru | uz latn | uz mixed | uz cyrl |
|---|---|---|---|---|---|
| WER, % | 6.7 | 7.0 | 11.0 | 10.5 | 10.6 |
| CER, % | 3.2 | 2.3 | 2.7 | 2.5 | 2.5 |

Определение языка: 150 из 150. Пороги регрессии — [eval/fleurs50.toml](eval/fleurs50.toml), проверяются в CI.

```bash
python3 -I scripts/fetch-fleurs.py 50 testdata/fleurs50
cargo run --release -p tiny-ovoz-eval -- --manifest testdata/fleurs50/manifest.tsv --thresholds eval/fleurs50.toml
```

Свой набор: манифест TSV `путь<TAB>язык<TAB>эталон` (пути — от каталога манифеста), затем
`--write-thresholds eval/<набор>.toml` один раз и `--thresholds eval/<набор>.toml` дальше.

## Лицензия

GPL-3.0-or-later, см. [LICENSE](LICENSE). Атрибуция моделей и компонентов — в [NOTICE](NOTICE):
YODAS v3 (CC BY 3.0), Silero VAD (MIT), узбекская модель — совместно с kotib.ai. Тестовые записи — FLEURS (CC BY 4.0).

Сервис работает отдельным процессом и общается с внешними системами только по HTTP/JSON.
