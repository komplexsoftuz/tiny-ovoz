//! tiny-ovoz-cli: расшифровка файла, JSON в stdout.
//!
//!   tiny-ovoz-cli voice.ogg --lang uz --script cyrl
//!   tiny-ovoz-cli voice.ogg                       # язык определит tinylid
//!   tiny-ovoz-cli --models                        # модели и их коды языков

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, bail};
use clap::Parser;
use tiny_ovoz_core::{Config, Engine, Lang, ModelId, Request, Source, UzScript};

#[derive(Parser)]
#[command(version, about = "Локальное распознавание речи (uz / ru / en) на tinyasr; JSON в stdout")]
struct Args {
    /// Аудиофайл (ogg/opus, mp3, m4a, wav, webm, ...)
    #[arg(required_unless_present = "models")]
    file: Option<PathBuf>,
    /// auto, uz, ru, en
    #[arg(long, default_value = "auto")]
    lang: String,
    /// Письменность узбекского: latn, mixed, cyrl
    #[arg(long, default_value = "cyrl")]
    script: String,
    /// Ширина beam, 1..=8 (1 — жадный поиск, быстрее)
    #[arg(long, default_value_t = 4)]
    beam: usize,
    /// Разбивка на абзацы (tinypar)
    #[arg(long)]
    paragraphs: bool,
    /// Не выводить слова с таймкодами
    #[arg(long)]
    no_words: bool,
    /// Узбекская латиница как её пишет модель (ş, ç, ö, ğ), без приведения к стандартной орфографии
    #[arg(long)]
    raw_latin: bool,
    /// Каталог моделей
    #[arg(long, env = "MODELS_DIR", default_value = "models")]
    models_dir: PathBuf,
    /// Потоков на расшифровку
    #[arg(long, env = "THREADS_PER_JOB", default_value_t = 1)]
    threads: usize,
    /// Язык, если tinylid не уверен
    #[arg(long, env = "DEFAULT_LANG", default_value = "uz")]
    default_lang: String,
    /// Предельная длина записи, с
    #[arg(long, env = "MAX_DURATION_SEC", default_value_t = 3600.0)]
    max_duration_sec: f64,
    /// Добавить в вывод время этапов и RTF (поле "stats")
    #[arg(long)]
    stats: bool,
    /// Показать загруженные модели и их коды языков и выйти
    #[arg(long)]
    models: bool,
}

fn main() -> anyhow::Result<()> {
    let a = Args::parse();
    let lang = match a.lang.as_str() {
        "auto" => None,
        s => Some(Lang::parse(s).with_context(|| format!("язык {s} не поддерживается (auto, uz, ru, en)"))?),
    };
    let Some(uz_script) = UzScript::parse(&a.script) else { bail!("письменность {}: latn, mixed или cyrl", a.script) };
    let default_lang = Lang::parse(&a.default_lang).with_context(|| format!("DEFAULT_LANG {}: uz, ru или en", a.default_lang))?;

    // только нужная модель: при явном языке грузим одну
    let models = match lang {
        _ if a.models => ModelId::ALL.to_vec(),
        Some(l) => vec![l.route(uz_script).0],
        None => ModelId::ALL.to_vec(),
    };
    let cfg = Config {
        models_dir: a.models_dir,
        models,
        lid: lang.is_none() || a.models,
        paragraphs: a.paragraphs,
        threads_per_job: a.threads,
        default_lang,
        max_duration_sec: a.max_duration_sec,
        ..Config::default()
    };
    let t_load = Instant::now();
    let engine = Engine::load(cfg)?;
    let load_ms = t_load.elapsed().as_millis() as u64;

    if a.models {
        let out = serde_json::json!({
            "tinyasr_version": tinyasr::version(),
            "load_ms": load_ms,
            "models": engine.models().iter().map(|m| serde_json::json!({
                "name": m.id.name(), "file": m.id.file(), "langs": m.langs(),
            })).collect::<Vec<_>>(),
            "tinylid_languages": engine.lid().map(|l| l.languages().to_vec()),
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }

    let req = Request { lang, uz_script, beam: a.beam, paragraphs: a.paragraphs, words: !a.no_words, uz_latin_raw: a.raw_latin };
    let file = a.file.expect("clap: required");
    let (tr, tm) = engine.transcribe(Source::File(&file), &req, |_| {}).map_err(|e| anyhow::anyhow!("{} ({})", e, e.code()))?;
    let mut out = serde_json::to_value(&tr)?;
    if a.stats {
        let rtf = if tr.duration_sec > 0.0 { tr.processing_ms as f64 / 1000.0 / tr.duration_sec } else { 0.0 };
        out["stats"] = serde_json::json!({
            "load_ms": load_ms, "decode_ms": tm.decode_ms, "lid_ms": tm.lid_ms, "asr_ms": tm.asr_ms,
            "rtf": (rtf * 1000.0).round() / 1000.0, "beam": req.beam, "threads": a.threads,
            "peak_rss_mb": peak_rss_mb(),
        });
    }
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

/// Пиковая память процесса (VmHWM), МБ; None вне Linux.
fn peak_rss_mb() -> Option<u64> {
    let st = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb: u64 = st.lines().find_map(|l| l.strip_prefix("VmHWM:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(kb / 1024)
}
