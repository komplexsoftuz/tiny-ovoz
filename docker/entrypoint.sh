#!/bin/sh
# Перед стартом: модели в $MODELS_DIR скачиваются (если их нет) и всегда сверяются по SHA-256.
# MODELS_FETCH=0 — не проверять (модели положены заранее и проверены).
set -eu
if [ "${MODELS_FETCH:-1}" != "0" ]; then
  if ! /opt/tiny-ovoz/scripts/fetch-models.sh "$MODELS_DIR"; then
    echo "tiny-ovoz: моделей в $MODELS_DIR нет или они не прошли проверку SHA-256, а скачать не удалось." >&2
    echo "Нужна сеть при первом запуске (или образ с моделями: --target bundled)." >&2
    exit 1
  fi
fi
exec "$@"
