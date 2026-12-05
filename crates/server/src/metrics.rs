//! Метрики Prometheus (`GET /metrics`), текстовый формат 0.0.4. Без внешних зависимостей: счётчики под мьютексом,
//! гистограммы с фиксированными границами. Метки — только из закрытых наборов (шаблон маршрута, код ошибки, модель,
//! язык), id задач в метки не попадают.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Mutex;

/// Границы RTF (время обработки / длительность записи).
const RTF_BUCKETS: [f64; 9] = [0.01, 0.02, 0.05, 0.1, 0.2, 0.3, 0.5, 1.0, 2.0];
/// Границы времени обработки, с.
const SECONDS_BUCKETS: [f64; 11] = [0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0];

struct Histogram {
    bounds: &'static [f64],
    counts: Vec<u64>, // по границам, не накопительно; последний — +Inf
    sum: f64,
    count: u64,
}

impl Histogram {
    fn new(bounds: &'static [f64]) -> Histogram {
        Histogram { bounds, counts: vec![0; bounds.len() + 1], sum: 0.0, count: 0 }
    }

    fn observe(&mut self, v: f64) {
        let i = self.bounds.iter().position(|&b| v <= b).unwrap_or(self.bounds.len());
        self.counts[i] += 1;
        self.sum += v;
        self.count += 1;
    }

    fn render(&self, out: &mut String, name: &str) {
        let mut acc = 0;
        for (i, b) in self.bounds.iter().enumerate() {
            acc += self.counts[i];
            let _ = writeln!(out, "{name}_bucket{{le=\"{b}\"}} {acc}");
        }
        acc += self.counts[self.bounds.len()];
        let _ = writeln!(out, "{name}_bucket{{le=\"+Inf\"}} {acc}");
        let _ = writeln!(out, "{name}_sum {}", self.sum);
        let _ = writeln!(out, "{name}_count {}", self.count);
    }
}

struct Inner {
    requests: BTreeMap<(String, u16), u64>,
    errors: BTreeMap<String, u64>,
    transcriptions: BTreeMap<(String, String), u64>,
    audio_seconds: f64,
    rtf: Histogram,
    processing: Histogram,
}

pub struct Metrics(Mutex<Inner>);

/// Мгновенные значения, которые знает состояние сервиса.
pub struct Gauges {
    pub ready: bool,
    pub workers: usize,
    pub workers_busy: usize,
    /// Запросы и задачи, ждущие воркера.
    pub queue_length: usize,
    pub in_flight: usize,
    pub audio_in_memory_sec: f64,
    pub jobs_queued: usize,
    pub jobs_running: usize,
}

impl Default for Metrics {
    fn default() -> Metrics {
        Metrics(Mutex::new(Inner {
            requests: BTreeMap::new(),
            errors: BTreeMap::new(),
            transcriptions: BTreeMap::new(),
            audio_seconds: 0.0,
            rtf: Histogram::new(&RTF_BUCKETS),
            processing: Histogram::new(&SECONDS_BUCKETS),
        }))
    }
}

/// Значение метки по правилам формата: `\`, `"` и перевод строки экранируются.
fn label(v: &str) -> String {
    v.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

impl Metrics {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Запрос: шаблон маршрута (`/v1/jobs/{id}`; неизвестный путь — `other`) и статус.
    pub fn request(&self, route: &str, status: u16) {
        *self.lock().requests.entry((route.to_string(), status)).or_default() += 1;
    }

    pub fn error(&self, code: &str) {
        *self.lock().errors.entry(code.to_string()).or_default() += 1;
    }

    /// Готовая расшифровка.
    pub fn transcribed(&self, model: &str, lang: &str, duration_sec: f64, processing_ms: u64) {
        let mut m = self.lock();
        *m.transcriptions.entry((model.to_string(), lang.to_string())).or_default() += 1;
        m.audio_seconds += duration_sec;
        let secs = processing_ms as f64 / 1000.0;
        m.processing.observe(secs);
        if duration_sec > 0.0 {
            m.rtf.observe(secs / duration_sec);
        }
    }

    pub fn render(&self, g: &Gauges) -> String {
        let m = self.lock();
        let mut o = String::with_capacity(4096);
        let head = |o: &mut String, name: &str, kind: &str, help: &str| {
            let _ = writeln!(o, "# HELP {name} {help}\n# TYPE {name} {kind}");
        };
        head(&mut o, "tiny_ovoz_requests_total", "counter", "HTTP requests by route and status.");
        for ((route, status), n) in &m.requests {
            let _ = writeln!(o, "tiny_ovoz_requests_total{{route=\"{}\",status=\"{status}\"}} {n}", label(route));
        }
        head(&mut o, "tiny_ovoz_errors_total", "counter", "API errors by code.");
        for (code, n) in &m.errors {
            let _ = writeln!(o, "tiny_ovoz_errors_total{{code=\"{}\"}} {n}", label(code));
        }
        head(&mut o, "tiny_ovoz_transcriptions_total", "counter", "Finished transcriptions by model and language code.");
        for ((model, lang), n) in &m.transcriptions {
            let _ = writeln!(o, "tiny_ovoz_transcriptions_total{{model=\"{}\",lang=\"{}\"}} {n}", label(model), label(lang));
        }
        head(&mut o, "tiny_ovoz_audio_seconds_total", "counter", "Seconds of audio transcribed.");
        let _ = writeln!(o, "tiny_ovoz_audio_seconds_total {}", m.audio_seconds);
        head(&mut o, "tiny_ovoz_rtf", "histogram", "Real-time factor: processing time / audio duration.");
        m.rtf.render(&mut o, "tiny_ovoz_rtf");
        head(&mut o, "tiny_ovoz_processing_seconds", "histogram", "Processing time per transcription (decode + language ID + ASR).");
        m.processing.render(&mut o, "tiny_ovoz_processing_seconds");
        for (name, help, v) in [
            ("tiny_ovoz_ready", "1 when models are loaded.", g.ready as u8 as f64),
            ("tiny_ovoz_workers", "Concurrent transcriptions allowed (WORKERS).", g.workers as f64),
            ("tiny_ovoz_workers_busy", "Transcriptions running now.", g.workers_busy as f64),
            ("tiny_ovoz_queue_length", "Requests and jobs waiting for a worker.", g.queue_length as f64),
            ("tiny_ovoz_in_flight", "Requests and jobs admitted and not finished.", g.in_flight as f64),
            ("tiny_ovoz_audio_in_memory_seconds", "Decoded audio held in memory, seconds.", g.audio_in_memory_sec),
            ("tiny_ovoz_jobs_queued", "Long jobs waiting.", g.jobs_queued as f64),
            ("tiny_ovoz_jobs_running", "Long jobs running.", g.jobs_running as f64),
        ] {
            head(&mut o, name, "gauge", help);
            let _ = writeln!(o, "{name} {v}");
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_prometheus_text() {
        let m = Metrics::default();
        m.request("/v1/transcribe", 200);
        m.request("/v1/transcribe", 200);
        m.request("/v1/jobs/{id}", 404);
        m.error("not_found");
        m.transcribed("uz", "uz-Latn", 10.0, 400);
        m.transcribed("en-ru-uk", "ru", 100.0, 70_000);
        let g = Gauges { ready: true, workers: 4, workers_busy: 1, queue_length: 2, in_flight: 3, audio_in_memory_sec: 12.5, jobs_queued: 1, jobs_running: 1 };
        let t = m.render(&g);
        assert!(t.contains("tiny_ovoz_requests_total{route=\"/v1/transcribe\",status=\"200\"} 2"), "{t}");
        assert!(t.contains("tiny_ovoz_errors_total{code=\"not_found\"} 1"));
        assert!(t.contains("tiny_ovoz_transcriptions_total{model=\"uz\",lang=\"uz-Latn\"} 1"));
        assert!(t.contains("tiny_ovoz_audio_seconds_total 110"));
        // RTF 0,04 и 0,7: в ведре 0,05 — одна, в 1,0 — обе
        assert!(t.contains("tiny_ovoz_rtf_bucket{le=\"0.05\"} 1"));
        assert!(t.contains("tiny_ovoz_rtf_bucket{le=\"1\"} 2"));
        assert!(t.contains("tiny_ovoz_rtf_bucket{le=\"+Inf\"} 2"));
        assert!(t.contains("tiny_ovoz_rtf_count 2"));
        assert!(t.contains("tiny_ovoz_queue_length 2"));
        assert!(t.contains("tiny_ovoz_ready 1"));
        // у каждой метрики есть HELP и TYPE
        assert_eq!(t.matches("# TYPE").count(), t.matches("# HELP").count());
        assert_eq!(label("a\"b\\c"), "a\\\"b\\\\c");
    }
}
