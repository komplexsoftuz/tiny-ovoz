#!/usr/bin/env python3
"""Публичный набор для смоук-тестов и замеров: первые N записей FLEURS (test) на uz, ru, en с эталонами.

FLEURS (google/fleurs, CC BY 4.0) — тот же набор, на котором считаны WER в README tinyasr. Архив читается
потоком, скачивается только начало. Результат: testdata/fleurs/<lang>/<id>.wav и testdata/fleurs/<lang>.tsv
(файл, эталон), плюс общий манифест для tiny-ovoz-eval testdata/fleurs/manifest.tsv (файл, язык, эталон).
В git не кладётся.

    python3 -I scripts/fetch-fleurs.py [N] [OUT_DIR]
"""
import csv
import os
import sys
import tarfile
import urllib.request

BASE = "https://huggingface.co/datasets/google/fleurs/resolve/main/data"
LANGS = {"uz": "uz_uz", "ru": "ru_ru", "en": "en_us"}


def main() -> None:
    n = int(sys.argv[1]) if len(sys.argv) > 1 else 10
    root = os.path.abspath(os.path.dirname(__file__))
    out = sys.argv[2] if len(sys.argv) > 2 else os.path.join(root, "..", "testdata", "fleurs")
    manifest = []
    for lang, cfg in LANGS.items():
        d = os.path.join(out, lang)
        os.makedirs(d, exist_ok=True)
        refs = {}
        with urllib.request.urlopen(f"{BASE}/{cfg}/test.tsv") as r:
            for row in csv.reader(r.read().decode("utf-8").splitlines(), delimiter="\t", quoting=csv.QUOTE_NONE):
                # id, файл, сырой текст, нормализованный текст, ...
                refs.setdefault(row[1], row[2])
        got = []
        with urllib.request.urlopen(f"{BASE}/{cfg}/audio/test.tar.gz") as r:
            with tarfile.open(fileobj=r, mode="r|gz") as tar:
                for m in tar:
                    name = os.path.basename(m.name)
                    if not m.isfile() or not name.endswith(".wav") or name not in refs:
                        continue
                    data = tar.extractfile(m).read()
                    with open(os.path.join(d, name), "wb") as f:
                        f.write(data)
                    got.append(name)
                    if len(got) >= n:
                        break
        with open(os.path.join(out, f"{lang}.tsv"), "w", encoding="utf-8", newline="") as f:
            w = csv.writer(f, delimiter="\t", lineterminator="\n")
            for name in got:
                w.writerow([f"{lang}/{name}", refs[name]])
                manifest.append([f"{lang}/{name}", lang, refs[name]])
        print(f"{lang}: {len(got)} записей")
    with open(os.path.join(out, "manifest.tsv"), "w", encoding="utf-8", newline="") as f:
        # без кавычек CSV: эталон — до конца строки
        f.writelines("\t".join(" ".join(c.split()) for c in row) + "\n" for row in manifest)


if __name__ == "__main__":
    main()
