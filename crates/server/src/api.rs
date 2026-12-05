//! Обработчики HTTP и описание OpenAPI.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use tiny_ovoz_core::{Lang, Request, Transcript, UzScript, audio};
use utoipa::OpenApi;
use uuid::Uuid;

use crate::error::{ApiError, ErrorBody};
use crate::jobs::{JobStatus, JobView};
use crate::state::AppState;

/// Поля формы `POST /v1/transcribe` (для документации; параметры можно передать и в query).
#[allow(dead_code)]
#[derive(utoipa::ToSchema)]
pub struct TranscribeForm {
    /// Аудио: ogg/opus, mp3, m4a, wav, webm; любой sample rate и число каналов.
    #[schema(value_type = String, format = Binary)]
    file: Vec<u8>,
    /// `auto`, `uz`, `ru`, `en`; по умолчанию `auto`.
    lang: Option<String>,
    /// Письменность узбекского: `latn`, `mixed` (латиница с русскими вставками), `cyrl`; по умолчанию `cyrl`.
    uz_script: Option<String>,
    /// Ширина beam 1–8 (1 — жадный поиск, быстрее); по умолчанию 4.
    beam: Option<u32>,
    /// Разбивка на абзацы (`\n\n` в `text`); по умолчанию `false`.
    paragraphs: Option<bool>,
    /// Вернуть слова с таймкодами; по умолчанию `true`.
    words: Option<bool>,
    /// Узбекская латиница как её пишет модель (`ş ç ö ğ`), без приведения к `sh ch oʻ gʻ`; по умолчанию `false`.
    uz_latin_raw: Option<bool>,
    /// Для долгой задачи: куда отправить POST с состоянием задачи по завершении (http/https).
    callback_url: Option<String>,
}

/// Ответ 202: запись длиннее `SYNC_MAX_SEC`, результат — в `GET /v1/jobs/{id}`.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct JobAccepted {
    pub job_id: Uuid,
    pub status: JobStatus,
    pub duration_sec: f64,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct ModelInfo {
    /// `uz` или `en-ru-uk`.
    pub name: String,
    pub file: String,
    /// Коды языков модели.
    pub langs: Vec<String>,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct ModelsResponse {
    pub ready: bool,
    pub tinyasr_version: u32,
    pub models: Vec<ModelInfo>,
    /// Автоопределение языка (tinylid) доступно.
    pub language_id: bool,
    /// Абзацы (tinypar) доступны.
    pub paragraphs: bool,
    pub workers: usize,
    pub threads_per_job: usize,
    pub max_duration_sec: f64,
    pub sync_max_sec: f64,
    pub max_upload_mb: usize,
}

#[derive(OpenApi)]
#[openapi(
    info(title = "tiny-ovoz", description = "Локальное распознавание речи (uz / ru / en) на tinyasr. Авторизация: `Authorization: Bearer <API_TOKEN>`.", license(name = "GPL-3.0-or-later")),
    paths(transcribe, job, models, healthz, readyz, metrics),
    components(schemas(TranscribeForm, Transcript, tiny_ovoz_core::Word, JobAccepted, JobView, JobStatus, ErrorBody, ModelsResponse, ModelInfo)),
    modifiers(&BearerAuth),
)]
pub struct ApiDoc;

struct BearerAuth;

impl utoipa::Modify for BearerAuth {
    fn modify(&self, api: &mut utoipa::openapi::OpenApi) {
        use utoipa::openapi::security::{Http, HttpAuthScheme, SecurityScheme};
        api.components.get_or_insert_with(Default::default).add_security_scheme("bearer", SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)));
    }
}

/// Расшифровать запись.
///
/// Запись не длиннее `SYNC_MAX_SEC` (120 с) — результат сразу (200). Длиннее — задача в очереди (202), её состояние —
/// в `GET /v1/jobs/{id}`. Параметры — полями формы или в query (поле формы главнее).
#[utoipa::path(
    post, path = "/v1/transcribe", security(("bearer" = [])),
    request_body(content = TranscribeForm, content_type = "multipart/form-data"),
    responses(
        (status = 200, description = "Результат", body = Transcript),
        (status = 202, description = "Долгая запись: задача в очереди", body = JobAccepted,
            headers(("location" = String, description = "/v1/jobs/{id}"))),
        (status = 400, description = "`bad_request`, `bad_audio`", body = ErrorBody),
        (status = 401, description = "`unauthorized`", body = ErrorBody),
        (status = 413, description = "`too_long` (дольше `MAX_DURATION_SEC`), `file_too_large` (больше `MAX_UPLOAD_MB`)", body = ErrorBody),
        (status = 422, description = "`unsupported_language`", body = ErrorBody),
        (status = 429, description = "`busy`: очередь полна", body = ErrorBody),
        (status = 503, description = "`model_not_ready`", body = ErrorBody),
    ),
)]
pub async fn transcribe(State(st): State<Arc<AppState>>, Query(query): Query<HashMap<String, String>>, mut mp: Multipart) -> Result<Response, ApiError> {
    let engine = st.engine()?;
    // место в очереди — до чтения тела: занятому сервису 100 МБ ни к чему
    let mut slot = st.admit()?;

    let mut params = query;
    let mut file: Option<axum::body::Bytes> = None;
    while let Some(field) = mp.next_field().await? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "file" {
            file = Some(field.bytes().await?);
        } else {
            let v = field.text().await?;
            params.insert(name, v);
        }
    }
    let (req, callback) = parse_params(&params)?;
    engine.validate(&req)?;
    let file = file.ok_or_else(|| ApiError::bad_request("нет поля file с аудио"))?;

    let t0 = Instant::now();
    let max = st.settings.max_duration_sec;
    let pcm = tokio::task::spawn_blocking(move || audio::decode(audio::Source::Bytes(&file), max)).await.map_err(|e| ApiError::internal(e.to_string()))??;
    let decode_ms = t0.elapsed().as_millis() as u64;
    slot.reserve_audio(pcm.len() as u64)?;
    let duration_sec = (pcm.duration_sec() * 100.0).round() / 100.0;

    if pcm.duration_sec() <= st.settings.sync_max_sec {
        let permit = st.worker().await?;
        let e = engine.clone();
        let (mut tr, _) = tokio::task::spawn_blocking(move || {
            let r = e.transcribe_pcm(&pcm, &req, |_| {});
            drop(permit);
            r
        })
        .await
        .map_err(|e| ApiError::internal(e.to_string()))??;
        tr.processing_ms += decode_ms;
        st.metrics.transcribed(tr.model, &tr.lang, tr.duration_sec, tr.processing_ms);
        tracing::info!(duration_sec = tr.duration_sec, lang = %tr.lang, model = tr.model, processing_ms = tr.processing_ms, "transcribed");
        drop(slot);
        return Ok(Json(tr).into_response());
    }

    let view = st.jobs.create(duration_sec);
    let id = view.job_id;
    tracing::info!(job_id = %id, duration_sec, "job queued");
    let st2 = st.clone();
    tokio::spawn(async move {
        let _slot = slot;
        let r = run_job(&st2, id, engine, pcm, req, decode_ms).await;
        let view = st2.jobs.finish(id, r);
        if let (Some(url), Some(view)) = (callback, view) {
            send_callback(&st2, url, view).await;
        }
    });
    let body = JobAccepted { job_id: id, status: JobStatus::Queued, duration_sec };
    Ok((StatusCode::ACCEPTED, [(header::LOCATION, format!("/v1/jobs/{id}"))], Json(body)).into_response())
}

async fn run_job(
    st: &Arc<AppState>,
    id: Uuid,
    engine: Arc<tiny_ovoz_core::Engine>,
    pcm: tiny_ovoz_core::Pcm,
    req: Request,
    decode_ms: u64,
) -> Result<Transcript, ErrorBody> {
    let permit = st.worker().await.map_err(|e| e.body)?;
    st.jobs.running(id);
    let st2 = st.clone();
    let r = tokio::task::spawn_blocking(move || {
        let r = engine.transcribe_pcm(&pcm, &req, |p| st2.jobs.progress(id, p));
        drop(permit);
        r
    })
    .await;
    match r {
        Ok(Ok((mut tr, _))) => {
            tr.processing_ms += decode_ms;
            st.metrics.transcribed(tr.model, &tr.lang, tr.duration_sec, tr.processing_ms);
            tracing::info!(job_id = %id, duration_sec = tr.duration_sec, lang = %tr.lang, model = tr.model, processing_ms = tr.processing_ms, "job done");
            Ok(tr)
        }
        Ok(Err(e)) => {
            tracing::warn!(job_id = %id, error = e.code(), "job failed");
            st.metrics.error(e.code());
            Err(ApiError::from(e).body)
        }
        Err(e) => Err(ApiError::internal(e.to_string()).body),
    }
}

/// POST состояния задачи на `url`: до 3 попыток (через 1 и 5 с).
async fn send_callback(st: &AppState, url: reqwest::Url, view: JobView) {
    for (attempt, pause) in [(1, 1), (2, 5), (3, 0)] {
        let r = st.http.post(url.clone()).timeout(Duration::from_secs(st.settings.callback_timeout_sec)).json(&view).send().await;
        match r {
            Ok(resp) if resp.status().is_success() => {
                tracing::info!(job_id = %view.job_id, attempt, "callback delivered");
                return;
            }
            Ok(resp) => tracing::warn!(job_id = %view.job_id, attempt, status = resp.status().as_u16(), "callback rejected"),
            Err(e) => tracing::warn!(job_id = %view.job_id, attempt, error = %e.without_url(), "callback failed"),
        }
        tokio::time::sleep(Duration::from_secs(pause)).await;
    }
}

fn parse_bool(name: &str, v: &str) -> Result<bool, ApiError> {
    match v.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(ApiError::bad_request(format!("{name}: true или false"))),
    }
}

/// Параметры запроса; неизвестные — ошибка (опечатка в имени не должна молча менять результат).
fn parse_params(p: &HashMap<String, String>) -> Result<(Request, Option<reqwest::Url>), ApiError> {
    let mut req = Request::default();
    let mut callback = None;
    for (k, v) in p {
        let v = v.trim();
        match k.as_str() {
            "lang" => {
                req.lang = match v {
                    "" | "auto" => None,
                    _ => Some(
                        Lang::parse(v)
                            .ok_or_else(|| ApiError::from(tiny_ovoz_core::Error::UnsupportedLanguage(format!("{v}: поддерживаются auto, uz, ru, en"))))?,
                    ),
                }
            }
            "uz_script" => req.uz_script = UzScript::parse(v).ok_or_else(|| ApiError::bad_request("uz_script: latn, mixed или cyrl"))?,
            "beam" => req.beam = v.parse().map_err(|_| ApiError::bad_request("beam: число 1–8"))?,
            "paragraphs" => req.paragraphs = parse_bool(k, v)?,
            "words" => req.words = parse_bool(k, v)?,
            "uz_latin_raw" => req.uz_latin_raw = parse_bool(k, v)?,
            "callback_url" => {
                let u = reqwest::Url::parse(v).map_err(|_| ApiError::bad_request("callback_url: неверный URL"))?;
                if !matches!(u.scheme(), "http" | "https") {
                    return Err(ApiError::bad_request("callback_url: только http или https"));
                }
                callback = Some(u);
            }
            _ => return Err(ApiError::bad_request(format!("неизвестный параметр {k}"))),
        }
    }
    Ok((req, callback))
}

/// Состояние долгой задачи.
#[utoipa::path(
    get, path = "/v1/jobs/{id}", security(("bearer" = [])),
    params(("id" = Uuid, Path, description = "job_id из ответа 202")),
    responses(
        (status = 200, description = "Состояние; при `done` — `result`, при `failed` — `error`", body = JobView),
        (status = 401, description = "`unauthorized`", body = ErrorBody),
        (status = 404, description = "`not_found`: нет такой задачи или прошло `JOB_TTL_SEC`", body = ErrorBody),
    ),
)]
pub async fn job(State(st): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<JobView>, ApiError> {
    let not_found = || ApiError::new(StatusCode::NOT_FOUND, "not_found", "нет такой задачи (или её результат уже удалён)");
    let id = Uuid::parse_str(&id).map_err(|_| not_found())?;
    st.jobs.get(id).map(Json).ok_or_else(not_found)
}

/// Загруженные модели и настройки.
#[utoipa::path(
    get, path = "/v1/models", security(("bearer" = [])),
    responses((status = 200, body = ModelsResponse), (status = 401, description = "`unauthorized`", body = ErrorBody)),
)]
pub async fn models(State(st): State<Arc<AppState>>) -> Json<ModelsResponse> {
    let s = &st.settings;
    let e = st.engine().ok();
    let models = e
        .as_ref()
        .map(|e| {
            e.models()
                .iter()
                .map(|m| ModelInfo { name: m.id.name().into(), file: m.id.file().into(), langs: m.langs().iter().map(|l| l.to_string()).collect() })
                .collect()
        })
        .unwrap_or_default();
    Json(ModelsResponse {
        ready: e.is_some(),
        tinyasr_version: tinyasr::version(),
        models,
        language_id: e.as_ref().is_some_and(|e| e.lid().is_some()),
        paragraphs: e.as_ref().is_some_and(|e| e.config().paragraphs),
        workers: s.workers,
        threads_per_job: s.threads_per_job,
        max_duration_sec: s.max_duration_sec,
        sync_max_sec: s.sync_max_sec,
        max_upload_mb: s.max_upload_mb,
    })
}

/// Процесс жив.
#[utoipa::path(get, path = "/healthz", responses((status = 200, description = "ok")))]
pub async fn healthz() -> &'static str {
    "ok"
}

/// Модели загружены, сервис принимает запросы.
#[utoipa::path(get, path = "/readyz", responses((status = 200, description = "ready"), (status = 503, description = "`model_not_ready`", body = ErrorBody)))]
pub async fn readyz(State(st): State<Arc<AppState>>) -> Result<&'static str, ApiError> {
    st.engine().map(|_| "ready")
}

/// Метрики Prometheus.
#[utoipa::path(get, path = "/metrics", responses((status = 200, description = "Prometheus text format 0.0.4", content_type = "text/plain")))]
pub async fn metrics(State(st): State<Arc<AppState>>) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")], st.metrics.render(&st.gauges()))
}

pub async fn openapi() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(kv: &[(&str, &str)]) -> HashMap<String, String> {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// docs/openapi.json совпадает с кодом; `UPDATE_OPENAPI=1 cargo test` перезаписывает файл.
    #[test]
    fn openapi_doc_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/openapi.json");
        let now = ApiDoc::openapi().to_pretty_json().unwrap() + "\n";
        if std::env::var("UPDATE_OPENAPI").is_ok_and(|v| v == "1") {
            std::fs::write(&path, &now).unwrap();
        }
        let saved = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(saved == now, "docs/openapi.json устарел: UPDATE_OPENAPI=1 cargo test -p tiny-ovoz-server openapi");
    }

    #[test]
    fn params() {
        let (r, cb) = parse_params(&p(&[("lang", "ru"), ("beam", "1"), ("words", "false"), ("callback_url", "http://x.local/cb")])).unwrap();
        assert_eq!((r.lang, r.beam, r.words), (Some(Lang::Ru), 1, false));
        assert!(cb.is_some());
        let (r, _) = parse_params(&p(&[("lang", "auto"), ("uz_script", "latn"), ("uz_latin_raw", "1")])).unwrap();
        assert_eq!((r.lang, r.uz_script, r.uz_latin_raw), (None, UzScript::Latn, true));
        let code = |kv: &[(&str, &str)]| parse_params(&p(kv)).unwrap_err().body.error;
        assert_eq!(code(&[("lang", "de")]), "unsupported_language");
        assert_eq!(code(&[("uz_script", "arab")]), "bad_request");
        assert_eq!(code(&[("beam", "x")]), "bad_request");
        assert_eq!(code(&[("paragraph", "true")]), "bad_request");
        assert_eq!(code(&[("callback_url", "file:///etc/passwd")]), "bad_request");
    }
}
