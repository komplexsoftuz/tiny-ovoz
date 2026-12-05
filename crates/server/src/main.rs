//! tiny-ovoz: HTTP-сервис. Настройки — переменные окружения (см. README).

use tiny_ovoz_server::{AppState, Settings, router, spawn_background};
use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<()> {
    // до первого потока: арены создают потоки, уже созданные mallopt не тронет (замер — docs/stage-2.md)
    tiny_ovoz_server::limit_malloc_arenas();
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(run())
}

async fn run() -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    if std::env::var("LOG_FORMAT").is_ok_and(|v| v == "json") {
        tracing_subscriber::fmt().with_env_filter(filter).json().with_current_span(true).init();
    } else {
        use std::io::IsTerminal;
        tracing_subscriber::fmt().with_env_filter(filter).with_ansi(std::io::stdout().is_terminal()).init();
    }

    let settings = Settings::from_env()?;
    let addr = format!("{}:{}", settings.bind, settings.port);
    tracing::info!(
        workers = settings.workers,
        threads_per_job = settings.threads_per_job,
        models_dir = %settings.models_dir.display(),
        "starting"
    );
    let st = AppState::new(settings);

    // модели грузятся в фоне: /healthz отвечает сразу, /readyz — когда загружены
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        let t = std::time::Instant::now();
        match st2.load_engine() {
            Ok(()) => tracing::info!(ms = t.elapsed().as_millis() as u64, "models loaded"),
            Err(e) => tracing::error!(error = %e, "models failed to load"),
        }
    });
    spawn_background(st.clone());

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(%addr, "listening");
    axum::serve(listener, router(st)).with_graceful_shutdown(shutdown()).await?;
    Ok(())
}

async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
    tracing::info!("shutting down");
}
