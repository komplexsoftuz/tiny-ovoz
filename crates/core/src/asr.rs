//! Распознавание: модели tinyasr, выбор модели и кода языка, расшифровка файла кусками.

use crate::Error;

/// Модель-файл tinyasr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelId {
    /// `uz.tzf`: узбекский (латиница, смешанный, кириллица) и английский.
    Uz,
    /// `en-ru-uk.tzf`: английский, русский, украинский.
    EnRuUk,
}

impl ModelId {
    pub const ALL: [ModelId; 2] = [ModelId::Uz, ModelId::EnRuUk];

    /// Имя в ответе API.
    pub fn name(self) -> &'static str {
        match self {
            ModelId::Uz => "uz",
            ModelId::EnRuUk => "en-ru-uk",
        }
    }

    pub fn file(self) -> &'static str {
        match self {
            ModelId::Uz => "uz.tzf",
            ModelId::EnRuUk => "en-ru-uk.tzf",
        }
    }
}

/// Письменность узбекского.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UzScript {
    Latn,
    /// Латиница с русскими вставками.
    Mixed,
    #[default]
    Cyrl,
}

impl UzScript {
    pub fn parse(s: &str) -> Option<UzScript> {
        match s.to_ascii_lowercase().as_str() {
            "latn" => Some(UzScript::Latn),
            "mixed" => Some(UzScript::Mixed),
            "cyrl" => Some(UzScript::Cyrl),
            _ => None,
        }
    }

    /// Код языка внутри `uz.tzf`.
    pub fn code(self) -> &'static str {
        match self {
            UzScript::Latn => "uz-Latn",
            UzScript::Mixed => "uz-Latin-Russian",
            UzScript::Cyrl => "uz-Cyrl",
        }
    }
}

/// Поддерживаемый язык (базовый код).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Uz,
    Ru,
    En,
}

impl Lang {
    pub const ALL: [Lang; 3] = [Lang::Uz, Lang::Ru, Lang::En];

    pub fn parse(s: &str) -> Option<Lang> {
        // "en-US" ~ "en": важен только базовый язык
        let base = s.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
        match base.as_str() {
            "uz" => Some(Lang::Uz),
            "ru" => Some(Lang::Ru),
            "en" => Some(Lang::En),
            _ => None,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Lang::Uz => "uz",
            Lang::Ru => "ru",
            Lang::En => "en",
        }
    }

    /// Модель и код языка в ней. Английский — из `en-ru-uk`: в `uz.tzf` он есть, но обучен как вспомогательный.
    pub fn route(self, script: UzScript) -> (ModelId, &'static str) {
        match self {
            Lang::Uz => (ModelId::Uz, script.code()),
            Lang::Ru => (ModelId::EnRuUk, "ru"),
            Lang::En => (ModelId::EnRuUk, "en"),
        }
    }
}

/// Слово с таймкодами (секунды от начала записи, до сотых).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Word {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

/// Узбекская латиница из компактной записи модели в стандартную орфографию (2023): `ş` → `sh`, `ç` → `ch`,
/// `ö` → `oʻ`, `ğ` → `gʻ` (ʻ — U+02BB). Письменность не меняется: это не транслитерация. Тутуқ белгиси `ʼ`
/// (U+02BC) модель пишет сама. Слово целиком в верхнем регистре остаётся таким (`ŞAHAR` → `SHAHAR`).
pub fn uz_latin_standard(w: &str) -> String {
    if !w.contains(['ş', 'Ş', 'ç', 'Ç', 'ö', 'Ö', 'ğ', 'Ğ']) {
        return w.to_string();
    }
    let letters: Vec<char> = w.chars().filter(|c| c.is_alphabetic()).collect();
    let all_caps = letters.len() > 1 && letters.iter().all(|c| c.is_uppercase());
    let mut s = String::with_capacity(w.len() + 4);
    for c in w.chars() {
        let rep = match c {
            'ş' => "sh",
            'ç' => "ch",
            'ö' => "oʻ",
            'ğ' => "gʻ",
            'Ş' if all_caps => "SH",
            'Ç' if all_caps => "CH",
            'Ş' => "Sh",
            'Ç' => "Ch",
            'Ö' => "Oʻ",
            'Ğ' => "Gʻ",
            _ => {
                s.push(c);
                continue;
            }
        };
        s.push_str(rep);
    }
    s
}

/// Загруженная модель tinyasr; с абзацами — второй экземпляр с tinypar (абзацы задаются на весь экземпляр).
pub struct AsrModel {
    pub id: ModelId,
    plain: tinyasr::Models,
    para: Option<tinyasr::Models>,
}

impl AsrModel {
    /// `asr`: .tzf, `vad`: silero_vad.onnx, `para`: tinypar.tpar (все распакованные); `threads`: потоков на одну
    /// расшифровку. Встроенный пул tinyasr: шаги одной расшифровки делятся на `threads` потоков; другие расшифровки
    /// на тех же моделях в это время идут каждая в своём потоке. Общий пул rayon через `set_parallel_for` замерен
    /// и в 2–2,5 раза медленнее (docs/stage-2.md).
    pub fn load(id: ModelId, asr: &[u8], vad: &[u8], para: Option<&[u8]>, threads: usize) -> Result<AsrModel, Error> {
        let load = || -> Result<tinyasr::Models, Error> {
            let mut m = tinyasr::Models::load(tinyasr::Files { asr, vad }).map_err(|e| Error::ModelNotReady(format!("{}: {e}", id.file())))?;
            m.set_threads(threads);
            Ok(m)
        };
        let plain = load()?;
        let para = match para {
            Some(p) => {
                let mut m = load()?;
                m.set_para(Some(p)).map_err(|e| Error::ModelNotReady(format!("tinypar.tpar: {e}")))?;
                Some(m)
            }
            None => None,
        };
        Ok(AsrModel { id, plain, para })
    }

    /// Коды языков модели, в её порядке.
    pub fn langs(&self) -> Vec<&str> {
        self.plain.langs()
    }

    pub fn has_paragraphs(&self) -> bool {
        self.para.is_some()
    }

    /// Есть ли в модели код `code` (без учёта регистра).
    pub fn has_lang(&self, code: &str) -> bool {
        self.plain.langs().iter().any(|l| l.eq_ignore_ascii_case(code))
    }

    /// Расшифровка записи на одном языке `code`. Длинная запись идёт сегментами ([`segments`]), каждый в f32
    /// только на время своего прохода. `progress(0..1)` вызывается после каждого куска.
    pub fn transcribe(
        &self,
        pcm: &crate::Pcm,
        vad: &tinyasr::Vad,
        code: &str,
        beam: usize,
        paragraphs: bool,
        mut progress: impl FnMut(f32),
    ) -> Result<Vec<tinyasr::Word>, Error> {
        // tinyasr молча берёт все языки модели, если кода нет: такого не допускаем
        if !self.has_lang(code) {
            return Err(Error::UnsupportedLanguage(format!("в модели {} нет языка {code}", self.id.name())));
        }
        let models = if paragraphs {
            self.para.as_ref().ok_or_else(|| Error::ModelNotReady("абзацы выключены: tinypar.tpar не загружен".into()))?
        } else {
            &self.plain
        };
        let total = pcm.len().max(1) as f32;
        let sr = crate::audio::SAMPLE_RATE as f32;
        let mut words = Vec::new();
        for seg in segments(vad, pcm, SEGMENT_SEC, SEARCH_SEC) {
            let offset = seg.start as f32 / sr;
            let seg_len = seg.len() as f32;
            let seg_start = seg.start as f32;
            // tinyasr копирует звук к себе: наш f32-буфер сегмента сразу освобождается
            let mut t = tinyasr::Transcription::new(models, &pcm.f32(seg), &[code], beam);
            while let Some(piece) = t.next() {
                words.extend(piece.into_iter().map(|w| tinyasr::Word { start: w.start + offset, end: w.end + offset, ..w }));
                let done = seg_start + (t.position() * sr).min(seg_len);
                progress((done / total).clamp(0.0, 1.0));
            }
        }
        progress(1.0);
        Ok(words)
    }
}

/// Длина сегмента длинной записи, с: столько звука движок держит в f32 за раз.
pub const SEGMENT_SEC: f32 = 120.0;
/// Последние столько секунд сегмента ищется самая длинная пауза для разреза.
pub const SEARCH_SEC: f32 = 60.0;

/// Разрез записи на сегменты до `seg_sec` с: каждый кончается в середине самой длинной паузы (по VAD) в его последних
/// `search_sec` с (без паузы — ровно на границе). Запись не длиннее `seg_sec + search_sec` — один сегмент.
/// tinyasr и сам режет запись на куски по паузам (до 20 с), так что разрез в паузе почти не влияет на текст.
pub fn segments(vad: &tinyasr::Vad, pcm: &crate::Pcm, seg_sec: f32, search_sec: f32) -> Vec<std::ops::Range<usize>> {
    use crate::lid::{VAD_CHUNK, VAD_OFF, VAD_ON};
    let sr = crate::audio::SAMPLE_RATE as f32;
    let (seg, search, n) = ((seg_sec * sr) as usize, (search_sec * sr) as usize, pcm.len());
    let mut out = Vec::new();
    let mut a = 0;
    while n - a > seg + search {
        // окно поиска [a + seg - search, a + seg), по окнам VAD
        let w0 = a + seg - search;
        let (mut st, mut on) = (tinyasr::VadState::new(), false);
        let (mut best, mut run_start, mut run) = ((0usize, a + seg), w0, 0usize);
        for i in 0..search / VAD_CHUNK {
            let c = w0 + i * VAD_CHUNK;
            let p = vad.chunk(&mut st, &pcm.f32(c..c + VAD_CHUNK));
            on = p > VAD_ON || (on && p > VAD_OFF);
            if on {
                run = 0;
            } else {
                if run == 0 {
                    run_start = c;
                }
                run += 1;
                if run > best.0 {
                    best = (run, run_start + run * VAD_CHUNK / 2);
                }
            }
        }
        out.push(a..best.1);
        a = best.1;
    }
    out.push(a..n);
    out
}

/// Текст из слов: через пробел, кроме слов с `join` (переводы строк абзацев, слоги и т. п.).
pub fn join_text(words: &[tinyasr::Word]) -> String {
    let mut s = String::new();
    for w in words {
        if !w.join && !s.is_empty() && !s.ends_with('\n') {
            s.push(' ');
        }
        s.push_str(&w.text);
    }
    s
}

/// Слова для ответа: без служебных переводов строк, таймкоды округлены до сотых.
pub fn timed_words(words: &[tinyasr::Word]) -> Vec<Word> {
    let r = |x: f32| (x as f64 * 100.0).round() / 100.0;
    words.iter().filter(|w| !w.text.trim().is_empty()).map(|w| Word { text: w.text.clone(), start: r(w.start), end: r(w.end) }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(text: &str, join: bool) -> tinyasr::Word {
        tinyasr::Word { text: text.into(), start: 0.123, end: 0.456, join }
    }

    #[test]
    fn text_joins_words_and_paragraphs() {
        let ws = [w("Salom,", false), w("dunyo.", false), w("\n\n", true), w("Yana", false), w("bir.", false)];
        assert_eq!(join_text(&ws), "Salom, dunyo.\n\nYana bir.");
        let tw = timed_words(&ws);
        assert_eq!(tw.len(), 4);
        assert_eq!(tw[0], Word { text: "Salom,".into(), start: 0.12, end: 0.46 });
    }

    #[test]
    fn uz_latin_to_standard() {
        assert_eq!(uz_latin_standard("şuningdek"), "shuningdek");
        assert_eq!(uz_latin_standard("özingiz"), "oʻzingiz");
        assert_eq!(uz_latin_standard("Çunki"), "Chunki");
        assert_eq!(uz_latin_standard("Öz"), "Oʻz");
        assert_eq!(uz_latin_standard("ŞAHAR"), "SHAHAR");
        assert_eq!(uz_latin_standard("toğ,"), "togʻ,");
        assert_eq!(uz_latin_standard("eʼlon"), "eʼlon");
        assert_eq!(uz_latin_standard("Привет"), "Привет");
    }

    #[test]
    fn routes() {
        assert_eq!(Lang::parse("en-US"), Some(Lang::En));
        assert_eq!(Lang::parse("UZ"), Some(Lang::Uz));
        assert_eq!(Lang::parse("uk"), None);
        assert_eq!(Lang::Uz.route(UzScript::Mixed), (ModelId::Uz, "uz-Latin-Russian"));
        assert_eq!(Lang::Ru.route(UzScript::Cyrl), (ModelId::EnRuUk, "ru"));
        assert_eq!(UzScript::parse("LATN"), Some(UzScript::Latn));
        assert_eq!(UzScript::default(), UzScript::Cyrl);
    }
}
