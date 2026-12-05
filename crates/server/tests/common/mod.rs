#![allow(dead_code)] // каждый файл тестов берёт своё
//! Общее для тестов API: сервер на случайном порту, модели (одни на все тесты процесса), записи FLEURS.
//!
//! Нужны модели (`scripts/fetch-models.sh`) и записи (`python3 -I scripts/fetch-fleurs.py`); без них тесты
//! пропускаются, с `REQUIRE_MODELS=1` (CI) — падают.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use reqwest::multipart::{Form, Part};
use serde_json::Value;
use tiny_ovoz_core::{Config, Engine};
use tiny_ovoz_server::{AppState, Settings, router};

pub const TOKEN: &str = "test-token";

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub fn required() -> bool {
    std::env::var("REQUIRE_MODELS").is_ok_and(|v| v == "1")
}

pub fn models_dir() -> PathBuf {
    std::env::var_os("MODELS_DIR").map(PathBuf::from).unwrap_or_else(|| root().join("models"))
}

/// Модели — одни на все тесты.
pub fn engine() -> Option<Arc<Engine>> {
    static E: OnceLock<Option<Arc<Engine>>> = OnceLock::new();
    E.get_or_init(|| {
        let ok = models_dir().join("uz.tzf").is_file() && root().join("testdata/fleurs/en.tsv").is_file();
        if !ok {
            assert!(!required(), "нет моделей или записей FLEURS");
            eprintln!("моделей или записей нет — тесты API пропущены");
            return None;
        }
        let cfg = Config { models_dir: models_dir(), paragraphs: true, threads_per_job: 2, ..Config::default() };
        Some(Arc::new(Engine::load(cfg).expect("модели загружаются")))
    })
    .clone()
}

/// Записи FLEURS языка `lang`, по имени.
pub fn clips(lang: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(root().join("testdata/fleurs").join(lang)).unwrap().map(|e| e.unwrap().path()).collect();
    v.sort();
    v
}

pub fn clip(lang: &str) -> Vec<u8> {
    std::fs::read(&clips(lang)[0]).unwrap()
}

/// Все записи языка подряд в одном wav (~2 мин): для долгих задач.
pub fn long_wav(lang: &str) -> Vec<u8> {
    let mut pcm = Vec::new();
    for f in clips(lang) {
        pcm.extend(tiny_ovoz_core::audio::decode(tiny_ovoz_core::Source::File(&f), 600.0).unwrap().0);
    }
    wav(&pcm)
}

pub fn wav(pcm: &[i16]) -> Vec<u8> {
    let data = (pcm.len() * 2) as u32;
    let mut v = Vec::with_capacity(44 + data as usize);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    for x in [16u32.to_le_bytes(), [1, 0, 1, 0], 16_000u32.to_le_bytes(), 32_000u32.to_le_bytes(), [2, 0, 16, 0]] {
        v.extend_from_slice(&x);
    }
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data.to_le_bytes());
    v.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    v
}

pub struct Server {
    pub addr: SocketAddr,
    pub st: Arc<AppState>,
    pub http: reqwest::Client,
}

impl Server {
    /// Сервер с настройками `s` (токен и каталог моделей подставляются); `with_engine = false` — модели «грузятся».
    pub async fn start(s: Settings, with_engine: bool) -> Option<Server> {
        let e = engine()?;
        let st = AppState::new(Settings { api_token: TOKEN.into(), models_dir: models_dir(), ..s });
        if with_engine {
            st.set_engine(e);
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(st.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Some(Server { addr, st, http: reqwest::Client::new() })
    }

    pub async fn default() -> Option<Server> {
        Server::start(Settings { workers: 2, ..Settings::default() }, true).await
    }

    pub fn url(&self, p: &str) -> String {
        format!("http://{}{p}", self.addr)
    }

    pub async fn get(&self, p: &str) -> (u16, Value) {
        let r = self.http.get(self.url(p)).bearer_auth(TOKEN).send().await.unwrap();
        let status = r.status().as_u16();
        let text = r.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    pub async fn transcribe(&self, audio: Vec<u8>, fields: &[(&str, &str)]) -> (u16, Value) {
        let mut form = Form::new().part("file", Part::bytes(audio).file_name("audio"));
        for (k, v) in fields {
            form = form.text(k.to_string(), v.to_string());
        }
        let r = self.http.post(self.url("/v1/transcribe")).bearer_auth(TOKEN).multipart(form).send().await.unwrap();
        let status = r.status().as_u16();
        (status, r.json().await.unwrap())
    }

    /// Ждёт завершения задачи.
    pub async fn wait_job(&self, id: &str) -> Value {
        let t0 = Instant::now();
        loop {
            let (s, v) = self.get(&format!("/v1/jobs/{id}")).await;
            assert_eq!(s, 200, "{v}");
            if v["status"] == "done" || v["status"] == "failed" {
                return v;
            }
            assert!(t0.elapsed() < Duration::from_secs(120), "задача не завершилась: {v}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

pub fn rss_mb() -> u64 {
    let st = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    st.lines().find_map(|l| l.strip_prefix("VmRSS:")).and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok()).unwrap_or(0) / 1024
}
