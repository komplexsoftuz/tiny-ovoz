//! Оценка качества: WER / CER по языкам и письменностям, точность определения языка, пороги регрессии.

pub mod normalize;
pub mod wer;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use tiny_ovoz_core::Lang;

pub use wer::Counts;

/// Запись набора: файл, язык речи, эталон.
#[derive(Debug, Clone)]
pub struct Item {
    pub path: PathBuf,
    pub lang: Lang,
    pub reference: String,
}

/// Манифест — TSV без заголовка: `путь<TAB>язык<TAB>эталон`. Путь — относительно каталога манифеста, язык — uz / ru /
/// en, эталон — в любой письменности (узбекский сравнивается в латинице). Пустые строки и `#…` пропускаются.
pub fn read_manifest(path: &Path) -> anyhow::Result<Vec<Item>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("{}", path.display()))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut items = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut f = line.splitn(3, '\t');
        let (Some(p), Some(l), Some(r)) = (f.next(), f.next(), f.next()) else {
            bail!("{}:{}: нужно три поля через TAB: путь, язык, эталон", path.display(), i + 1);
        };
        let lang = Lang::parse(l).with_context(|| format!("{}:{}: язык {l:?} — не uz / ru / en", path.display(), i + 1))?;
        items.push(Item { path: dir.join(p), lang, reference: r.trim().to_string() });
    }
    if items.is_empty() {
        bail!("{}: пустой манифест", path.display());
    }
    Ok(items)
}

/// Итог группы (язык или язык + письменность).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Group {
    pub items: usize,
    pub audio_sec: f64,
    pub asr_ms: u64,
    #[serde(flatten)]
    pub counts: Counts,
    pub wer: f64,
    pub cer: f64,
    pub rtf: f64,
}

impl Group {
    pub fn add(&mut self, c: Counts, audio_sec: f64, asr_ms: u64) {
        self.items += 1;
        self.audio_sec += audio_sec;
        self.asr_ms += asr_ms;
        self.counts.add(c);
        self.wer = round2(self.counts.wer());
        self.cer = round2(self.counts.cer());
        self.rtf = if self.audio_sec > 0.0 { (self.asr_ms as f64 / 1000.0 / self.audio_sec * 10000.0).round() / 10000.0 } else { 0.0 };
    }
}

/// Определение языка: сколько верно, сколько ушло в язык по умолчанию, путаница «язык → что выбрано».
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct LidStats {
    pub items: usize,
    pub correct: usize,
    /// tinylid не уверен, взят язык по умолчанию (верно или нет).
    pub fallback: usize,
    /// Отказ `unsupported_language`.
    pub rejected: usize,
    pub accuracy: f64,
    /// `"uz→ru"` → сколько раз; только ошибки.
    pub confusion: BTreeMap<String, usize>,
}

impl LidStats {
    /// `chosen` — `None`, если запись отвергнута как «не наш язык».
    pub fn add(&mut self, truth: Lang, chosen: Option<Lang>, fallback: bool) {
        self.items += 1;
        self.fallback += usize::from(fallback);
        match chosen {
            Some(l) if l == truth => self.correct += 1,
            Some(l) => *self.confusion.entry(format!("{}→{}", truth.code(), l.code())).or_default() += 1,
            None => {
                self.rejected += 1;
                *self.confusion.entry(format!("{}→отказ", truth.code())).or_default() += 1;
            }
        }
        self.accuracy = round2(100.0 * self.correct as f64 / self.items as f64);
    }
}

/// Отчёт прогона (`--json`).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Report {
    pub dataset: String,
    pub beam: usize,
    /// Ключ — `uz/latn`, `uz/mixed`, `uz/cyrl`, `ru`, `en`.
    pub groups: BTreeMap<String, Group>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lid: Option<LidStats>,
    /// Ответы по записям, для разбора ошибок.
    pub details: Vec<Detail>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Detail {
    pub path: String,
    pub group: String,
    pub wer: f64,
    pub reference: String,
    pub hypothesis: String,
}

/// Пороги регрессии: WER и CER не выше, точность определения языка не ниже.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Thresholds {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beam: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lid_min_accuracy: Option<f64>,
    #[serde(default)]
    pub max_wer: BTreeMap<String, f64>,
    #[serde(default)]
    pub max_cer: BTreeMap<String, f64>,
}

impl Thresholds {
    pub fn load(path: &Path) -> anyhow::Result<Thresholds> {
        let s = std::fs::read_to_string(path).with_context(|| format!("{}", path.display()))?;
        toml::from_str(&s).with_context(|| format!("{}", path.display()))
    }

    /// Пороги из замера: WER и CER + `margin` процентных пунктов, точность языка − `2 × margin`.
    pub fn from_report(r: &Report, margin: f64) -> Thresholds {
        let up = |v: f64| round1(v + margin);
        Thresholds {
            beam: Some(r.beam),
            lid_min_accuracy: r.lid.as_ref().map(|l| round1((l.accuracy - 2.0 * margin).max(0.0))),
            max_wer: r.groups.iter().map(|(k, g)| (k.clone(), up(g.wer))).collect(),
            max_cer: r.groups.iter().map(|(k, g)| (k.clone(), up(g.cer))).collect(),
        }
    }

    /// Нарушения порогов; пусто — всё в норме. Группа из порогов, которой нет в отчёте, — тоже нарушение: иначе
    /// выключенная проверка выглядела бы пройденной.
    pub fn check(&self, r: &Report) -> Vec<String> {
        let mut bad = Vec::new();
        if let Some(b) = self.beam
            && b != r.beam
        {
            bad.push(format!("пороги сняты с beam {b}, прогон — с beam {}", r.beam));
        }
        for (name, max, get) in [("WER", &self.max_wer, (|g: &Group| g.wer) as fn(&Group) -> f64), ("CER", &self.max_cer, |g: &Group| g.cer)] {
            for (k, &m) in max {
                match r.groups.get(k) {
                    Some(g) if get(g) > m => bad.push(format!("{k}: {name} {:.2} > порога {m:.1}", get(g))),
                    Some(_) => {}
                    None => bad.push(format!("{k}: {name} не посчитан (нет записей или письменность не выбрана)")),
                }
            }
        }
        if let Some(m) = self.lid_min_accuracy {
            match &r.lid {
                Some(l) if l.accuracy < m => bad.push(format!("определение языка: {:.2}% < порога {m:.1}%", l.accuracy)),
                Some(_) => {}
                None => bad.push("определение языка не проверялось".into()),
            }
        }
        bad
    }

    pub fn to_toml(&self) -> String {
        toml::to_string(self).expect("пороги сериализуются")
    }
}

/// Таблица Markdown для отчёта и консоли.
pub fn markdown(r: &Report) -> String {
    let mut s =
        format!("Набор: {}, beam {}\n\n| Группа | Записей | Аудио, мин | Слов | WER, % | CER, % | RTF |\n|---|---|---|---|---|---|---|\n", r.dataset, r.beam);
    for (k, g) in &r.groups {
        s += &format!("| {k} | {} | {:.1} | {} | {:.2} | {:.2} | {:.3} |\n", g.items, g.audio_sec / 60.0, g.counts.words, g.wer, g.cer, g.rtf);
    }
    if let Some(l) = &r.lid {
        s +=
            &format!("\nОпределение языка: {}/{} верно ({:.2}%), язык по умолчанию — {}, отказов — {}", l.correct, l.items, l.accuracy, l.fallback, l.rejected);
        if !l.confusion.is_empty() {
            let c: Vec<String> = l.confusion.iter().map(|(k, n)| format!("{k}: {n}")).collect();
            s += &format!("; ошибки: {}", c.join(", "));
        }
        s += "\n";
    }
    s
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(wer: f64, acc: Option<f64>) -> Report {
        let mut r = Report { dataset: "t".into(), beam: 4, ..Default::default() };
        r.groups.insert("ru".into(), Group { items: 1, wer, cer: wer / 2.0, ..Default::default() });
        r.lid = acc.map(|a| LidStats { items: 10, accuracy: a, ..Default::default() });
        r
    }

    #[test]
    fn thresholds_roundtrip_and_check() {
        let t = Thresholds::from_report(&report(5.04, Some(100.0)), 1.0);
        assert_eq!(t.max_wer["ru"], 6.0);
        assert_eq!(t.lid_min_accuracy, Some(98.0));
        let t2: Thresholds = toml::from_str(&t.to_toml()).unwrap();
        assert_eq!(t, t2);
        assert!(t.check(&report(6.0, Some(98.0))).is_empty());
        let bad = t.check(&report(6.5, Some(97.0)));
        assert_eq!(bad.len(), 2, "{bad:?}");
        // группа из порогов не посчитана — это провал, а не пропуск
        let mut r = report(1.0, Some(100.0));
        r.groups.clear();
        assert_eq!(t.check(&r).len(), 2);
        r.beam = 1;
        assert!(t.check(&r).iter().any(|e| e.contains("beam")));
    }

    #[test]
    fn lid_stats() {
        let mut l = LidStats::default();
        l.add(Lang::Uz, Some(Lang::Uz), false);
        l.add(Lang::Uz, Some(Lang::Ru), false);
        l.add(Lang::En, None, false);
        l.add(Lang::Ru, Some(Lang::Uz), true);
        assert_eq!((l.correct, l.fallback, l.rejected, l.accuracy), (1, 1, 1, 25.0));
        assert_eq!(l.confusion["uz→ru"], 1);
        assert_eq!(l.confusion["en→отказ"], 1);
    }

    #[test]
    fn manifest() {
        let d = std::env::temp_dir().join(format!("ovoz-eval-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let m = d.join("m.tsv");
        std::fs::write(&m, "# комментарий\nuz/a.wav\tuz\tSalom dunyo\n\nru/b.wav\tru-RU\tПривет\n").unwrap();
        let items = read_manifest(&m).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].path, d.join("uz/a.wav"));
        assert_eq!(items[1].lang, Lang::Ru);
        std::fs::write(&m, "a.wav\tde\tHallo\n").unwrap();
        assert!(read_manifest(&m).is_err());
        std::fs::write(&m, "a.wav\tuz\n").unwrap();
        assert!(read_manifest(&m).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
