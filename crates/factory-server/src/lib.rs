//! HTTP API for the factory core.
//!
//! `GET /health` is unauthenticated. `POST /v1/runs` and `GET /v1/runs/{id}`
//! require a bearer token when `FACTORY_API_TOKEN` is set, and accept any
//! caller when it is empty so local development needs no secret.
//!
//! The process stores runs in memory. Nothing in this crate executes tools.

#![forbid(unsafe_code)]

mod error;
mod routes;

use std::sync::Arc;

use axum::Router;
use factory_core::{DisabledSandbox, FactoryConfig, Orchestrator, StubLlm};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::trace::TraceLayer;

pub use routes::ServerConfig;

/// Largest JSON body accepted by `POST /v1/runs`.
const MAX_BODY_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
struct AppState {
    orchestrator: Arc<Orchestrator<StubLlm, DisabledSandbox>>,
    api_token: Option<Arc<str>>,
}

/// Build the router used by the binary and the HTTP tests.
///
/// `config.bind` is ignored here; the binary binds the socket.
pub fn build_app(config: &ServerConfig) -> Router {
    let factory = FactoryConfig::new(&config.trigger_label);
    let state = AppState {
        orchestrator: Arc::new(Orchestrator::new(StubLlm::new(), DisabledSandbox, factory)),
        api_token: config
            .api_token
            .as_deref()
            .filter(|token| !token.is_empty())
            .map(Arc::<str>::from),
    };

    routes::router()
        .layer(RequestBodyLimitLayer::new(MAX_BODY_BYTES))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
