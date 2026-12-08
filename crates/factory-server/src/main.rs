//! `factory-server` binary.
//!
//! Loads an optional `.env` from the working directory, then serves the
//! router from [`factory_server::build_app`] until SIGINT or SIGTERM.

use std::io::ErrorKind;

use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dotenv_result = dotenvy::dotenv();
    init_tracing();
    match dotenv_result {
        Ok(path) => tracing::debug!(path = %path.display(), "loaded .env"),
        Err(error) if dotenv_not_found(&error) => {}
        Err(error) => tracing::warn!(%error, "could not load .env"),
    }

    let config = factory_server::ServerConfig::from_env();
    tracing::info!(
        bind = %config.bind,
        trigger_label = %config.trigger_label,
        authenticated = config.api_token.is_some(),
        sandbox = "disabled",
        "factory-server starting"
    );
    if config.api_token.is_none() {
        tracing::warn!("FACTORY_API_TOKEN is unset; /v1/runs is unauthenticated");
    }

    let app = factory_server::build_app(&config);
    let listener = TcpListener::bind(&config.bind).await?;
    tracing::info!(addr = %listener.local_addr()?, "factory-server listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .init();
}

fn dotenv_not_found(error: &dotenvy::Error) -> bool {
    match error {
        dotenvy::Error::Io(io) => io.kind() == ErrorKind::NotFound,
        _ => false,
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("install ctrl-c handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install terminate handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutdown signal received");
}
