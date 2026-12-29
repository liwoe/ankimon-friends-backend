use std::net::SocketAddr;
use std::time::Duration;

use ankimon_friends_backend::{
    build_router, cleanup, logic::DEFAULT_LUCKY_CHANCE_BPS, rate_limit::RateLimiter,
    stealth::PowStore, AppState,
};
use sqlx::postgres::PgPoolOptions;
use tokio::sync::watch;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into()))
        .init();

    let database_url = std::env::var("DATABASE_URL")?;
    let token_pepper = std::env::var("TOKEN_PEPPER")?;
    let bind_addr = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".into());

    let trusted_ip_header = std::env::var("TRUSTED_IP_HEADER")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let pow_difficulty_bits: u8 = std::env::var("POW_DIFFICULTY_BITS")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(18);
    let required_client_header = std::env::var("ANKIMON_CLIENT_HEADER")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let db = PgPoolOptions::new()
        .max_connections(20)
        .acquire_timeout(Duration::from_secs(5))
        .idle_timeout(Duration::from_secs(300))
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::query("SET statement_timeout = '5s'")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(&database_url)
        .await?;

    sqlx::migrate!("./migrations").run(&db).await?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let maintenance_handle = tokio::spawn(cleanup::run_maintenance_loop(db.clone(), shutdown_rx));

    let state = AppState {
        db: db.clone(),
        token_pepper,
        // Per authenticated user: 60 req / min
        user_rate_limiter: RateLimiter::new(60, Duration::from_secs(60), 50_000),
        // Per authenticated user for profile updates: 15 updates / 10 min
        profile_rate_limiter: RateLimiter::new(15, Duration::from_secs(600), 50_000),
        // Per IP (before auth/DB): 120 req / min (allows shared NATs/dorms while blocking token floods)
        ip_rate_limiter: RateLimiter::new(120, Duration::from_secs(60), 50_000),
        // Per IP for account registration: 5 registrations / hour
        register_ip_rate_limiter: RateLimiter::new(5, Duration::from_secs(3600), 50_000),
        trusted_ip_header,
        pow_difficulty_bits,
        pow_store: PowStore::new(50_000),
        required_client_header,
        lucky_chance_bps: DEFAULT_LUCKY_CHANCE_BPS,
    };

    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    tracing::info!("listening on {bind_addr}");

    axum::serve(
        listener,
        build_router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    let _ = shutdown_tx.send(true);
    let _ = maintenance_handle.await;
    db.close().await;
    tracing::info!("shutdown complete");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutdown signal received, draining in-flight requests");
}
