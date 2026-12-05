//! tiny-ovoz: HTTP-сервис распознавания речи.
//!
//! Аудио и текст не пишутся ни на диск, ни в логи: в логах — id запроса, длительность, язык, время.

pub mod api;
pub mod config;
pub mod error;
pub mod jobs;
pub mod metrics;
pub mod state;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{DefaultBodyLimit, MatchedPath, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use tracing::Instrument;

pub use config::Settings;
pub use state::AppState;

use crate::error::{ApiError, ErrorCode};

/// Арен glibc malloc. По умолчанию их до 8 × ядер: десятки потоков `spawn_blocking` держат каждый свою, и память
/// дробится — RSS растёт с каждым раундом запросов (замер: 570 → 740 МБ за 8 раундов по 20 запросов, с 2 аренами —
/// ровно ~360 МБ при той же скорости; mimalloc — ровно, но ~1,1 ГБ). Переменная `MALLOC_ARENA_MAX` главнее.
const MALLOC_ARENAS: i32 = 2;

/// Ограничить арены glibc malloc. Вызывать в начале `main`, до runtime tokio: на потоки, уже получившие арену,
/// это не действует (с `#[tokio::main]` рост памяти оставался: 575 → 954 МБ за 10 раундов).
pub fn limit_malloc_arenas() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
        // SAFETY: mallopt только меняет параметр аллокатора; M_ARENA_MAX есть в glibc с 2.10.
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, MALLOC_ARENAS);
        }
    }
}

/// Запас тела запроса сверх файла (поля формы, границы multipart).
const FORM_OVERHEAD: usize = 64 * 1024;

pub fn router(st: Arc<AppState>) -> Router {
    let limit = st.settings.max_upload_mb * 1024 * 1024 + FORM_OVERHEAD;
    let v1 = Router::new()
        .route("/v1/transcribe", post(api::transcribe))
        .route("/v1/jobs/{id}", get(api::job))
        .route("/v1/models", get(api::models))
        .layer(middleware::from_fn_with_state(st.clone(), auth))
        .layer(DefaultBodyLimit::max(limit));
    Router::new()
        .merge(v1)
        .route("/healthz", get(api::healthz))
        .route("/readyz", get(api::readyz))
        .route("/metrics", get(api::metrics))
        .route("/v1/openapi.json", get(api::openapi))
        .layer(middleware::from_fn_with_state(st.clone(), request_log))
        .with_state(st)
}

/// Фоновые работы: очистка задач старше TTL.
pub fn spawn_background(st: Arc<AppState>) {
    tokio::spawn(async move {
        let mut t = tokio::time::interval(Duration::from_secs(60));
        loop {
            t.tick().await;
            let n = st.jobs.sweep();
            if n > 0 {
                tracing::debug!(removed = n, "jobs swept");
            }
        }
    });
}

/// Bearer-токен; пустой `API_TOKEN` (только в тестах) — без проверки.
async fn auth(State(st): State<Arc<AppState>>, req: Request, next: Next) -> Result<Response, ApiError> {
    let want = st.settings.api_token.as_bytes();
    if !want.is_empty() {
        let got = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("").as_bytes();
        if !constant_time_eq(got, want) {
            return Err(ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized", "нужен заголовок Authorization: Bearer <API_TOKEN>"));
        }
    }
    Ok(next.run(req).await)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// id запроса (свой `x-request-id` клиента, если разумный, иначе новый), строка лога и метрики по завершении.
async fn request_log(State(st): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let id = req
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty() && v.len() <= 64 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    // шаблон маршрута, не сам путь: id задач в метки не попадают
    let route = req.extensions().get::<MatchedPath>().map(|m| m.as_str().to_string()).unwrap_or_else(|| "other".into());
    let span = tracing::info_span!("request", request_id = %id);
    let t0 = Instant::now();
    let mut resp = next.run(req).instrument(span.clone()).await;
    let ms = t0.elapsed().as_millis() as u64;
    st.metrics.request(&route, resp.status().as_u16());
    if let Some(code) = resp.extensions().get::<ErrorCode>() {
        st.metrics.error(&code.0);
    }
    span.in_scope(|| {
        // пробы здоровья и сбор метрик не засоряют лог
        if path == "/healthz" || path == "/readyz" || path == "/metrics" {
            tracing::debug!(%method, path, status = resp.status().as_u16(), ms, "request");
        } else {
            tracing::info!(%method, path, status = resp.status().as_u16(), ms, "request");
        }
    });
    if let Ok(v) = HeaderValue::from_str(&id) {
        resp.headers_mut().insert("x-request-id", v);
    }
    resp
}

#[cfg(test)]
mod tests {
    #[test]
    fn ct_eq() {
        assert!(super::constant_time_eq(b"abc", b"abc"));
        assert!(!super::constant_time_eq(b"abc", b"abd"));
        assert!(!super::constant_time_eq(b"ab", b"abc"));
    }
}
