//! `factory-server` binary.
//!
//! Loads an optional `.env` and `.env.llm` from the working directory, then
//! serves the router from [`factory_server::build_app`] until SIGINT or SIGTERM.
//!
//! `.env.llm` is only for language-model keys. The GitHub App reads `.env`
//! and must not see those keys, so this process loads `.env.llm` and nothing
//! else in the repository does.

use std::io::ErrorKind;

use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("factory-server: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    // Keys are loaded first and are not overridden by the shared `.env`.
    // A variable already in the process environment is left alone.
    let llm_env = dotenvy::from_filename(".env.llm");
    let dotenv_result = dotenvy::dotenv();
    init_tracing();
    log_dotenv(".env.llm", llm_env);
    log_dotenv(".env", dotenv_result);

    let config = factory_server::ServerConfig::from_env()?;
    tracing::info!(
        bind = %config.bind,
        trigger_label = %config.trigger_label,
        authenticated = config.api_token.is_some(),
        store = store_name(config.store),
        migrate_on_start = config.migrate_on_start,
        sandbox = "disabled",
        llm = llm_name(&config),
        "factory-server starting"
    );
    if config.api_token.is_none() {
        tracing::warn!("FACTORY_API_TOKEN is unset; /v1/runs is unauthenticated");
    }

    let app = match config.store {
        factory_server::StoreMode::Memory => {
            tracing::warn!("FACTORY_STORE=memory; runs are discarded when the process exits");
            factory_server::build_app(&config)
        }
        factory_server::StoreMode::Postgres => {
            let url = config
                .database_url
                .as_deref()
                .ok_or("DATABASE_URL is required when FACTORY_STORE=postgres")?;
            let store = factory_store_pg::PgStore::connect(url).await?;
            if config.migrate_on_start {
                store.migrate().await?;
                tracing::info!("postgres migrations are current");
            } else {
                tracing::warn!(
                    "FACTORY_MIGRATE_ON_START is off; the database must already be migrated"
                );
            }
            factory_server::build_app_with_store(&config, store)
        }
    };
    let listener = TcpListener::bind(&config.bind).await?;
    tracing::info!(addr = %listener.local_addr()?, "factory-server listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

fn llm_name(config: &factory_server::ServerConfig) -> &'static str {
    config
        .llm
        .as_ref()
        .map(|settings| settings.kind.as_str())
        .unwrap_or("stub")
}

fn store_name(store: factory_server::StoreMode) -> &'static str {
    match store {
        factory_server::StoreMode::Memory => "memory",
        factory_server::StoreMode::Postgres => "postgres",
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .init();
}

fn log_dotenv(name: &str, result: Result<std::path::PathBuf, dotenvy::Error>) {
    match result {
        Ok(path) => tracing::debug!(path = %path.display(), file = name, "loaded env file"),
        Err(error) if dotenv_not_found(&error) => {}
        Err(error) => tracing::warn!(%error, file = name, "could not load env file"),
    }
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
