//! Интеграционные тесты HTTP API: каждый эндпоинт и каждый код ошибки.
//!
//! Нужны модели (`scripts/fetch-models.sh`) и записи (`python3 -I scripts/fetch-fleurs.py`); без них тесты
//! пропускаются, с `REQUIRE_MODELS=1` (CI) — падают.

mod common;

use std::time::Duration;

use common::*;
use reqwest::multipart::{Form, Part};
use serde_json::Value;
use tiny_ovoz_server::{AppState, Settings};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn health_ready_models_openapi() {
    let Some(s) = Server::default().await else { return };
    let r = reqwest::get(s.url("/healthz")).await.unwrap();
    assert_eq!((r.status().as_u16(), r.text().await.unwrap()), (200, "ok".into()));
    let r = reqwest::get(s.url("/readyz")).await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert!(r.headers().contains_key("x-request-id"));
    let (st, v) = s.get("/v1/models").await;
    assert_eq!(st, 200);
    assert_eq!(v["ready"], true);
    assert_eq!(v["tinyasr_version"], 8);
    assert_eq!(v["models"][0]["langs"], serde_json::json!(["en", "uz-Latn", "uz-Latin-Russian", "uz-Cyrl"]));
    assert_eq!(v["models"][1]["name"], "en-ru-uk");
    assert_eq!((v["language_id"].as_bool(), v["paragraphs"].as_bool()), (Some(true), Some(true)));
    let doc: Value = reqwest::get(s.url("/v1/openapi.json")).await.unwrap().json().await.unwrap();
    assert!(doc["paths"]["/v1/transcribe"]["post"].is_object());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn not_ready_is_503() {
    let Some(s) = Server::start(Settings::default(), false).await else { return };
    let r = reqwest::get(s.url("/readyz")).await.unwrap();
    assert_eq!(r.status().as_u16(), 503);
    // отказ до чтения тела: сервис отвечает и закрывает соединение, большое тело клиент не допишет
    let (st, v) = s.transcribe(b"x".to_vec(), &[]).await;
    assert_eq!((st, v["error"].as_str()), (503, Some("model_not_ready")));
    assert_eq!(s.get("/v1/models").await.1["ready"], false);
    // ошибка загрузки видна в /readyz
    let bad = AppState::new(Settings { models_dir: "/nonexistent".into(), ..Settings::default() });
    assert!(bad.load_engine().is_err());
    assert!(bad.engine().err().unwrap().body.message.contains("/nonexistent"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auth_required_on_v1() {
    let Some(s) = Server::default().await else { return };
    for auth in [None, Some("Bearer wrong"), Some(TOKEN)] {
        let mut r = s.http.get(s.url("/v1/models"));
        if let Some(a) = auth {
            r = r.header("authorization", a);
        }
        let resp = r.send().await.unwrap();
        assert_eq!(resp.status().as_u16(), 401, "{auth:?}");
        let v: Value = resp.json().await.unwrap();
        assert_eq!(v["error"], "unauthorized");
    }
    // без токена сервис отвечает, не дочитав тело, и закрывает соединение: большое тело клиент не допишет
    let r = s.http.post(s.url("/v1/transcribe")).multipart(Form::new().part("file", Part::bytes(b"x".to_vec()))).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 401);
    let r = s.http.get(s.url("/v1/models")).header("authorization", format!("Bearer {TOKEN}")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_transcription_each_language() {
    let Some(s) = Server::default().await else { return };
    let (st, v) = s.transcribe(clip("uz"), &[("uz_script", "latn")]).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!((v["lang"].as_str(), v["lang_detected"].as_str(), v["model"].as_str()), (Some("uz-Latn"), Some("uz"), Some("uz")));
    assert!(v["text"].as_str().unwrap().contains("shuningdek"), "{v}");
    assert!(!v["words"].as_array().unwrap().is_empty());
    assert!(v["processing_ms"].as_u64().unwrap() > 0 && v["duration_sec"].as_f64().unwrap() > 10.0);

    let (st, v) = s.transcribe(clip("ru"), &[("lang", "ru"), ("beam", "1"), ("words", "false")]).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!((v["lang"].as_str(), v["model"].as_str()), (Some("ru"), Some("en-ru-uk")));
    assert!(v.get("words").is_none() && v.get("lang_detected").is_none());

    let (st, v) = s.transcribe(clip("en"), &[("paragraphs", "true")]).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["lang"], "en");
    // параметры можно и в query
    let form = Form::new().part("file", Part::bytes(clip("uz")));
    let r = s.http.post(s.url("/v1/transcribe?lang=uz&uz_script=latn&uz_latin_raw=true")).bearer_auth(TOKEN).multipart(form).send().await.unwrap();
    let v: Value = r.json().await.unwrap();
    assert!(v["text"].as_str().unwrap().contains('ş'), "{v}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn error_codes() {
    let Some(s) = Server::default().await else { return };
    let check = |(st, v): (u16, Value), want: (u16, &str)| {
        assert_eq!((st, v["error"].as_str().unwrap_or("")), want, "{v}");
        assert!(v["message"].as_str().is_some_and(|m| !m.is_empty()));
    };
    check(s.transcribe(b"not audio".to_vec(), &[]).await, (400, "bad_audio"));
    check(s.transcribe(clip("en"), &[("beam", "0")]).await, (400, "bad_request"));
    check(s.transcribe(clip("en"), &[("uz_script", "arab")]).await, (400, "bad_request"));
    check(s.transcribe(clip("en"), &[("paragraph", "true")]).await, (400, "bad_request"));
    check(s.transcribe(clip("en"), &[("callback_url", "ftp://x")]).await, (400, "bad_request"));
    check(s.transcribe(clip("en"), &[("lang", "de")]).await, (422, "unsupported_language"));
    let r = s.http.post(s.url("/v1/transcribe")).bearer_auth(TOKEN).multipart(Form::new().text("lang", "en")).send().await.unwrap();
    check((r.status().as_u16(), r.json().await.unwrap()), (400, "bad_request"));
    check(s.get("/v1/jobs/00000000-0000-0000-0000-000000000000").await, (404, "not_found"));
    check(s.get("/v1/jobs/garbage").await, (404, "not_found"));

    // too_long: предел 5 с, запись 13 с
    let Some(short) = Server::start(Settings { max_duration_sec: 5.0, ..Settings::default() }, true).await else { return };
    check(short.transcribe(clip("uz"), &[]).await, (413, "too_long"));

    // file_too_large: предел 1 МБ
    let Some(small) = Server::start(Settings { max_upload_mb: 1, ..Settings::default() }, true).await else { return };
    check(small.transcribe(vec![0u8; 3 * 1024 * 1024 / 2], &[]).await, (413, "file_too_large"));

    // busy: все места заняты
    let Some(full) = Server::start(Settings { workers: 1, queue_max: 1, ..Settings::default() }, true).await else { return };
    let held = (full.st.admit().unwrap(), full.st.admit().unwrap());
    check(full.transcribe(b"x".to_vec(), &[]).await, (429, "busy")); // отказ до чтения тела
    drop(held);
    assert_eq!(full.transcribe(clip("en"), &[]).await.0, 200);

    // busy: звука в памяти больше предела (8 с, запись 13 с)
    let Some(tight) = Server::start(Settings { max_audio_in_memory_sec: 8.0, ..Settings::default() }, true).await else { return };
    check(tight.transcribe(clip("uz"), &[]).await, (429, "busy"));
    assert_eq!(tight.st.load(), (0, 0.0), "место и звук освобождены");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_audio_becomes_job_with_callback() {
    let Some(s) = Server::start(Settings { workers: 2, sync_max_sec: 60.0, ..Settings::default() }, true).await else { return };

    // приёмник колбэка
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let cb = axum::Router::new().route(
        "/cb",
        axum::routing::post(move |axum::Json(v): axum::Json<Value>| {
            let tx = tx.clone();
            async move {
                tx.send(v).unwrap();
                "ok"
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cb_url = format!("http://{}/cb", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, cb).await.unwrap() });

    let audio = long_wav("ru");
    let form = Form::new().part("file", Part::bytes(audio)).text("lang", "ru").text("beam", "1").text("callback_url", cb_url);
    let r = s.http.post(s.url("/v1/transcribe")).bearer_auth(TOKEN).multipart(form).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 202);
    let id = r.headers()["location"].to_str().unwrap().trim_start_matches("/v1/jobs/").to_string();
    let v: Value = r.json().await.unwrap();
    assert_eq!((v["job_id"].as_str(), v["status"].as_str()), (Some(id.as_str()), Some("queued")));
    assert!(v["duration_sec"].as_f64().unwrap() > 100.0);

    let done = s.wait_job(&id).await;
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(done["progress"], 1.0);
    let res = &done["result"];
    assert_eq!(res["lang"], "ru");
    assert!(res["text"].as_str().unwrap().chars().count() > 1000);
    let words = res["words"].as_array().unwrap();
    assert!(words.last().unwrap()["end"].as_f64().unwrap() > 100.0);

    let got = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.expect("колбэк пришёл").unwrap();
    assert_eq!(got["job_id"].as_str(), Some(id.as_str()));
    assert_eq!(got["status"], "done");
    assert_eq!(got["result"]["text"], res["text"]);
    assert_eq!(s.st.load(), (0, 0.0), "место и звук освобождены");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn metrics_count_requests_errors_and_transcriptions() {
    let Some(s) = Server::default().await else { return };
    assert_eq!(s.transcribe(clip("ru"), &[("lang", "ru"), ("beam", "1")]).await.0, 200);
    assert_eq!(s.transcribe(b"not audio".to_vec(), &[]).await.0, 400);
    assert_eq!(s.get("/v1/jobs/00000000-0000-0000-0000-000000000000").await.0, 404);
    // без токена, как /healthz
    let r = reqwest::get(s.url("/metrics")).await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert!(r.headers()["content-type"].to_str().unwrap().starts_with("text/plain; version=0.0.4"));
    let t = r.text().await.unwrap();
    for want in [
        "tiny_ovoz_requests_total{route=\"/v1/transcribe\",status=\"200\"} 1",
        "tiny_ovoz_requests_total{route=\"/v1/transcribe\",status=\"400\"} 1",
        // шаблон маршрута, не id задачи
        "tiny_ovoz_requests_total{route=\"/v1/jobs/{id}\",status=\"404\"} 1",
        "tiny_ovoz_errors_total{code=\"bad_audio\"} 1",
        "tiny_ovoz_errors_total{code=\"not_found\"} 1",
        "tiny_ovoz_transcriptions_total{model=\"en-ru-uk\",lang=\"ru\"} 1",
        "tiny_ovoz_rtf_count 1",
        "tiny_ovoz_ready 1",
        "tiny_ovoz_workers 2",
        "tiny_ovoz_queue_length 0",
        "tiny_ovoz_in_flight 0",
    ] {
        assert!(t.contains(want), "нет «{want}» в\n{t}");
    }
    assert!(!t.contains("00000000-0000"), "id задачи попал в метки");
}
