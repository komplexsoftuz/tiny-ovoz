# План работ tiny-ovoz

Основа — техническое задание (внутренний документ). Этапы идут строго по порядку: каждый сдаётся отдельным PR
с кодом, тестами и отчётом `docs/stage-N.md`.

## Ключевые решения

| Вопрос | Решение |
| --- | --- |
| Язык и стек | Rust (edition 2024), axum + tokio |
| Подключение движка | `tinyasr` и `tinylid` как git-зависимости Cargo, закреплённые на `rev = "fd5849b"` / `rev = "5fea3f0"`; обе крейты отдают `rlib`, FFI не нужен |
| Декодирование аудио | `ffmpeg` отдельным процессом → s16le 16 кГц mono в stdout, читается потоком; байты запроса — через `memfd` (без диска, с перемоткой для m4a) |
| Длинные записи | PCM в i16; запись длиннее 6 мин — сегменты до 5 мин с разрезом в самой длинной паузе (VAD); в f32 — только текущий сегмент |
| Узбекская латиница | Модель пишет `ş ç ö ğ`; по умолчанию приводим к `sh ch oʻ gʻ` (параметр — отдать как есть) |
| Определение языка | tinylid по первым 10 с речи; порог по длине речи (как в Telegram); `other` — ошибка только при ≥ 0,9; явный лидер среди uz/ru/en (≥ 90 %) — берём его; иначе `DEFAULT_LANG` |
| CPU-работа | Семафор на `WORKERS` + `spawn_blocking`; модели загружаются один раз и делятся между задачами (`Arc`); потоки — встроенный пул tinyasr (rayon замерен и медленнее в 2–2,5 раза) |
| Память | glibc malloc ограничен 2 аренами до запуска runtime (иначе RSS растёт под нагрузкой); допуск запросов по очереди и по звуку в памяти |
| Очередь | В памяти процесса: `HashMap<JobId, Job>` + TTL 24 ч, фоновая очистка |
| Модели | В git не кладутся; скрипт `scripts/fetch-models.sh` скачивает по ссылкам с коммита `fd5849b`, распаковывает gzip, сверяет SHA-256 из `models.sha256` |
| Структура | Cargo workspace: `crates/core` (декод, LID, ASR, роутинг моделей), `crates/cli`, `crates/server` |

Открытый вопрос ТЗ о совместимости `tinylid.bin` закрыт на этапе 1: файл тот же, tinylid@`5fea3f0` его загружает.

## Этап 0. Каркас репозитория (сделано)

- [x] Репозиторий на GitHub, GPLv3 `LICENSE`, `NOTICE`, `README.md`, `.gitignore` для моделей
- [x] Этот план

## Этап 1. Разведка и CLI-прототип (сделано, отчёт — [docs/stage-1.md](docs/stage-1.md))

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
6. Замеры: RTF и пиковая RSS для beam 1 и 4 на каждом языке/письменности (скрипт `scripts/bench.sh`, пик RSS — из `/proc/self/status`).
7. CI (GitHub Actions): `cargo fmt --check`, `clippy -D warnings`, `cargo test` с моделями и записями FLEURS из кеша (`REQUIRE_MODELS=1`).

**Приёмка:** CLI расшифровывает весь тестовый набор; в `docs/stage-1.md` — таблица RTF/памяти и примеры вывода
по каждому языку и письменности; ответ по совместимости tinylid.

Итог: всё, кроме прогона тестового набора команды (не передан; вместо него — FLEURS). Риск «Rust-API беднее C API»
не подтвердился.

## Этап 2. HTTP-сервис (сделано, отчёт — [docs/stage-2.md](docs/stage-2.md))

1. `crates/server` на axum: `POST /v1/transcribe` (multipart), `GET /v1/jobs/{id}`, `GET /v1/models`,
   `/healthz`, `/readyz`.
2. Логика синхронно/асинхронно: аудио ≤ 120 с → 200 с результатом; длиннее → 202 + `job_id`;
   статусы `queued` / `running` (+ `progress`) / `done` / `failed`; опциональный `callback_url` (POST результата).
3. Параллелизм: семафор на `WORKERS` (по умолчанию физические ядра / 2), `THREADS_PER_JOB` → `set_threads`;
   переполнение очереди → `429 busy`. Замерено: встроенный пул tinyasr быстрее общего пула rayon через
   `set_parallel_for`. Параметр `uz_latin_raw` (латиница как пишет модель; по умолчанию — `sh ch oʻ gʻ`).
4. Ошибки JSON `{error, message}`: `bad_audio` 400, `too_long` 413, `unsupported_language` 422,
   `model_not_ready` 503, `busy` 429; плюс 401 при неверном Bearer-токене.
5. Конфиг из env: `PORT`, `API_TOKEN`, `MODELS_DIR`, `WORKERS`, `THREADS_PER_JOB`, `DEFAULT_LANG`,
   `MAX_DURATION_SEC`, `MAX_UPLOAD_MB`, `LID_MIN_CONFIDENCE`.
6. Логи (`tracing`): только request id, длительность, язык, время — без аудио и текста.
7. OpenAPI (`utoipa`) → `docs/openapi.json`.
8. Интеграционные тесты на каждый эндпоинт и код ошибки; нагрузочный тест: 20 одновременных запросов,
   контроль RSS до/после.

**Приёмка:** тесты зелёные; 20 параллельных запросов без падений и роста памяти — выполнено (29 тестов).
Сверх плана: 4 часовые записи параллельно — 900 МБ при лимите ТЗ 1 ГБ (проверка этапа 3 пройдена заранее).

## Этап 3. Упаковка (сделано, отчёт — [docs/stage-3.md](docs/stage-3.md))

1. Dockerfile: `rust:1-bookworm` → `debian:bookworm-slim` + ffmpeg; сборка под любой x86-64 (tinyasr выбирает SIMD
   во время работы), пользователь без root, volume `/models`; стадия `bundled` — модели внутри образа.
2. Модели: entrypoint качает недостающие и сверяет SHA-256 при каждом старте.
3. `/metrics` (Prometheus): запросы, ошибки по кодам, RTF и время обработки, очередь, занятые воркеры, задачи.
4. `docker-compose.yml`, README: запуск, `curl`-примеры, переменные окружения.
5. `scripts/docker-smoke.sh` и задача `docker` в CI: compose с пустым volume → `--network none`.

**Приёмка:** `docker compose up` на чистой машине (CI) и работа с `--network none` — выполнено; 4 часовые записи в
контейнере с лимитом 1 ГБ — пик 867 МБ.

## Этап 4. Качество на наших данных

1. `tiny-ovoz-eval` (крейт `crates/eval`): прогон набора по манифесту, нормализация текста (регистр, пунктуация,
   ё/е, апострофы, узбекская кириллица → латиница), WER / CER по языкам и письменностям, точность определения языка.
2. Отчёт `docs/stage-4.md`; пороги — `eval/<набор>.toml`.
3. CI-задача `quality` на публичном наборе (FLEURS, 50 записей на язык). Свой набор команды — манифест и свой файл
   порогов; записи в репозиторий не кладутся.

**Приёмка:** WER посчитан и зафиксирован как порог в CI — выполнено на FLEURS; для набора команды — когда он будет.

## Этап 5 (по отдельному решению). Стриминг

WebSocket `/v1/stream` на `tinyasr_session_*`: события `partial`, `commit`, `eou`.

## Что нужно от команды

- [ ] Ответ по серверу: число vCPU, AVX2 / AVX-512 (влияет на флаги сборки и `WORKERS`).
- [ ] Тестовый набор: по 10 записей uz (вкл. смешанные), ru, en, 5–120 с, с ручной расшифровкой — к концу этапа 1.
