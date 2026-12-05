# План работ tiny-ovoz

Основа — техническое задание (внутренний документ). Этапы идут строго по порядку: каждый сдаётся отдельным PR
с кодом, тестами и отчётом `docs/stage-N.md`.

## Ключевые решения

| Вопрос | Решение |
| --- | --- |
| Язык и стек | Rust (edition 2024), axum + tokio |
| Подключение движка | `tinyasr` и `tinylid` как git-зависимости Cargo, закреплённые на `rev = "fd5849b"` / `rev = "5fea3f0"`; обе крейты отдают `rlib`, FFI не нужен |
| Декодирование аудио | `ffmpeg` отдельным процессом → `-f f32le -ac 1 -ar 16000` в stdout; данные только в памяти |
| CPU-работа | Отдельный пул из `WORKERS` потоков (через `spawn_blocking` + семафор); модели загружаются один раз и делятся между задачами (`Arc`) |
| Очередь | В памяти процесса: `HashMap<JobId, Job>` + TTL 24 ч, фоновая очистка |
| Модели | В git не кладутся; скрипт `scripts/fetch-models.sh` скачивает по ссылкам с коммита `fd5849b`, распаковывает gzip, сверяет SHA-256 из `models.sha256` |
| Структура | Cargo workspace: `crates/core` (декод, LID, ASR, роутинг моделей), `crates/cli`, `crates/server` |

Подсказка к открытому вопросу ТЗ: `models/tinylid.bin.gz` в tinyasr@`fd5849b` и
`tinylid.bin.gz` в tinylid@`5fea3f0` — один и тот же git-блоб (`bd9fb15…`, 3 873 157 байт).
Файл идентичен; на этапе 1 остаётся проверить, что tinylid@`5fea3f0` его загружает.

## Этап 0. Каркас репозитория (сделано)

- [x] Репозиторий на GitHub, GPLv3 `LICENSE`, `NOTICE`, `README.md`, `.gitignore` для моделей
- [x] Этот план

## Этап 1. Разведка и CLI-прототип

1. Изучить `include/tinyasr.h`, `src/file.rs`, `src/lib.rs` (публичный Rust-API, не только C API),
   `src/par.rs`/`tinypar.rs`; README tinylid. Записать в `docs/stage-1.md`, какие Rust-функции
   соответствуют `tinyasr_load` / `set_para` / `set_threads` / `file_new` / `file_next` / `file_progress`.
2. Прочитать (не копировать, GPLv2) образцы Telegram: `tinyasr_jni.c`, `DictationAsr.java`,
   `DictationLid.java`, `DictationLanguages.java` — выписать параметры beam, порог LID, длину окна LID.
3. `scripts/fetch-models.sh` + `models.sha256` (uz, en-ru-uk, silero_vad, tinylid, tinypar).
4. `crates/core`:
   - `audio`: запуск ffmpeg, лимиты длительности/размера, ошибка `bad_audio`;
   - `lid`: tinylid по первым ~10 с речи (после VAD), возвращает язык + уверенность;
   - `asr`: реестр моделей (`uz` → `uz.tzf`, `ru`/`en` → `en-ru-uk.tzf`), маппинг `uz_script`
     (`latn`/`mixed`/`cyrl` → `uz-Latn`/`uz-Latin-Russian`/`uz-Cyrl`), цикл `file_next`, сбор слов и таймкодов, прогресс;
   - типы ответа (serde) по схеме из ТЗ.
5. `crates/cli`: `tiny-ovoz-cli <file> --lang uz|ru|en|auto --script latn|mixed|cyrl --beam N --paragraphs` → JSON.
6. Замеры: RTF и пиковая RSS для beam 1 и 4 на каждом языке/письменности (скрипт `scripts/bench.sh`, `/usr/bin/time -v`).
7. CI (GitHub Actions): `cargo fmt --check`, `clippy -D warnings`, `cargo test` (юнит-тесты без моделей; тесты с моделями — за флагом/кешем).

**Приёмка:** CLI расшифровывает весь тестовый набор; в `docs/stage-1.md` — таблица RTF/памяти и примеры вывода
по каждому языку и письменности; ответ по совместимости tinylid.

**Риски:** публичный Rust-API tinyasr может быть беднее C API (тогда тонкая обёртка над `ffi.rs` внутри
процесса, всё ещё без отдельной сборки C); edition 2024 требует Rust ≥ 1.85.

## Этап 2. HTTP-сервис

1. `crates/server` на axum: `POST /v1/transcribe` (multipart), `GET /v1/jobs/{id}`, `GET /v1/models`,
   `/healthz`, `/readyz`.
2. Логика синхронно/асинхронно: аудио ≤ 120 с → 200 с результатом; длиннее → 202 + `job_id`;
   статусы `queued` / `running` (+ `progress`) / `done` / `failed`; опциональный `callback_url` (POST результата).
3. Параллелизм: семафор на `WORKERS` (по умолчанию физические ядра / 2), `THREADS_PER_JOB` → `set_threads`;
   переполнение очереди → `429 busy`.
4. Ошибки JSON `{error, message}`: `bad_audio` 400, `too_long` 413, `unsupported_language` 422,
   `model_not_ready` 503, `busy` 429; плюс 401 при неверном Bearer-токене.
5. Конфиг из env: `PORT`, `API_TOKEN`, `MODELS_DIR`, `WORKERS`, `THREADS_PER_JOB`, `DEFAULT_LANG`,
   `MAX_DURATION_SEC`, `MAX_UPLOAD_MB`, `LID_MIN_CONFIDENCE`.
6. Логи (`tracing`): только request id, длительность, язык, время — без аудио и текста.
7. OpenAPI (`utoipa`) → `docs/openapi.json`.
8. Интеграционные тесты на каждый эндпоинт и код ошибки; нагрузочный тест: 20 одновременных запросов,
   контроль RSS до/после.

**Приёмка:** тесты зелёные; 20 параллельных запросов без падений и роста памяти.

## Этап 3. Упаковка

1. Dockerfile: стадия `rust:1-bookworm` (сборка с `-C target-cpu=x86-64-v3` для AVX2, решение после ответа
   по серверу) → `debian:bookworm-slim` + `ffmpeg`, non-root пользователь, volume `/models`.
2. Загрузка моделей: при старте, если `/models` пуст, — `fetch-models.sh` с проверкой SHA-256; либо отдельный
   `init`-сервис в compose.
3. `/metrics` (Prometheus): запросы, ошибки по кодам, гистограмма RTF, длина очереди, занятые воркеры.
4. `docker-compose.yml` пример, README: запуск, `curl`-примеры, переменные окружения.
5. Проверка офлайн-режима: `docker run --network none` после загрузки моделей → расшифровка работает.

**Приёмка:** `docker compose up` на чистой машине; работа с `--network none`; ≤ 1 ГБ при 4 параллельных задачах.

## Этап 4. Качество на наших данных

1. `scripts/eval` (Rust-бинарь или Python): прогон набора, нормализация текста (регистр, пунктуация,
   ё/е, апострофы узбекской латиницы `oʻ`/`o'`), WER/CER по языкам и письменностям.
2. Отчёт `docs/stage-4.md`; пороги WER в `eval/thresholds.toml`.
3. CI-задача регрессии на self-hosted раннере (тестовые записи в репозиторий не кладутся — только путь к приватному набору).

**Приёмка:** WER посчитан и зафиксирован как порог в CI.

## Этап 5 (по отдельному решению). Стриминг

WebSocket `/v1/stream` на `tinyasr_session_*`: события `partial`, `commit`, `eou`.

## Что нужно от команды

- [ ] Ответ по серверу: число vCPU, AVX2 / AVX-512 (влияет на флаги сборки и `WORKERS`).
- [ ] Тестовый набор: по 10 записей uz (вкл. смешанные), ru, en, 5–120 с, с ручной расшифровкой — к концу этапа 1.
