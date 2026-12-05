//! Настройки сервиса из переменных окружения.

use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{Context, bail};
use tiny_ovoz_core::{Config, Lang};

#[derive(Debug, Clone)]
pub struct Settings {
    pub bind: String,
    pub port: u16,
    /// Bearer-токен; пустой — авторизация выключена (только для тестов: `from_env` пустой не пропускает).
    pub api_token: String,
    pub models_dir: PathBuf,
    /// Одновременных расшифровок.
    pub workers: usize,
    pub threads_per_job: usize,
    pub default_lang: Lang,
    pub max_duration_sec: f64,
    pub max_upload_mb: usize,
    /// Записи не длиннее — ответ сразу (200), длиннее — задача (202).
    pub sync_max_sec: f64,
    /// Запросов сверх `workers`, которые могут ждать; больше — 429 `busy`.
    pub queue_max: usize,
    /// Предел звука в памяти по всем запросам и задачам, с (i16: час — 115 МБ).
    pub max_audio_in_memory_sec: f64,
    /// Сколько хранить результат задачи после завершения, с.
    pub job_ttl_sec: u64,
    /// Грузить tinypar (абзацы, `paragraphs=true`); +~90 МБ.
    pub paragraphs: bool,
    pub lid_min_confidence: Option<f32>,
    pub callback_timeout_sec: u64,
}

impl Default for Settings {
    fn default() -> Settings {
        let workers = (num_cpus::get_physical() / 2).max(1);
        Settings {
            bind: "0.0.0.0".into(),
            port: 8080,
            api_token: String::new(),
            models_dir: PathBuf::from("models"),
            workers,
            threads_per_job: 2,
            default_lang: Lang::Uz,
            max_duration_sec: 3600.0,
            max_upload_mb: 100,
            sync_max_sec: 120.0,
            queue_max: 16,
            max_audio_in_memory_sec: 4.0 * 3600.0,
            job_ttl_sec: 24 * 3600,
            paragraphs: true,
            lid_min_confidence: None,
            callback_timeout_sec: 10,
        }
    }
}

fn env<T: FromStr>(name: &str) -> anyhow::Result<Option<T>>
where
    T::Err: std::fmt::Display,
{
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => v.trim().parse().map(Some).map_err(|e| anyhow::anyhow!("{name}={v}: {e}")),
        _ => Ok(None),
    }
}

impl Settings {
    pub fn from_env() -> anyhow::Result<Settings> {
        let mut s = Settings::default();
        if let Some(v) = env("BIND")? {
            s.bind = v;
        }
        if let Some(v) = env("PORT")? {
            s.port = v;
        }
        s.api_token = std::env::var("API_TOKEN").unwrap_or_default().trim().to_string();
        if s.api_token.is_empty() {
            bail!("API_TOKEN не задан: сервис без токена не запускается");
        }
        if let Some(v) = env::<String>("MODELS_DIR")? {
            s.models_dir = v.into();
        }
        if let Some(v) = env("WORKERS")? {
            s.workers = v;
        }
        if let Some(v) = env("THREADS_PER_JOB")? {
            s.threads_per_job = v;
        }
        if let Some(v) = env::<String>("DEFAULT_LANG")? {
            s.default_lang = Lang::parse(&v).with_context(|| format!("DEFAULT_LANG={v}: uz, ru или en"))?;
        }
        if let Some(v) = env("MAX_DURATION_SEC")? {
            s.max_duration_sec = v;
        }
        if let Some(v) = env("MAX_UPLOAD_MB")? {
            s.max_upload_mb = v;
        }
        if let Some(v) = env("SYNC_MAX_SEC")? {
            s.sync_max_sec = v;
        }
        if let Some(v) = env("QUEUE_MAX")? {
            s.queue_max = v;
        }
        if let Some(v) = env("MAX_AUDIO_IN_MEMORY_SEC")? {
            s.max_audio_in_memory_sec = v;
        }
        if let Some(v) = env("JOB_TTL_SEC")? {
            s.job_ttl_sec = v;
        }
        if let Some(v) = env("PARAGRAPHS")? {
            s.paragraphs = v;
        }
        s.lid_min_confidence = env("LID_MIN_CONFIDENCE")?;
        if let Some(v) = env("CALLBACK_TIMEOUT_SEC")? {
            s.callback_timeout_sec = v;
        }
        if s.workers == 0 || s.threads_per_job == 0 {
            bail!("WORKERS и THREADS_PER_JOB должны быть ≥ 1");
        }
        if s.max_audio_in_memory_sec < s.max_duration_sec {
            bail!("MAX_AUDIO_IN_MEMORY_SEC меньше MAX_DURATION_SEC: самая длинная запись не поместится");
        }
        Ok(s)
    }

    /// Настройки движка.
    pub fn engine_config(&self) -> Config {
        Config {
            models_dir: self.models_dir.clone(),
            paragraphs: self.paragraphs,
            threads_per_job: self.threads_per_job,
            default_lang: self.default_lang,
            max_duration_sec: self.max_duration_sec,
            lid_min_confidence: self.lid_min_confidence,
            ..Config::default()
        }
    }
}
