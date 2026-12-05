//! tiny-ovoz-eval: WER / CER по языкам и письменностям узбекского, точность определения языка, пороги регрессии.
//!
//!   tiny-ovoz-eval --manifest testdata/fleurs50/manifest.tsv                         # таблица в stdout
//!   tiny-ovoz-eval --manifest … --thresholds eval/fleurs50.toml                    # код 1, если хуже порогов
//!   tiny-ovoz-eval --manifest … --write-thresholds eval/fleurs50.toml --margin 1   # записать пороги из замера

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, bail};
use clap::Parser;
use tiny_ovoz_core::{Config, Engine, Error, Lang, ModelId, Request, UzScript, audio};
use tiny_ovoz_eval::{Counts, Detail, Item, LidStats, Report, Thresholds, markdown, normalize, read_manifest};

#[derive(Parser)]
#[command(version, about = "Оценка качества распознавания на наборе с эталонами")]
struct Args {
    /// Манифест: TSV `путь<TAB>язык<TAB>эталон`, пути — от каталога манифеста
    #[arg(long)]
    manifest: PathBuf,
    /// Имя набора в отчёте (по умолчанию — каталог манифеста)
    #[arg(long)]
    dataset: Option<String>,
    #[arg(long, env = "MODELS_DIR", default_value = "models")]
    models_dir: PathBuf,
    /// Ширина beam, 1..=8
    #[arg(long, default_value_t = 4)]
    beam: usize,
    /// Потоков на одну расшифровку
    #[arg(long, default_value_t = 1)]
    threads: usize,
    /// Записей одновременно (по умолчанию — физические ядра / threads)
    #[arg(long)]
    jobs: Option<usize>,
    /// Письменности узбекского, в каждой из которых распознаётся каждая узбекская запись
    #[arg(long, value_delimiter = ',', default_value = "latn,mixed,cyrl")]
    uz_scripts: Vec<String>,
    /// Не проверять определение языка
    #[arg(long)]
    no_lid: bool,
    /// Полный отчёт (с ответами по записям) в JSON
    #[arg(long)]
    json: Option<PathBuf>,
    /// Сверить с порогами (TOML); код выхода 1, если хуже
    #[arg(long)]
    thresholds: Option<PathBuf>,
    /// Записать пороги из этого замера (TOML)
    #[arg(long)]
    write_thresholds: Option<PathBuf>,
    /// Запас для --write-thresholds, процентных пунктов: WER / CER + margin, точность языка − 2 × margin
    #[arg(long, default_value_t = 1.0)]
    margin: f64,
}

fn script_name(s: UzScript) -> &'static str {
    match s {
        UzScript::Latn => "latn",
        UzScript::Mixed => "mixed",
        UzScript::Cyrl => "cyrl",
    }
}

/// Итог одной записи.
struct Outcome {
    duration_sec: f64,
    lid: Option<(Option<Lang>, bool)>,
    runs: Vec<(String, Counts, u64, String)>,
}

fn run_item(e: &Engine, it: &Item, scripts: &[UzScript], beam: usize, lid: bool) -> anyhow::Result<Outcome> {
    let pcm = audio::decode(audio::Source::File(&it.path), e.config().max_duration_sec).with_context(|| format!("{}", it.path.display()))?;
    let lid = if lid {
        Some(match e.detect_language(&pcm) {
            Ok(d) => (Some(d.lang), d.fallback),
            Err(Error::UnsupportedLanguage(_)) => (None, false),
            Err(err) => return Err(err).context(format!("{}", it.path.display())),
        })
    } else {
        None
    };
    let uz = it.lang == Lang::Uz;
    let reference = normalize::words(&it.reference, uz);
    let variants: Vec<(String, UzScript)> =
        if uz { scripts.iter().map(|&s| (format!("uz/{}", script_name(s)), s)).collect() } else { vec![(it.lang.code().to_string(), UzScript::default())] };
    let mut runs = Vec::new();
    for (group, script) in variants {
        let req = Request { lang: Some(it.lang), uz_script: script, beam, paragraphs: false, words: false, uz_latin_raw: false };
        let (tr, tm) = e.transcribe_pcm(&pcm, &req, |_| {}).with_context(|| format!("{}", it.path.display()))?;
        let c = Counts::of(&reference, &normalize::words(&tr.text, uz));
        runs.push((group, c, tm.asr_ms, tr.text));
    }
    Ok(Outcome { duration_sec: pcm.duration_sec(), lid, runs })
}

fn main() -> anyhow::Result<()> {
    let a = Args::parse();
    let scripts =
        a.uz_scripts.iter().map(|s| UzScript::parse(s).with_context(|| format!("письменность {s:?}: latn, mixed, cyrl"))).collect::<Result<Vec<_>, _>>()?;
    let items = read_manifest(&a.manifest)?;
    let dataset = a.dataset.clone().unwrap_or_else(|| {
        a.manifest.canonicalize().ok().and_then(|p| p.parent()?.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_else(|| "dataset".into())
    });
    let threads = a.threads.max(1);
    let jobs = a.jobs.unwrap_or((num_cpus::get_physical() / threads).max(1)).min(items.len());
    let cfg = Config {
        models_dir: a.models_dir.clone(),
        models: vec![ModelId::Uz, ModelId::EnRuUk],
        lid: !a.no_lid,
        paragraphs: false,
        threads_per_job: threads,
        ..Config::default()
    };
    let engine = Engine::load(cfg)?;
    let req = Request { beam: a.beam, ..Request::default() };
    engine.validate(&req)?;
    eprintln!("{dataset}: {} записей, {jobs} одновременно по {threads} потока(ов), beam {}", items.len(), a.beam);

    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<anyhow::Result<Outcome>>>> = Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(it) = items.get(i) else { break };
                    let r = run_item(&engine, it, &scripts, a.beam, !a.no_lid);
                    results.lock().unwrap()[i] = Some(r);
                }
            });
        }
    });

    let mut report = Report { dataset, beam: a.beam, ..Default::default() };
    let mut lid = LidStats::default();
    for (it, r) in items.iter().zip(results.into_inner().unwrap()) {
        let o = r.expect("каждая запись обработана")?;
        if let Some((chosen, fallback)) = o.lid {
            lid.add(it.lang, chosen, fallback);
        }
        for (group, c, asr_ms, hyp) in o.runs {
            report.groups.entry(group.clone()).or_default().add(c, o.duration_sec, asr_ms);
            let wer = (c.wer() * 100.0).round() / 100.0;
            let path = it.path.strip_prefix(a.manifest.parent().unwrap_or(&a.manifest)).unwrap_or(&it.path).display().to_string();
            report.details.push(Detail { path, group, wer, reference: it.reference.clone(), hypothesis: hyp });
        }
    }
    if !a.no_lid {
        report.lid = Some(lid);
    }
    print!("{}", markdown(&report));

    if let Some(p) = &a.json {
        std::fs::write(p, serde_json::to_string_pretty(&report)? + "\n").with_context(|| format!("{}", p.display()))?;
    }
    if let Some(p) = &a.write_thresholds {
        let t = Thresholds::from_report(&report, a.margin);
        let head = format!(
            "# Пороги регрессии качества: набор {}, beam {}; замер + {} п. п. (WER, CER), − {} п. п. (определение языка).\n\
             # Пересчитать: tiny-ovoz-eval --manifest … --write-thresholds {} --margin {}\n\n",
            report.dataset,
            report.beam,
            a.margin,
            2.0 * a.margin,
            p.display(),
            a.margin
        );
        std::fs::write(p, head + &t.to_toml()).with_context(|| format!("{}", p.display()))?;
        eprintln!("пороги записаны в {}", p.display());
    }
    if let Some(p) = &a.thresholds {
        let bad = Thresholds::load(p)?.check(&report);
        if !bad.is_empty() {
            for b in &bad {
                eprintln!("ХУЖЕ ПОРОГА: {b}");
            }
            bail!("качество ниже порогов {} ({} нарушений)", p.display(), bad.len());
        }
        eprintln!("пороги {} выдержаны", p.display());
    }
    Ok(())
}
