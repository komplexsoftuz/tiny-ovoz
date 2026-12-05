//! Нагрузка: 20 одновременных запросов несколько раундов — без ошибок и без роста памяти.
//! Отдельный файл — отдельный процесс: RSS не смешивается с другими тестами.
//! `LOAD_ROUNDS=N` — больше раундов.

mod common;

use std::sync::Arc;
use std::time::Instant;

use common::*;
use tiny_ovoz_server::Settings;

#[test]
fn twenty_concurrent_requests_without_leaks() {
    // как в main.rs: арены glibc ограничить до запуска потоков runtime
    tiny_ovoz_server::limit_malloc_arenas();
    tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap().block_on(load());
}

async fn load() {
    let Some(s) = Server::start(Settings { workers: 4, queue_max: 32, ..Settings::default() }, true).await else { return };
    let s = Arc::new(s);
    let audio: Vec<(Vec<u8>, &str)> =
        ["uz", "ru", "en"].iter().flat_map(|l| clips(l).into_iter().take(4).map(move |f| (std::fs::read(f).unwrap(), *l))).collect();
    let mut rss = Vec::new();
    let rounds: usize = std::env::var("LOAD_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
    for round in 0..rounds {
        let t0 = Instant::now();
        let mut tasks = Vec::new();
        for i in 0..20 {
            let s = s.clone();
            let (a, lang) = audio[i % audio.len()].clone();
            tasks.push(tokio::spawn(async move { (lang, s.transcribe(a, &[("beam", "1")]).await) }));
        }
        for t in tasks {
            let (lang, (st, v)) = t.await.unwrap();
            assert_eq!(st, 200, "{v}");
            assert!(v["lang"].as_str().unwrap().starts_with(lang), "{lang}: {v}");
        }
        rss.push(rss_mb());
        eprintln!("раунд {round}: {:?}, RSS {} МБ", t0.elapsed(), rss[round]);
    }
    assert_eq!(s.st.load(), (0, 0.0));
    // после двух раундов прогрева (аллокатор, буферы) память не растёт
    let warm = rss[0].max(rss[1]);
    assert!(rss[rounds - 1] <= warm + 40, "RSS растёт: {rss:?}");
}
