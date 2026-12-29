pub mod auth;
pub mod cleanup;
pub mod error;
pub mod logic;
pub mod rate_limit;
pub mod routes;
pub mod stealth;

use std::time::Duration;

use axum::{
    http::StatusCode,
    middleware,
    routing::{delete, get, patch, post},
    Router,
};
use sqlx::PgPool;
use tower_http::{limit::RequestBodyLimitLayer, timeout::TimeoutLayer, trace::TraceLayer};

use crate::{rate_limit::RateLimiter, stealth::PowStore};

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub token_pepper: String,
    pub user_rate_limiter: RateLimiter,
    pub profile_rate_limiter: RateLimiter,
    pub ip_rate_limiter: RateLimiter,
    pub register_ip_rate_limiter: RateLimiter,
    /// Optional header set by a trusted reverse proxy/tunnel (e.g. "CF-Connecting-IP" or "X-Real-IP").
    pub trusted_ip_header: Option<String>,
    /// Leading zero bits required for registration PoW (0 disables PoW in local dev/tests).
    pub pow_difficulty_bits: u8,
    pub pow_store: PowStore,
    /// Optional shared value required in `X-Ankimon-Client` header; mismatch returns bare 404.
    pub required_client_header: Option<String>,
    /// Basis points (0..=10_000) for Lucky-Friend trigger on first daily exchange between Hyper Friends.
    pub lucky_chance_bps: u16,
}

pub fn build_router(state: AppState) -> Router {
    let register_route = Router::new()
        .route("/v1/auth/register", post(routes::register))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit::register_ip_rate_limit,
        ));

    let v1_routes = Router::new()
        .merge(register_route)
        .route("/v1/auth/challenge", get(routes::get_pow_challenge))
        .route("/v1/profile", patch(routes::update_profile))
        .route("/v1/social/state", get(routes::get_social_state))
        .route("/v1/friends/invite", post(routes::create_invite))
        .route("/v1/friends/redeem", post(routes::redeem_invite))
        .route("/v1/friends/{friend_id}", delete(routes::remove_friend))
        .route("/v1/gifts/send", post(routes::send_gift))
        .route("/v1/gifts/claim", post(routes::claim_all_gifts))
        .route("/v1/hyper/claim", post(routes::claim_hyper_rewards))
        .route("/v1/lucky/claim", post(routes::claim_lucky_rewards))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit::global_ip_rate_limit,
        ))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            stealth::require_client_header,
        ));

    Router::new()
        .route("/health", get(routes::health))
        .merge(v1_routes)
        .fallback(stealth::not_found_stealth)
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(10),
        ))
        .layer(RequestBodyLimitLayer::new(16 * 1024)) // 16 KB max request body
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
