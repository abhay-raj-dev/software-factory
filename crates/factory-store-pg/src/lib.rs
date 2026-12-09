//! Postgres implementation of [`factory_core::RunStore`].
//!
//! Migrations live in `migrations/` and are applied with [`PgStore::migrate`]
//! when `FACTORY_MIGRATE_ON_START` is set. Query macros are checked offline
//! from the workspace `.sqlx` directory, so a normal build does not need a
//! database when `SQLX_OFFLINE=true`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod store;

use std::time::Duration;

use sqlx::postgres::PgPoolOptions;
pub use store::PgStore;

/// Failure while connecting or migrating.
///
/// The message never includes `DATABASE_URL`. That string can hold a password.
#[derive(Debug, thiserror::Error)]
pub enum PgStoreError {
    /// The pool could not be opened.
    #[error("could not connect to postgres: {message}")]
    Connect {
        /// Detail safe to log.
        message: String,
    },
    /// Embedded migrations failed.
    #[error("database migration failed: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
}

impl PgStore {
    /// Open a pool.
    ///
    /// The pool caps at 10 connections so one factory process cannot exhaust
    /// a small Postgres. Idle connections are closed after 10 minutes, and
    /// each session gets a statement timeout, a lock timeout, and an idle-in-
    /// transaction timeout. That is the application-side pool for the
    /// single-host deploy; a separate pooler is not required for v1.
    ///
    /// # Errors
    ///
    /// Returns [`PgStoreError::Connect`] when Postgres cannot be reached.
    /// The error text does not include the URL.
    pub async fn connect(database_url: &str) -> Result<Self, PgStoreError> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .acquire_timeout(Duration::from_secs(5))
            .idle_timeout(Duration::from_secs(10 * 60))
            .max_lifetime(Duration::from_secs(30 * 60))
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    sqlx::Executor::execute(
                        conn,
                        "set statement_timeout = '15s'; \
                         set lock_timeout = '5s'; \
                         set idle_in_transaction_session_timeout = '30s'",
                    )
                    .await?;
                    Ok(())
                })
            })
            .connect(database_url)
            .await
            .map_err(|error| PgStoreError::Connect {
                message: connect_message(&error),
            })?;
        Ok(Self::new(pool))
    }

    /// Apply the embedded migrations.
    ///
    /// # Errors
    ///
    /// Returns [`PgStoreError::Migrate`] when a migration fails.
    pub async fn migrate(&self) -> Result<(), PgStoreError> {
        sqlx::migrate!("./migrations").run(&self.pool).await?;
        Ok(())
    }
}

fn connect_message(error: &sqlx::Error) -> String {
    match error {
        sqlx::Error::Database(err) => err.message().to_owned(),
        sqlx::Error::Io(err) => err.to_string(),
        sqlx::Error::Tls(err) => err.to_string(),
        sqlx::Error::Protocol(message) => message.clone(),
        sqlx::Error::PoolTimedOut => "timed out waiting for a connection".to_owned(),
        sqlx::Error::PoolClosed => "connection pool is closed".to_owned(),
        _ => "connection failed".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn migration_keeps_secrets_and_later_tables_out() {
        let sql = format!(
            "{}\n{}",
            include_str!("../migrations/20261208120000_runs_and_webhook_deliveries.sql"),
            include_str!("../migrations/20261208143000_repo_context.sql")
        )
        .to_ascii_lowercase();
        assert!(sql.contains("create table runs"));
        assert!(sql.contains("create table webhook_deliveries"));
        assert!(sql.contains("delivery_id text primary key"));
        assert!(sql.contains("token_expires_at"));
        assert!(sql.contains("repo_context"));
        assert!(sql.contains("'failed'"));
        assert!(!sql.contains("access_token"));
        assert!(!sql.contains("private_key"));
        assert!(!sql.contains("api_token"));
        assert!(!sql.contains("create table run_events"));
        assert!(!sql.contains("create table run_jobs"));

        let credentials =
            include_str!("../migrations/20261208150000_run_credentials.sql").to_ascii_lowercase();
        assert!(credentials.contains("credential_source"));
        assert!(credentials.contains("failure_comment"));
        assert!(credentials.contains("'failed'"));
        assert!(!credentials.contains("api_key"));
        assert!(!credentials.contains("private_key"));
        assert!(!credentials.contains("create table run_events"));
        assert!(!credentials.contains("create table run_jobs"));

        let dropped =
            include_str!("../migrations/20261209120000_drop_unused_demo_credentials_reason.sql")
                .to_ascii_lowercase();
        assert!(dropped.contains("missing_credentials"));
        assert!(!dropped.contains("api_key"));
        assert!(!dropped.contains("private_key"));
        assert!(!dropped.contains("create table run_events"));
        assert!(!dropped.contains("create table run_jobs"));
    }
}
