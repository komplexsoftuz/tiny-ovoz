//! Общее состояние: модели, задачи, допуск запросов (очередь и звук в памяти).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::http::StatusCode;
use tiny_ovoz_core::Engine;
use tokio::sync::Semaphore;

use crate::config::Settings;
use crate::error::ApiError;
use crate::jobs::Jobs;
use crate::metrics::{Gauges, Metrics};

pub struct AppState {
    pub settings: Settings,
    engine: OnceLock<Arc<Engine>>,
    load_error: Mutex<Option<String>>,
    pub jobs: Jobs,
    /// Разрешения на расшифровку: `WORKERS` штук.
    pub workers: Arc<Semaphore>,
    /// Запросы и задачи от приёма до ответа / завершения.
    in_flight: AtomicUsize,
    /// Сэмплов звука в памяти по всем запросам и задачам.
    audio_samples: AtomicU64,
    /// Ждут воркера.
    waiting: AtomicUsize,
    pub http: reqwest::Client,
    pub metrics: Metrics,
}

impl AppState {
    pub fn new(settings: Settings) -> Arc<AppState> {
        Arc::new(AppState {
            jobs: Jobs::new(Duration::from_secs(settings.job_ttl_sec)),
            workers: Arc::new(Semaphore::new(settings.workers)),
            settings,
            engine: OnceLock::new(),
            load_error: Mutex::new(None),
            in_flight: AtomicUsize::new(0),
            audio_samples: AtomicU64::new(0),
            waiting: AtomicUsize::new(0),
            metrics: Metrics::default(),
            http: reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().expect("reqwest client"),
        })
    }

    /// Загрузить модели (блокирует; ошибка остаётся в `/readyz`).
    pub fn load_engine(&self) -> anyhow::Result<()> {
        let r = Engine::load(self.settings.engine_config()).map_err(anyhow::Error::from);
        match r {
            Ok(e) => {
                let _ = self.engine.set(Arc::new(e));
                Ok(())
            }
            Err(e) => {
                *self.load_error.lock().unwrap() = Some(e.to_string());
                Err(e)
            }
        }
    }

    /// Уже загруженные модели (для тестов: одни на много серверов).
    pub fn set_engine(&self, e: Arc<Engine>) {
        let _ = self.engine.set(e);
    }

    pub fn engine(&self) -> Result<Arc<Engine>, ApiError> {
        self.engine.get().cloned().ok_or_else(|| {
            let why = self.load_error.lock().unwrap().clone().unwrap_or_else(|| "модели загружаются".into());
            ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "model_not_ready", why)
        })
    }

    /// Место для запроса: не больше `WORKERS + QUEUE_MAX` одновременно, иначе `busy`.
    pub fn admit(self: &Arc<Self>) -> Result<Slot, ApiError> {
        let max = self.settings.workers + self.settings.queue_max;
        let prev = self.in_flight.fetch_add(1, Ordering::SeqCst);
        if prev >= max {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            return Err(ApiError::busy(format!("очередь полна: {max} запросов в работе")));
        }
        Ok(Slot { st: self.clone(), samples: 0 })
    }

    /// Разрешение воркера; пока ждём — учитываемся в длине очереди.
    pub async fn worker(&self) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let p = self.workers.clone().acquire_owned().await;
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        p.map_err(|e| ApiError::internal(e.to_string()))
    }

    pub fn gauges(&self) -> Gauges {
        let (in_flight, audio_in_memory_sec) = self.load();
        let (jobs_queued, jobs_running) = self.jobs.counts();
        Gauges {
            ready: self.engine.get().is_some(),
            workers: self.settings.workers,
            workers_busy: self.settings.workers.saturating_sub(self.workers.available_permits()),
            queue_length: self.waiting.load(Ordering::SeqCst),
            in_flight,
            audio_in_memory_sec,
            jobs_queued,
            jobs_running,
        }
    }

    /// (запросов в работе, звука в памяти, с).
    pub fn load(&self) -> (usize, f64) {
        (self.in_flight.load(Ordering::SeqCst), self.audio_samples.load(Ordering::SeqCst) as f64 / tiny_ovoz_core::audio::SAMPLE_RATE as f64)
    }
}

/// Место запроса в работе; освобождается при drop.
pub struct Slot {
    st: Arc<AppState>,
    samples: u64,
}

impl Slot {
    /// Учесть декодированный звук: сверх `MAX_AUDIO_IN_MEMORY_SEC` — `busy`.
    pub fn reserve_audio(&mut self, samples: u64) -> Result<(), ApiError> {
        let max = (self.st.settings.max_audio_in_memory_sec * tiny_ovoz_core::audio::SAMPLE_RATE as f64) as u64;
        let a = &self.st.audio_samples;
        let mut cur = a.load(Ordering::SeqCst);
        loop {
            if cur + samples > max {
                return Err(ApiError::busy("слишком много звука в обработке, повторите позже"));
            }
            match a.compare_exchange_weak(cur, cur + samples, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => break,
                Err(now) => cur = now,
            }
        }
        self.samples += samples;
        Ok(())
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.st.in_flight.fetch_sub(1, Ordering::SeqCst);
        self.st.audio_samples.fetch_sub(self.samples, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_limits() {
        let st = AppState::new(Settings { workers: 1, queue_max: 1, max_audio_in_memory_sec: 10.0, ..Settings::default() });
        let mut a = st.admit().unwrap();
        let b = st.admit().unwrap();
        assert_eq!(st.admit().err().unwrap().body.error, "busy");
        a.reserve_audio(16_000 * 8).unwrap();
        assert_eq!(a.reserve_audio(16_000 * 3).unwrap_err().body.error, "busy");
        assert_eq!(st.load(), (2, 8.0));
        drop(a);
        drop(b);
        assert_eq!(st.load(), (0, 0.0));
        assert!(st.admit().is_ok());
    }
}
