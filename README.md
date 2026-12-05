# tiny-ovoz

Локальный сервис распознавания речи (узбекский, русский, английский) на движке
[tinyasr](https://github.com/dkaraush/tinyasr). Принимает голосовое (ogg/opus, mp3, m4a, wav, webm)
и возвращает текст с таймкодами слов. Облачные ASR не используются.

- Техническое задание — внутренний документ (в репозиторий не входит)
- План работ: [PLAN.md](PLAN.md)

Статус: этап 1 — CLI-прототип ([отчёт](docs/stage-1.md)). Следующий — HTTP-сервис.

## Быстрый старт

Нужны Rust ≥ 1.88 и ffmpeg.

```bash
scripts/fetch-models.sh                 # модели (~85 МБ) в ./models, проверка SHA-256
cargo build --release
target/release/tiny-ovoz-cli voice.ogg                          # язык определится сам
target/release/tiny-ovoz-cli voice.ogg --lang uz --script latn  # uz: latn | mixed | cyrl
target/release/tiny-ovoz-cli --help
```

Вывод — JSON: `text`, `words` (слова с таймкодами), `lang`, `lang_detected`, `lang_confidence`, `model`,
`duration_sec`, `processing_ms`.

## Тесты

```bash
python3 -I scripts/fetch-fleurs.py 10   # 10 записей FLEURS на uz / ru / en → testdata/ (в git не входит)
REQUIRE_MODELS=1 cargo test --release
scripts/bench.sh                        # RTF и память
```

## Лицензия

GPL-3.0-or-later, см. [LICENSE](LICENSE). Атрибуция моделей и компонентов — в [NOTICE](NOTICE):
YODAS v3 (CC BY 3.0), Silero VAD (MIT), узбекская модель — совместно с kotib.ai. Тестовые записи — FLEURS (CC BY 4.0).

Сервис работает отдельным процессом и общается с внешними системами только по HTTP/JSON.
