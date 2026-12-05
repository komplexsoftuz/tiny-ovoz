//! Сквозные тесты с настоящими моделями и записями FLEURS.
//!
//! Нужны модели (`scripts/fetch-models.sh`, каталог `MODELS_DIR` или `models/`), записи
//! (`python3 -I scripts/fetch-fleurs.py`, каталог `testdata/fleurs/`) и ffmpeg. Без них тесты пропускаются,
//! а с `REQUIRE_MODELS=1` (CI) — падают.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use tiny_ovoz_core::{Config, Engine, Error, Lang, Request, Source, UzScript};

fn required() -> bool {
    std::env::var("REQUIRE_MODELS").is_ok_and(|v| v == "1")
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn models_dir() -> PathBuf {
    std::env::var_os("MODELS_DIR").map(PathBuf::from).unwrap_or_else(|| root().join("models"))
}

/// Первая запись FLEURS на языке `lang`, или None.
fn clip(lang: &str) -> Option<PathBuf> {
    let mut v: Vec<PathBuf> = match std::fs::read_dir(root().join("testdata/fleurs").join(lang)) {
        Ok(d) => d.filter_map(|e| e.ok().map(|e| e.path())).collect(),
        Err(_) => Vec::new(),
    };
    v.sort();
    let found = v.into_iter().find(|p| p.extension().is_some_and(|e| e == "wav"));
    assert!(found.is_some() || !required(), "нет записей FLEURS ({lang}): python3 -I scripts/fetch-fleurs.py");
    found
}

fn engine() -> Option<&'static Engine> {
    static E: OnceLock<Option<Engine>> = OnceLock::new();
    E.get_or_init(|| {
        if !models_dir().join("uz.tzf").is_file() {
            assert!(!required(), "нет моделей в {}: scripts/fetch-models.sh", models_dir().display());
            eprintln!("моделей нет — сквозные тесты пропущены");
            return None;
        }
        Some(Engine::load(Config { models_dir: models_dir(), paragraphs: true, ..Config::default() }).expect("модели загружаются"))
    })
    .as_ref()
}

/// Перекодирует `src` ffmpeg'ом (`args` — параметры выхода) во временный файл с расширением `ext`; возвращает байты.
fn transcode(src: &Path, ext: &str, args: &[&str]) -> Vec<u8> {
    let dir = std::env::temp_dir().join(format!("tiny-ovoz-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join(format!("clip.{ext}"));
    let st = Command::new("ffmpeg").args(["-y", "-v", "error", "-i"]).arg(src).args(args).arg(&out).status().unwrap();
    assert!(st.success(), "ffmpeg → {ext}");
    let b = std::fs::read(&out).unwrap();
    let _ = std::fs::remove_file(&out);
    b
}

#[test]
fn every_input_format_from_memory() {
    let (Some(e), Some(wav)) = (engine(), clip("ru")) else { return };
    let req = Request { lang: Some(Lang::Ru), beam: 1, ..Request::default() };
    let formats: [(&str, &[&str]); 5] = [
        ("ogg", &["-c:a", "libopus", "-b:a", "24k"]),
        ("mp3", &["-c:a", "libmp3lame", "-b:a", "64k"]),
        // moov в конце файла (по умолчанию): из трубы такой не прочитать
        ("m4a", &["-c:a", "aac", "-b:a", "64k"]),
        ("webm", &["-c:a", "libopus", "-b:a", "24k"]),
        ("wav", &["-ar", "44100", "-ac", "2"]),
    ];
    let reference = e.transcribe(Source::File(&wav), &req, |_| {}).unwrap().0;
    assert!(reference.text.chars().count() > 50, "{}", reference.text);
    for (ext, args) in formats {
        let bytes = transcode(&wav, ext, args);
        let (tr, _) = e.transcribe(Source::Bytes(&bytes), &req, |_| {}).unwrap_or_else(|err| panic!("{ext}: {err}"));
        assert!((tr.duration_sec - reference.duration_sec).abs() < 0.2, "{ext}: {} с", tr.duration_sec);
        // сжатие с потерями может поменять пару слов, но не текст целиком
        let common = tr.text.split_whitespace().filter(|w| reference.text.contains(w)).count();
        assert!(common * 10 >= tr.text.split_whitespace().count() * 7, "{ext}: {}", tr.text);
    }
}

#[test]
fn auto_detects_each_language() {
    let Some(e) = engine() else { return };
    for (lang, want) in [("uz", "uz-Cyrl"), ("ru", "ru"), ("en", "en")] {
        let Some(wav) = clip(lang) else { return };
        let (tr, _) = e.transcribe(Source::File(&wav), &Request { beam: 1, ..Request::default() }, |_| {}).unwrap();
        assert_eq!(tr.lang, want);
        assert_eq!(tr.lang_detected.as_deref(), Some(lang));
        assert!(tr.lang_confidence.unwrap() > 0.5);
    }
}

#[test]
fn uz_scripts_and_words() {
    let (Some(e), Some(wav)) = (engine(), clip("uz")) else { return };
    let run = |s, raw| {
        e.transcribe(Source::File(&wav), &Request { lang: Some(Lang::Uz), uz_script: s, beam: 1, uz_latin_raw: raw, ..Request::default() }, |_| {}).unwrap().0
    };
    let cyrl = run(UzScript::Cyrl, false);
    assert!(cyrl.text.chars().filter(|c| c.is_alphabetic()).all(|c| ('\u{400}'..='\u{4ff}').contains(&c)), "{}", cyrl.text);
    let latn = run(UzScript::Latn, false);
    assert!(!latn.text.contains(['ş', 'ç', 'ö', 'ğ']), "{}", latn.text);
    assert!(latn.text.contains("sh"), "{}", latn.text);
    let raw = run(UzScript::Latn, true);
    assert!(raw.text.contains('ş'), "{}", raw.text);
    // слова: по порядку, внутри записи, текст из них
    let ws = latn.words.unwrap();
    assert!(!ws.is_empty());
    assert!(ws.windows(2).all(|p| p[0].start <= p[1].start && p[0].start <= p[0].end));
    assert!(ws.last().unwrap().end <= latn.duration_sec + 0.05);
    assert_eq!(ws.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "), latn.text);
}

#[test]
fn paragraphs_and_progress() {
    let (Some(e), Some(wav)) = (engine(), clip("en")) else { return };
    let mut seen = Vec::new();
    let req = Request { lang: Some(Lang::En), beam: 1, paragraphs: true, words: false, ..Request::default() };
    let (tr, _) = e.transcribe(Source::File(&wav), &req, |p| seen.push(p)).unwrap();
    assert!(tr.words.is_none());
    assert!(!tr.text.is_empty());
    assert_eq!(seen.last(), Some(&1.0));
    assert!(seen.windows(2).all(|p| p[0] <= p[1]));
}

#[test]
fn errors_have_codes() {
    let Some(e) = engine() else { return };
    let r = |req: Request, src: Source<'_>| e.transcribe(src, &req, |_| {}).unwrap_err();
    assert_eq!(r(Request::default(), Source::Bytes(b"not audio at all")).code(), "bad_audio");
    assert_eq!(r(Request { beam: 0, ..Request::default() }, Source::Bytes(b"x")).code(), "bad_request");
    assert_eq!(r(Request { beam: 9, ..Request::default() }, Source::Bytes(b"x")).code(), "bad_request");
    if let Some(wav) = clip("ru") {
        let short = Engine::load(Config { models_dir: models_dir(), lid: false, max_duration_sec: 2.0, ..Config::default() }).unwrap();
        let err = short.transcribe(Source::File(&wav), &Request { lang: Some(Lang::Ru), ..Request::default() }, |_| {}).unwrap_err();
        assert!(matches!(err, Error::TooLong { .. }));
        // автоопределение без tinylid
        assert_eq!(short.transcribe(Source::File(&wav), &Request::default(), |_| {}).unwrap_err().code(), "model_not_ready");
    }
}

#[test]
fn silence_gives_empty_text_and_default_lang() {
    let Some(e) = engine() else { return };
    let pcm = tiny_ovoz_core::Pcm(vec![0; 16000 * 3]);
    let (tr, _) = e.transcribe_pcm(&pcm, &Request { beam: 1, ..Request::default() }, |_| {}).unwrap();
    assert_eq!(tr.text, "");
    assert_eq!(tr.lang, "uz-Cyrl"); // DEFAULT_LANG = uz, письменность по умолчанию
    assert!(tr.lang_detected.is_none());
}

#[test]
fn long_audio_is_cut_in_pauses() {
    let Some(_) = engine() else { return };
    let vad = tinyasr::Vad::from_onnx(&std::fs::read(models_dir().join(tiny_ovoz_core::VAD_FILE)).unwrap()).unwrap();
    // все записи ru подряд, между ними 1,5 с тишины
    let dir = root().join("testdata/fleurs/ru");
    let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    files.sort();
    let mut pcm = Vec::new();
    for f in &files {
        pcm.extend(tiny_ovoz_core::audio::decode(Source::File(f), 600.0).unwrap().0);
        pcm.extend(std::iter::repeat_n(0i16, 24_000));
    }
    let pcm = tiny_ovoz_core::Pcm(pcm);
    let segs = tiny_ovoz_core::asr::segments(&vad, &pcm, 30.0, 12.0);
    assert!(segs.len() >= 3, "{segs:?}");
    assert_eq!(segs[0].start, 0);
    assert_eq!(segs.last().unwrap().end, pcm.len());
    for w in segs.windows(2) {
        assert_eq!(w[0].end, w[1].start);
        assert!(w[0].len() <= 30 * 16_000);
        // разрез в тишине: ±0,25 с вокруг него тише -35 dBFS (речь в FLEURS — около -20 dBFS)
        let around = &pcm.0[w[0].end - 4000..w[0].end + 4000];
        let rms = (around.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / around.len() as f64).sqrt();
        assert!(rms < 32768.0 * 0.018, "разрез {} не в паузе: RMS {rms:.0}", w[0].end);
    }
    // короткая запись — один сегмент
    assert_eq!(tiny_ovoz_core::asr::segments(&vad, &tiny_ovoz_core::Pcm(vec![0; 16_000 * 10]), 30.0, 12.0).len(), 1);
}
