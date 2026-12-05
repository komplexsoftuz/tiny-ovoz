//! Определение языка по аудио: tinylid на первых секундах речи (паузы вырезаны Silero VAD).

use crate::Error;

/// Сэмплов в одном окне Silero VAD (32 мс при 16 кГц).
pub(crate) const VAD_CHUNK: usize = 512;
/// Пороги VAD с гистерезисом, как в tinyasr по умолчанию: речь начинается выше `ON` и кончается на `OFF` и ниже.
pub(crate) const VAD_ON: f32 = 0.5;
pub(crate) const VAD_OFF: f32 = 0.35;
/// Меньше этого речи — язык не определяем.
pub const MIN_SPEECH_MS: u32 = 1000;

/// tinylid + свой экземпляр VAD (у `tinyasr::Models` он закрыт).
pub struct Lid {
    model: tinylid::Model,
    vad: tinyasr::Vad,
}

/// `"other"` — ошибка «язык не поддерживается» только при такой уверенности (и не меньше [`OTHER_MIN_SPEECH_MS`] речи):
/// на коротком окне русская речь бывает `"other"` с 0,5.
pub const OTHER_MIN_CONFIDENCE: f32 = 0.9;
pub const OTHER_MIN_SPEECH_MS: u32 = 2000;
/// Не уверен, но один из разрешённых языков держит не меньше этой доли их общей вероятности (без `"other"`) — берём его.
pub const LEAD_SHARE: f32 = 0.9;

/// Что делать по итогам определения языка.
#[derive(Debug, Clone, PartialEq)]
pub enum Choice {
    /// Язык (код из разрешённых) и его вероятность.
    Lang(String, f32),
    /// Уверенно не из разрешённых.
    Other(f32),
    /// Не ясно: язык по умолчанию.
    Unsure,
}

/// Итог определения языка.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    /// Язык с наибольшей вероятностью среди разрешённых, или `"other"`; `None` — речи слишком мало.
    pub lang: Option<String>,
    /// Его вероятность (после ограничения разрешёнными языками).
    pub confidence: f32,
    /// Сколько речи слышал tinylid (мс, без пауз).
    pub speech_ms: u32,
    /// Уверенность не ниже порога и язык не `"other"`.
    pub sure: bool,
    /// Лучший из разрешённых (без `"other"`): код, вероятность и доля среди разрешённых.
    pub best_allowed: Option<(String, f32, f32)>,
}

impl Verdict {
    pub fn choose(&self) -> Choice {
        match &self.lang {
            Some(l) if self.sure => Choice::Lang(l.clone(), self.confidence),
            Some(l) if l == "other" && self.confidence >= OTHER_MIN_CONFIDENCE && self.speech_ms >= OTHER_MIN_SPEECH_MS => Choice::Other(self.confidence),
            _ => match &self.best_allowed {
                Some((l, p, share)) if *share >= LEAD_SHARE && self.speech_ms >= MIN_SPEECH_MS => Choice::Lang(l.clone(), *p),
                _ => Choice::Unsure,
            },
        }
    }
}

impl Lid {
    /// `lid`: tinylid.bin; `vad`: silero_vad.onnx (оба распакованные).
    pub fn load(lid: &[u8], vad: &[u8]) -> Result<Lid, Error> {
        let model = tinylid::Model::from_bytes(lid).map_err(|e| Error::ModelNotReady(format!("tinylid.bin: {e}")))?;
        let vad = tinyasr::Vad::from_onnx(vad).map_err(|e| Error::ModelNotReady(format!("silero_vad.onnx: {e}")))?;
        Ok(Lid { model, vad })
    }

    /// Языки модели (коды ISO 639-1 и `"other"`).
    pub fn languages(&self) -> &[String] {
        self.model.languages()
    }

    /// Язык записи среди `allowed` (базовые коды: `"uz"`, `"ru"`, `"en"`) по первым `window_sec` секундам речи.
    /// `min_confidence`: свой порог; `None` — порог по длине речи ([`min_confidence`]).
    pub fn detect(&self, pcm: &crate::Pcm, allowed: &[&str], window_sec: f32, min_confidence: Option<f32>) -> Verdict {
        let speech = speech_only(&self.vad, pcm, (window_sec * crate::audio::SAMPLE_RATE as f32) as usize);
        let speech_ms = (speech.len() as u64 * 1000 / crate::audio::SAMPLE_RATE as u64) as u32;
        if speech_ms < MIN_SPEECH_MS {
            return Verdict { lang: None, confidence: 0.0, speech_ms, sure: false, best_allowed: None };
        }
        let probs = self.model.predict(&speech, tinylid::Mode::Fast);
        let probs = self.model.restrict(&probs, allowed);
        let (top, p) = probs.iter().copied().enumerate().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap_or((0, 0.0));
        let lang = self.model.languages().get(top).cloned();
        let threshold = min_confidence.unwrap_or_else(|| self::min_confidence(speech_ms));
        let sure = p >= threshold && lang.as_deref().is_some_and(|l| l != "other" && l != "nospeech");
        let langs = self.model.languages();
        let ours: Vec<(usize, f32)> = probs.iter().copied().enumerate().filter(|&(i, _)| allowed.iter().any(|a| a.eq_ignore_ascii_case(&langs[i]))).collect();
        let total: f32 = ours.iter().map(|x| x.1).sum();
        let best_allowed = ours.iter().max_by(|a, b| a.1.total_cmp(&b.1)).filter(|_| total > 0.0).map(|&(i, q)| (langs[i].clone(), q, q / total));
        Verdict { lang, confidence: p, speech_ms, sure, best_allowed }
    }
}

/// Порог уверенности по длине речи: на коротком окне tinylid часто не уверен или ошибается.
/// Значения — как у клиента Telegram (замеры на пользователях): 85 % на 1 с, 75 % на 2 с, 60 % на 5 с, дальше 50 %.
pub fn min_confidence(speech_ms: u32) -> f32 {
    match speech_ms {
        0..1000 => f32::INFINITY,
        1000..2000 => 0.85,
        2000..5000 => 0.75,
        5000..10000 => 0.6,
        _ => 0.5,
    }
}

/// Только речь из `pcm` (по VAD), не больше `max` сэмплов.
fn speech_only(vad: &tinyasr::Vad, pcm: &crate::Pcm, max: usize) -> Vec<f32> {
    let mut st = tinyasr::VadState::new();
    let mut on = false;
    let mut out = Vec::with_capacity(max.min(pcm.len()));
    for a in (0..pcm.len() / VAD_CHUNK).map(|i| i * VAD_CHUNK) {
        let chunk = pcm.f32(a..a + VAD_CHUNK);
        let p = vad.chunk(&mut st, &chunk);
        on = p > VAD_ON || (on && p > VAD_OFF);
        if on {
            out.extend_from_slice(&chunk);
            if out.len() >= max {
                out.truncate(max);
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(lang: &str, p: f32, speech_ms: u32, best: (&str, f32, f32)) -> Verdict {
        let sure = lang != "other" && p >= min_confidence(speech_ms);
        Verdict { lang: Some(lang.into()), confidence: p, speech_ms, sure, best_allowed: Some((best.0.into(), best.1, best.2)) }
    }

    #[test]
    fn choice() {
        assert_eq!(v("ru", 0.9, 3000, ("ru", 0.9, 0.99)).choose(), Choice::Lang("ru".into(), 0.9));
        // «other» на коротком окне, но среди наших явно русский (случай из FLEURS)
        assert_eq!(v("other", 0.54, 4096, ("ru", 0.45, 0.99)).choose(), Choice::Lang("ru".into(), 0.45));
        // «other» прошёл бы порог по длине (0,5), но для отказа нужно 0,9
        assert_eq!(v("other", 0.6, 12000, ("ru", 0.39, 0.97)).choose(), Choice::Lang("ru".into(), 0.39));
        assert_eq!(v("other", 0.95, 12000, ("en", 0.03, 0.6)).choose(), Choice::Other(0.95));
        assert_eq!(v("uz", 0.5, 3000, ("uz", 0.5, 0.6)).choose(), Choice::Unsure);
        let silent = Verdict { lang: None, confidence: 0.0, speech_ms: 0, sure: false, best_allowed: None };
        assert_eq!(silent.choose(), Choice::Unsure);
    }

    #[test]
    fn thresholds_fall_with_more_speech() {
        assert!(min_confidence(500) > 1.0);
        assert_eq!(min_confidence(1500), 0.85);
        assert_eq!(min_confidence(3000), 0.75);
        assert_eq!(min_confidence(7000), 0.6);
        assert_eq!(min_confidence(30000), 0.5);
    }
}
