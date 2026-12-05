#!/usr/bin/env bash
# Скачивает модели tinyasr (закреплены на коммите), распаковывает gzip и сверяет SHA-256
# распакованных файлов с models.sha256. Повторный запуск пропускает уже проверенные файлы.
#
#   scripts/fetch-models.sh [MODELS_DIR]      (по умолчанию ./models или $MODELS_DIR)
set -euo pipefail

TINYASR_REV=fd5849b95a9bc7512f0c834158451aae219191fe
BASE="https://github.com/dkaraush/tinyasr/raw/${TINYASR_REV}/models"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
SUMS="${HERE}/models.sha256"
DIR="${1:-${MODELS_DIR:-${HERE}/models}}"
FILES=(uz.tzf en-ru-uk.tzf silero_vad.onnx tinylid.bin tinypar.tpar)

mkdir -p "$DIR"
cd "$DIR"

want_sum() { awk -v f="$1" '$2 == f { print $1 }' "$SUMS"; }

for f in "${FILES[@]}"; do
  want="$(want_sum "$f")"
  if [[ -z "$want" ]]; then
    echo "нет контрольной суммы для $f в $SUMS" >&2
    exit 1
  fi
  if [[ -f "$f" ]] && echo "$want  $f" | sha256sum -c --quiet - 2>/dev/null; then
    echo "ok      $f"
    continue
  fi
  echo "fetch   $f"
  tmp="$(mktemp "${f}.XXXXXX")"
  trap 'rm -f "$tmp"' EXIT
  curl -fsSL --retry 3 "${BASE}/${f}.gz" | gunzip -c > "$tmp"
  if ! echo "$want  $tmp" | sha256sum -c --quiet -; then
    echo "SHA-256 не совпал для $f" >&2
    exit 1
  fi
  mv "$tmp" "$f"
  trap - EXIT
  echo "ok      $f"
done
