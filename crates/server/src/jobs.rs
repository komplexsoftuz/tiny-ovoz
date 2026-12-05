//! Долгие задачи: хранятся в памяти процесса, результат — `JOB_TTL_SEC` после завершения.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tiny_ovoz_core::Transcript;
use uuid::Uuid;

use crate::error::ErrorBody;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Running,
    Done,
    Failed,
}

/// Состояние задачи (тело `GET /v1/jobs/{id}` и колбэка).
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct JobView {
    pub job_id: Uuid,
    pub status: JobStatus,
    /// 0..1.
    pub progress: f32,
    pub duration_sec: f64,
    /// Unix-время, с.
    pub created_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Transcript>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
}

struct Job {
    view: JobView,
    finished: Option<Instant>,
}

pub struct Jobs {
    map: Mutex<HashMap<Uuid, Job>>,
    ttl: Duration,
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl Jobs {
    pub fn new(ttl: Duration) -> Jobs {
        Jobs { map: Mutex::new(HashMap::new()), ttl }
    }

    /// Новая задача в очереди.
    pub fn create(&self, duration_sec: f64) -> JobView {
        let view = JobView {
            job_id: Uuid::new_v4(),
            status: JobStatus::Queued,
            progress: 0.0,
            duration_sec,
            created_at: unix_now(),
            finished_at: None,
            result: None,
            error: None,
        };
        self.map.lock().unwrap().insert(view.job_id, Job { view: view.clone(), finished: None });
        view
    }

    pub fn get(&self, id: Uuid) -> Option<JobView> {
        self.map.lock().unwrap().get(&id).map(|j| j.view.clone())
    }

    pub fn running(&self, id: Uuid) {
        self.update(id, |v| v.status = JobStatus::Running);
    }

    pub fn progress(&self, id: Uuid, p: f32) {
        self.update(id, |v| v.progress = (p * 1000.0).round() / 1000.0);
    }

    /// Итог: результат или ошибка. Возвращает состояние для колбэка.
    pub fn finish(&self, id: Uuid, r: Result<Transcript, ErrorBody>) -> Option<JobView> {
        let mut m = self.map.lock().unwrap();
        let j = m.get_mut(&id)?;
        match r {
            Ok(t) => {
                j.view.status = JobStatus::Done;
                j.view.progress = 1.0;
                j.view.result = Some(t);
            }
            Err(e) => {
                j.view.status = JobStatus::Failed;
                j.view.error = Some(e);
            }
        }
        j.view.finished_at = Some(unix_now());
        j.finished = Some(Instant::now());
        Some(j.view.clone())
    }

    fn update(&self, id: Uuid, f: impl FnOnce(&mut JobView)) {
        if let Some(j) = self.map.lock().unwrap().get_mut(&id) {
            f(&mut j.view);
        }
    }

    /// Удаляет завершённые задачи старше TTL; возвращает, сколько удалено.
    pub fn sweep(&self) -> usize {
        let mut m = self.map.lock().unwrap();
        let before = m.len();
        m.retain(|_, j| j.finished.is_none_or(|t| t.elapsed() < self.ttl));
        before - m.len()
    }

    /// Задачи по состояниям: (в очереди, идут).
    pub fn counts(&self) -> (usize, usize) {
        let m = self.map.lock().unwrap();
        let q = m.values().filter(|j| j.view.status == JobStatus::Queued).count();
        let r = m.values().filter(|j| j.view.status == JobStatus::Running).count();
        (q, r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_and_ttl() {
        let jobs = Jobs::new(Duration::from_millis(50));
        let v = jobs.create(130.0);
        assert_eq!(jobs.get(v.job_id).unwrap().status, JobStatus::Queued);
        jobs.running(v.job_id);
        jobs.progress(v.job_id, 0.4567);
        let g = jobs.get(v.job_id).unwrap();
        assert_eq!((g.status, g.progress), (JobStatus::Running, 0.457));
        assert_eq!(jobs.counts(), (0, 1));
        let done = jobs.finish(v.job_id, Err(ErrorBody { error: "bad_audio".into(), message: "x".into() })).unwrap();
        assert_eq!(done.status, JobStatus::Failed);
        assert!(done.finished_at.is_some());
        assert_eq!(jobs.sweep(), 0);
        std::thread::sleep(Duration::from_millis(60));
        // незавершённые не удаляются никогда
        let pending = jobs.create(200.0);
        assert_eq!(jobs.sweep(), 1);
        assert!(jobs.get(v.job_id).is_none());
        assert!(jobs.get(pending.job_id).is_some());
    }
}
