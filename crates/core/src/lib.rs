//! tiny-ovoz: локальное распознавание речи (uz / ru / en) на tinyasr.
//!
//! Конвейер одного запроса ([`Engine::transcribe`]): декодирование ffmpeg → определение языка tinylid (если
//! `lang = auto`) → выбор модели и кода языка → расшифровка tinyasr кусками → текст и слова с таймкодами.
//!
//! Аудио и текст не пишутся ни на диск, ни в логи.

pub mod asr;
pub mod audio;
pub mod lid;

use std::path::{Path, PathBuf};
use std::time::Instant;

pub use asr::{AsrModel, Lang, ModelId, UzScript, Word};
pub use audio::{Pcm, Source};
pub use lid::{Lid, Verdict};

/// Ошибки с кодами API (`code()`), которые HTTP-слой переводит в статусы.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("не удалось декодировать аудио: {0}")]
    BadAudio(String),
    #[error("запись длиннее {max_sec} с")]
    TooLong { max_sec: f64 },
    #[error("язык не поддерживается: {0}")]
    UnsupportedLanguage(String),
    #[error("модель не готова: {0}")]
    ModelNotReady(String),
    #[error("неверный параметр: {0}")]
    BadRequest(String),
    #[error("внутренняя ошибка: {0}")]
    Internal(String),
}

impl Error {
    /// Код ошибки для JSON-ответа.
    pub fn code(&self) -> &'static str {
        match self {
            Error::BadAudio(_) => "bad_audio",
            Error::TooLong { .. } => "too_long",
            Error::UnsupportedLanguage(_) => "unsupported_language",
            Error::ModelNotReady(_) => "model_not_ready",
            Error::BadRequest(_) => "bad_request",
            Error::Internal(_) => "internal",
        }
    }
}

/// Файлы в каталоге моделей.
pub const VAD_FILE: &str = "silero_vad.onnx";
pub const LID_FILE: &str = "tinylid.bin";
pub const PARA_FILE: &str = "tinypar.tpar";

/// Настройки движка.
#[derive(Debug, Clone)]
pub struct Config {
    pub models_dir: PathBuf,
    /// Какие модели грузить (по умолчанию обе).
    pub models: Vec<ModelId>,
    /// Грузить tinylid (нужен для `lang = auto`).
    pub lid: bool,
    /// Грузить tinypar (абзацы); удваивает память моделей.
    pub paragraphs: bool,
    /// Потоков на одну расшифровку (`THREADS_PER_JOB`).
    pub threads_per_job: usize,
    /// Язык, если tinylid не уверен (`DEFAULT_LANG`).
    pub default_lang: Lang,
    /// Предельная длина записи, с (`MAX_DURATION_SEC`).
    pub max_duration_sec: f64,
    /// Окно речи для tinylid, с.
    pub lid_window_sec: f32,
    /// Свой порог уверенности tinylid; `None` — по длине речи.
    pub lid_min_confidence: Option<f32>,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            models_dir: PathBuf::from("models"),
            models: ModelId::ALL.to_vec(),
            lid: true,
            paragraphs: false,
            threads_per_job: 1,
            default_lang: Lang::Uz,
            max_duration_sec: 3600.0,
            lid_window_sec: 10.0,
            lid_min_confidence: None,
        }
    }
}

/// Параметры одного запроса.
#[derive(Debug, Clone)]
pub struct Request {
    /// `None` — определить автоматически.
    pub lang: Option<Lang>,
    pub uz_script: UzScript,
    /// 1..=8; 1 — жадный поиск.
    pub beam: usize,
    pub paragraphs: bool,
    pub words: bool,
    /// Узбекская латиница как её пишет модель (`ş`, `ç`, `ö`, `ğ`), без приведения к стандартной орфографии.
    pub uz_latin_raw: bool,
}

impl Default for Request {
    fn default() -> Request {
        Request { lang: None, uz_script: UzScript::default(), beam: tinyasr::DEFAULT_BEAM, paragraphs: false, words: true, uz_latin_raw: false }
    }
}

pub const MAX_BEAM: usize = 8;

/// Результат расшифровки (тело ответа API).
#[derive(Debug, Clone, serde::Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Transcript {
    /// Код языка, на котором распознавали (`"uz-Latn"`, `"ru"`, ...).
    pub lang: String,
    /// Язык по tinylid (при `lang = auto`), даже если взят `DEFAULT_LANG`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang_detected: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang_confidence: Option<f64>,
    /// Модель: `uz` или `en-ru-uk`.
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub model: &'static str,
    pub duration_sec: f64,
    pub processing_ms: u64,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<Word>>,
}

/// Время по этапам (для замеров и метрик; в ответ API не входит).
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct Timings {
    pub decode_ms: u64,
    pub lid_ms: u64,
    pub asr_ms: u64,
}

/// Итог определения языка.
#[derive(Debug, Clone, PartialEq)]
pub struct Detected {
    /// Язык, на котором распознавать.
    pub lang: Lang,
    /// Что слышал tinylid (код) и его вероятность.
    pub detected: Option<String>,
    pub confidence: Option<f32>,
    /// tinylid не уверен: взят `DEFAULT_LANG`.
    pub fallback: bool,
}

/// Загруженные модели; только для чтения, делятся между параллельными расшифровками.
pub struct Engine {
    cfg: Config,
    /// Для разреза длинных записей по паузам.
    vad: tinyasr::Vad,
    lid: Option<Lid>,
    models: Vec<AsrModel>,
}

fn read(dir: &Path, name: &str) -> Result<Vec<u8>, Error> {
    let p = dir.join(name);
    std::fs::read(&p).map_err(|e| Error::ModelNotReady(format!("{}: {e}", p.display())))
}

impl Engine {
    pub fn load(cfg: Config) -> Result<Engine, Error> {
        let dir = cfg.models_dir.as_path();
        let vad = read(dir, VAD_FILE)?;
        let para = if cfg.paragraphs { Some(read(dir, PARA_FILE)?) } else { None };
        let lid = if cfg.lid { Some(Lid::load(&read(dir, LID_FILE)?, &vad)?) } else { None };
        let mut models = Vec::new();
        for &id in &cfg.models {
            let asr = read(dir, id.file())?;
            models.push(AsrModel::load(id, &asr, &vad, para.as_deref(), cfg.threads_per_job)?);
        }
        // каждый код, на который мы маршрутизируем, должен быть в файле модели
        for m in &models {
            for lang in Lang::ALL {
                let scripts: &[UzScript] = if lang == Lang::Uz { &[UzScript::Latn, UzScript::Mixed, UzScript::Cyrl] } else { &[UzScript::Cyrl] };
                for &s in scripts {
                    let (id, code) = lang.route(s);
                    if id == m.id && !m.has_lang(code) {
                        return Err(Error::ModelNotReady(format!("в {} нет кода {code}; коды модели: {:?}", id.file(), m.langs())));
                    }
                }
            }
        }
        let vad = tinyasr::Vad::from_onnx(&vad).map_err(|e| Error::ModelNotReady(format!("{VAD_FILE}: {e}")))?;
        Ok(Engine { cfg, vad, lid, models })
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn models(&self) -> &[AsrModel] {
        &self.models
    }

    pub fn lid(&self) -> Option<&Lid> {
        self.lid.as_ref()
    }

    fn model(&self, id: ModelId) -> Result<&AsrModel, Error> {
        self.models.iter().find(|m| m.id == id).ok_or_else(|| Error::ModelNotReady(format!("модель {} не загружена", id.name())))
    }

    /// Проверка параметров запроса до тяжёлой работы.
    pub fn validate(&self, req: &Request) -> Result<(), Error> {
        if !(1..=MAX_BEAM).contains(&req.beam) {
            return Err(Error::BadRequest(format!("beam должен быть от 1 до {MAX_BEAM}")));
        }
        if req.paragraphs && !self.cfg.paragraphs {
            return Err(Error::ModelNotReady("абзацы выключены: tinypar.tpar не загружен".into()));
        }
        if req.lang.is_none() && self.lid.is_none() {
            return Err(Error::ModelNotReady("автоопределение языка выключено: tinylid не загружен".into()));
        }
        Ok(())
    }

    /// Язык записи по tinylid и правилу выбора ([`lid::Verdict::choose`]): уверенно не uz / ru / en —
    /// `unsupported_language`; не уверен — `DEFAULT_LANG`.
    pub fn detect_language(&self, pcm: &Pcm) -> Result<Detected, Error> {
        let lid = self.lid.as_ref().ok_or_else(|| Error::ModelNotReady("автоопределение языка выключено: tinylid не загружен".into()))?;
        let allowed: Vec<&str> = Lang::ALL.iter().map(|l| l.code()).collect();
        let v = lid.detect(pcm, &allowed, self.cfg.lid_window_sec, self.cfg.lid_min_confidence);
        match v.choose() {
            lid::Choice::Lang(code, p) => {
                let lang = Lang::parse(&code).ok_or_else(|| Error::Internal(format!("tinylid вернул неразрешённый язык {code}")))?;
                Ok(Detected { lang, detected: Some(code), confidence: Some(p), fallback: false })
            }
            lid::Choice::Other(_) => Err(Error::UnsupportedLanguage("речь не на uz / ru / en (по tinylid)".into())),
            // язык по умолчанию; в ответе — что слышал tinylid
            lid::Choice::Unsure => {
                Ok(Detected { lang: self.cfg.default_lang, detected: v.lang.clone(), confidence: v.lang.as_ref().map(|_| v.confidence), fallback: true })
            }
        }
    }

    /// Декодирование, определение языка и расшифровка. `progress(0..1)` — по ходу расшифровки.
    pub fn transcribe(&self, src: Source<'_>, req: &Request, progress: impl FnMut(f32)) -> Result<(Transcript, Timings), Error> {
        self.validate(req)?;
        let t0 = Instant::now();
        let pcm = audio::decode(src, self.cfg.max_duration_sec)?;
        let decode_ms = t0.elapsed().as_millis() as u64;
        let (mut tr, mut tm) = self.transcribe_pcm(&pcm, req, progress)?;
        tm.decode_ms = decode_ms;
        tr.processing_ms = t0.elapsed().as_millis() as u64;
        Ok((tr, tm))
    }

    /// То же для уже декодированного звука.
    pub fn transcribe_pcm(&self, pcm: &Pcm, req: &Request, progress: impl FnMut(f32)) -> Result<(Transcript, Timings), Error> {
        self.validate(req)?;
        let t0 = Instant::now();
        let mut tm = Timings::default();
        let (lang, detected, confidence) = match req.lang {
            Some(l) => (l, None, None),
            None => {
                let t = Instant::now();
                let d = self.detect_language(pcm)?;
                tm.lid_ms = t.elapsed().as_millis() as u64;
                (d.lang, d.detected, d.confidence)
            }
        };
        let (id, code) = lang.route(req.uz_script);
        let model = self.model(id)?;
        let t = Instant::now();
        let mut words = model.transcribe(pcm, &self.vad, code, req.beam, req.paragraphs, progress)?;
        if lang == Lang::Uz && req.uz_script != UzScript::Cyrl && !req.uz_latin_raw {
            for w in &mut words {
                w.text = asr::uz_latin_standard(&w.text);
            }
        }
        tm.asr_ms = t.elapsed().as_millis() as u64;
        let tr = Transcript {
            lang: code.to_string(),
            lang_detected: detected,
            lang_confidence: confidence.map(|c| (c as f64 * 1000.0).round() / 1000.0),
            model: id.name(),
            duration_sec: (pcm.duration_sec() * 100.0).round() / 100.0,
            processing_ms: t0.elapsed().as_millis() as u64,
            text: asr::join_text(&words),
            words: req.words.then(|| asr::timed_words(&words)),
        };
        Ok((tr, tm))
    }
}
