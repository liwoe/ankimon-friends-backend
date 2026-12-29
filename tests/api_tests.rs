use std::time::Duration;

use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use ankimon_friends_backend::{
    build_router, cleanup,
    logic::{canonical_pair, DEFAULT_LUCKY_CHANCE_BPS},
    rate_limit::RateLimiter,
    stealth::{has_leading_zero_bits, PowStore},
    AppState,
};

fn test_app(db: PgPool) -> axum::Router {
    test_app_custom(db, 200, 200, 200, 200, DEFAULT_LUCKY_CHANCE_BPS)
}

fn test_app_with_limits(
    db: PgPool,
    user_limit: u32,
    ip_limit: u32,
    register_limit: u32,
) -> axum::Router {
    test_app_custom(
        db,
        user_limit,
        200,
        ip_limit,
        register_limit,
        DEFAULT_LUCKY_CHANCE_BPS,
    )
}

fn test_app_custom(
    db: PgPool,
    user_limit: u32,
    profile_limit: u32,
    ip_limit: u32,
    register_limit: u32,
    lucky_chance_bps: u16,
) -> axum::Router {
    build_router(AppState {
        db,
        token_pepper: "test-pepper-secret".into(),
        user_rate_limiter: RateLimiter::new(user_limit, Duration::from_secs(60), 10_000),
        profile_rate_limiter: RateLimiter::new(profile_limit, Duration::from_secs(600), 10_000),
        ip_rate_limiter: RateLimiter::new(ip_limit, Duration::from_secs(60), 10_000),
        register_ip_rate_limiter: RateLimiter::new(
            register_limit,
            Duration::from_secs(3600),
            10_000,
        ),
        trusted_ip_header: Some("X-Test-IP".into()),
        pow_difficulty_bits: 0, // disabled for general flow tests; tested explicitly below
        pow_store: PowStore::new(10_000),
        required_client_header: None,
        lucky_chance_bps,
    })
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    if_none_match: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    send_json_from_ip(
        app,
        method,
        uri,
        token,
        if_none_match,
        body,
        "198.51.100.10",
    )
    .await
}

async fn send_json_from_ip(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    if_none_match: Option<&str>,
    body: Option<Value>,
    ip: &str,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("X-Test-IP", ip);

    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    if let Some(etag) = if_none_match {
        req = req.header(header::IF_NONE_MATCH, etag);
    }
    let body = if let Some(b) = body {
        req = req.header(header::CONTENT_TYPE, "application/json");
        Body::from(b.to_string())
    } else {
        Body::empty()
    };

    let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, headers, json)
}

async fn register_user(app: &axum::Router, name: &str) -> (String, String) {
    let (status, _, body) = send_json(
        app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(json!({ "display_name": name })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    (
        body["user_id"].as_str().unwrap().to_string(),
        body["bearer_token"].as_str().unwrap().to_string(),
    )
}

async fn befriend(app: &axum::Router, tok_a: &str, tok_b: &str) {
    let (s_inv, _, inv_body) = send_json(
        app,
        Method::POST,
        "/v1/friends/invite",
        Some(tok_a),
        None,
        None,
    )
    .await;
    assert_eq!(s_inv, StatusCode::CREATED);
    let code = inv_body["invite_code"].as_str().unwrap().to_string();

    let (s_ok, _, _) = send_json(
        app,
        Method::POST,
        "/v1/friends/redeem",
        Some(tok_b),
        None,
        Some(json!({ "invite_code": code })),
    )
    .await;
    assert_eq!(s_ok, StatusCode::NO_CONTENT);
}

#[sqlx::test(migrations = "./migrations")]
async fn auth_and_ip_rate_limiting_protect_unauthenticated_endpoints(db: PgPool) {
    let app = test_app_with_limits(db, 100, 100, 2);

    let (s1, _, _) = send_json(&app, Method::GET, "/v1/social/state", None, None, None).await;
    assert_eq!(s1, StatusCode::UNAUTHORIZED);

    let (s2, _, _) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&"0".repeat(64)),
        None,
        None,
    )
    .await;
    assert_eq!(s2, StatusCode::UNAUTHORIZED);

    // Register limit = 2 per IP
    let (r1, _, _) = send_json_from_ip(
        &app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(json!({ "display_name": "User1" })),
        "203.0.113.5",
    )
    .await;
    let (r2, _, _) = send_json_from_ip(
        &app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(json!({ "display_name": "User2" })),
        "203.0.113.5",
    )
    .await;
    let (r3, _, _) = send_json_from_ip(
        &app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(json!({ "display_name": "User3" })),
        "203.0.113.5",
    )
    .await;
    assert_eq!(r1, StatusCode::CREATED);
    assert_eq!(r2, StatusCode::CREATED);
    assert_eq!(r3, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrations = "./migrations")]
async fn invite_friend_gift_etag_and_claim_flow(db: PgPool) {
    let app = test_app(db);
    let (alice_id, alice_tok) = register_user(&app, "Alice").await;
    let (bob_id, bob_tok) = register_user(&app, "Bob").await;

    // 1. ETag returns 304 when unchanged
    let (s, h, _) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&bob_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let bob_etag = h.get(header::ETAG).unwrap().to_str().unwrap().to_string();

    let (s304, _, _) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&bob_tok),
        Some(&bob_etag),
        None,
    )
    .await;
    assert_eq!(s304, StatusCode::NOT_MODIFIED);

    // 2. Non-friend cannot send gift
    let (s_forbid, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&alice_tok),
        None,
        Some(json!({ "recipient_id": bob_id })),
    )
    .await;
    assert_eq!(s_forbid, StatusCode::FORBIDDEN);

    // 3. Invite creation, self-redeem rejected, Bob redeems, double-redeem rejected
    let (s_inv, _, inv_body) = send_json(
        &app,
        Method::POST,
        "/v1/friends/invite",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_inv, StatusCode::CREATED);
    let code = inv_body["invite_code"].as_str().unwrap().to_string();

    let (s_self, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/friends/redeem",
        Some(&alice_tok),
        None,
        Some(json!({ "invite_code": code })),
    )
    .await;
    assert_eq!(s_self, StatusCode::BAD_REQUEST);

    let (s_ok, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/friends/redeem",
        Some(&bob_tok),
        None,
        Some(json!({ "invite_code": code })),
    )
    .await;
    assert_eq!(s_ok, StatusCode::NO_CONTENT);

    let (s_dup, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/friends/redeem",
        Some(&bob_tok),
        None,
        Some(json!({ "invite_code": code })),
    )
    .await;
    assert_eq!(s_dup, StatusCode::CONFLICT);

    // Trying to redeem a brand-new invite from an existing friend returns 409 without consuming it
    let (_, _, inv2) = send_json(
        &app,
        Method::POST,
        "/v1/friends/invite",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    let code2 = inv2["invite_code"].as_str().unwrap().to_string();
    let (s_already, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/friends/redeem",
        Some(&bob_tok),
        None,
        Some(json!({ "invite_code": code2 })),
    )
    .await;
    assert_eq!(s_already, StatusCode::CONFLICT);
    // A third user can still redeem code2 because it was not consumed
    let (_, charlie_tok) = register_user(&app, "Charlie").await;
    let (s_charlie, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/friends/redeem",
        Some(&charlie_tok),
        None,
        Some(json!({ "invite_code": code2 })),
    )
    .await;
    assert_eq!(s_charlie, StatusCode::NO_CONTENT);

    // 4. Alice sends gift -> gift_sent_today is true for Bob, false for Charlie
    let (s_g1, _, g1_body) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&alice_tok),
        None,
        Some(json!({ "recipient_id": bob_id })),
    )
    .await;
    assert_eq!(s_g1, StatusCode::CREATED);
    assert_eq!(g1_body["gifts_sent_today"], 1);
    assert_eq!(g1_body["daily_gift_send_cap"], 5);

    let (_, alice_h, alice_state_before) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    let bob_summary = alice_state_before["friends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["user_id"] == bob_id)
        .unwrap();
    assert_eq!(bob_summary["gift_sent_today"], true);
    let charlie_summary = alice_state_before["friends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["display_name"] == "Charlie")
        .unwrap();
    assert_eq!(charlie_summary["gift_sent_today"], false);

    let alice_etag_before_claim = alice_h
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let (s_g2, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&alice_tok),
        None,
        Some(json!({ "recipient_id": bob_id })),
    )
    .await;
    assert_eq!(s_g2, StatusCode::CONFLICT);

    let (s_claim, _, claim_body) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/claim",
        Some(&bob_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_claim, StatusCode::OK);
    assert_eq!(claim_body["claimed"].as_array().unwrap().len(), 1);
    let c0 = &claim_body["claimed"][0];
    assert_eq!(c0["sender_id"], alice_id);
    assert_eq!(c0["new_streak"], 1);
    assert_eq!(c0["friendship_days"], 1);
    assert_eq!(c0["friendship_tier"], "good");
    assert_eq!(c0["streak_broken"], false);
    // Server-side reward payload must include a basic item or Pokédollars
    let has_item =
        c0["reward"]["item"].is_string() && c0["reward"]["quantity"].as_u64().unwrap_or(0) > 0;
    let has_cash = c0["reward"]["cash"].as_u64().unwrap_or(0) > 0;
    assert!(has_item || has_cash, "expected server-side reward: {c0}");

    // 5. Alice's ETag was invalidated by Bob claiming, so she immediately sees friendship_days = 1
    let (s_alice, _, alice_state) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&alice_tok),
        Some(&alice_etag_before_claim),
        None,
    )
    .await;
    assert_eq!(s_alice, StatusCode::OK);
    let bob_after = alice_state["friends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["user_id"] == bob_id)
        .unwrap();
    assert_eq!(bob_after["friendship_days"], 1);
    assert_eq!(bob_after["friendship_tier"], "good");
}

#[sqlx::test(migrations = "./migrations")]
async fn enforces_daily_five_gift_send_cap_and_allows_unlimited_claims(db: PgPool) {
    let app = test_app(db);
    let (sender_id, sender_tok) = register_user(&app, "Sender").await;

    let mut friends = Vec::new();
    for i in 0..6 {
        let (fid, ftok) = register_user(&app, &format!("Friend{i}")).await;
        befriend(&app, &sender_tok, &ftok).await;
        friends.push((fid, ftok));
    }

    // First 5 sends succeed, 6th is rejected
    for (i, (fid, _)) in friends.iter().enumerate() {
        let (status, _, _) = send_json(
            &app,
            Method::POST,
            "/v1/gifts/send",
            Some(&sender_tok),
            None,
            Some(json!({ "recipient_id": fid })),
        )
        .await;
        if i < 5 {
            assert_eq!(status, StatusCode::CREATED);
        } else {
            assert_eq!(status, StatusCode::CONFLICT);
        }
    }

    // All 6 friends send a gift to Sender -> Sender claims all 6 at once (no claim cap)
    for (_, ftok) in &friends {
        let (status, _, _) = send_json(
            &app,
            Method::POST,
            "/v1/gifts/send",
            Some(ftok),
            None,
            Some(json!({ "recipient_id": sender_id })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let (s_claim, _, claim_body) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/claim",
        Some(&sender_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_claim, StatusCode::OK);
    assert_eq!(claim_body["claimed"].as_array().unwrap().len(), 6);
}

#[sqlx::test(migrations = "./migrations")]
async fn cumulative_tiers_never_reset_flames_reset_on_gap_and_claimed_gifts_never_grant_free_day(
    db: PgPool,
) {
    let app = test_app(db.clone());
    let (alice_id, alice_tok) = register_user(&app, "Alice").await;
    let (bob_id, bob_tok) = register_user(&app, "Bob").await;
    befriend(&app, &alice_tok, &bob_tok).await;

    let a_uuid = Uuid::parse_str(&alice_id).unwrap();
    let b_uuid = Uuid::parse_str(&bob_id).unwrap();
    let (u_a, u_b) = canonical_pair(a_uuid, b_uuid);

    // Seed a 6-day friendship with a 6-day flame whose last exchange was 10 days ago:
    // cumulative friendship_days must stay 6, while live flame_days expires to 0!
    sqlx::query(
        "UPDATE friendships
         SET streak_days = 6, flame_days = 6, last_exchange_utc_day = (CURRENT_DATE - 10)
         WHERE user_a_id = $1 AND user_b_id = $2",
    )
    .bind(u_a)
    .bind(u_b)
    .execute(&db)
    .await
    .unwrap();

    let (_, _, state_before) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(state_before["friends"][0]["friendship_days"], 6);
    assert_eq!(state_before["friends"][0]["friendship_tier"], "good");
    assert_eq!(state_before["friends"][0]["flame_days"], 0);
    assert_eq!(state_before["friends"][0]["flame_at_risk"], false);

    // Also seed an ALREADY-CLAIMED gift from Alice to Bob from yesterday (reciprocated_at IS NULL).
    // Regression test for the free streak-day bug: Bob sending today must NOT match that claimed gift!
    sqlx::query(
        "INSERT INTO daily_gifts (gift_id, sender_id, recipient_id, utc_day, reward_payload, claimed_at, created_at)
         VALUES ($1, $2, $3, (CURRENT_DATE - 1), '{}'::jsonb, NOW() - INTERVAL '20 hours', NOW() - INTERVAL '21 hours')",
    )
    .bind(Uuid::new_v4())
    .bind(a_uuid)
    .bind(b_uuid)
    .execute(&db)
    .await
    .unwrap();

    // Bob sends a gift today -> must NOT advance friendship_days yet because Alice's yesterday gift was already claimed
    let (s_send, _, send_body) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&bob_tok),
        None,
        Some(json!({ "recipient_id": alice_id })),
    )
    .await;
    assert_eq!(s_send, StatusCode::CREATED);
    assert_eq!(send_body["friendship_days"], 6);
    assert_eq!(send_body["friendship_tier"], "good");
    assert_eq!(send_body["flame_days"], 0);

    // When Alice claims Bob's gift, cumulative days advance 6 -> 7 (Great Friend!) and flame restarts at 1
    let (s_claim, _, claim_body) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/claim",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_claim, StatusCode::OK);
    assert_eq!(claim_body["claimed"][0]["friendship_days"], 7);
    assert_eq!(claim_body["claimed"][0]["friendship_tier"], "great");
    assert_eq!(claim_body["claimed"][0]["flame_days"], 1);
    assert_eq!(claim_body["claimed"][0]["streak_broken"], false);

    // Move last_exchange_utc_day to yesterday -> flame is still alive (1) and flagged at risk!
    sqlx::query(
        "UPDATE friendships
         SET last_exchange_utc_day = (CURRENT_DATE - 1)
         WHERE user_a_id = $1 AND user_b_id = $2",
    )
    .bind(u_a)
    .bind(u_b)
    .execute(&db)
    .await
    .unwrap();

    let (_, _, state_at_risk) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(state_at_risk["friends"][0]["flame_days"], 1);
    assert_eq!(state_at_risk["friends"][0]["flame_at_risk"], true);

    // Alice sends and Bob claims on this consecutive day -> flame grows 1 -> 2 and is safe today
    let (s_send2, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&alice_tok),
        None,
        Some(json!({ "recipient_id": bob_id })),
    )
    .await;
    assert_eq!(s_send2, StatusCode::CREATED);

    let (_, _, claim2) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/claim",
        Some(&bob_tok),
        None,
        None,
    )
    .await;
    assert_eq!(claim2["claimed"][0]["friendship_days"], 8);
    assert_eq!(claim2["claimed"][0]["flame_days"], 2);

    let (_, _, state_safe) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(state_safe["friends"][0]["flame_days"], 2);
    assert_eq!(state_safe["friends"][0]["flame_at_risk"], false);
}

#[sqlx::test(migrations = "./migrations")]
async fn hyper_and_lucky_rewards_claim_cleanup_and_unfriend_cascade(db: PgPool) {
    // 100% Lucky trigger rate for deterministic integration testing
    let app = test_app_custom(db.clone(), 200, 200, 200, 200, 10_000);
    let (alice_id, alice_tok) = register_user(&app, "Alice").await;
    let (bob_id, bob_tok) = register_user(&app, "Bob").await;
    befriend(&app, &alice_tok, &bob_tok).await;

    let a_uuid = Uuid::parse_str(&alice_id).unwrap();
    let b_uuid = Uuid::parse_str(&bob_id).unwrap();
    let (u_a, u_b) = canonical_pair(a_uuid, b_uuid);

    // Seed friendship at 99 days from 2 days ago
    sqlx::query(
        "UPDATE friendships
         SET streak_days = 99, last_exchange_utc_day = (CURRENT_DATE - 2)
         WHERE user_a_id = $1 AND user_b_id = $2",
    )
    .bind(u_a)
    .bind(u_b)
    .execute(&db)
    .await
    .unwrap();

    // Alice sends, Bob claims -> hits 100 days -> Hyper Friend unlocked for both!
    let (s_send, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&alice_tok),
        None,
        Some(json!({ "recipient_id": bob_id })),
    )
    .await;
    assert_eq!(s_send, StatusCode::CREATED);

    let (_, _, claim_body) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/claim",
        Some(&bob_tok),
        None,
        None,
    )
    .await;
    assert_eq!(claim_body["claimed"][0]["friendship_days"], 100);
    assert_eq!(claim_body["claimed"][0]["friendship_tier"], "hyper");
    assert_eq!(claim_body["claimed"][0]["hyper_unlocked"], true);
    assert_eq!(claim_body["claimed"][0]["lucky_unlocked"], false);

    // Simulate next day: move last_exchange_utc_day back to yesterday and exchange again -> triggers Lucky Friends!
    sqlx::query(
        "UPDATE friendships
         SET last_exchange_utc_day = (CURRENT_DATE - 1)
         WHERE user_a_id = $1 AND user_b_id = $2",
    )
    .bind(u_a)
    .bind(u_b)
    .execute(&db)
    .await
    .unwrap();

    let (s_send2, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&bob_tok),
        None,
        Some(json!({ "recipient_id": alice_id })),
    )
    .await;
    assert_eq!(s_send2, StatusCode::CREATED);

    let (_, _, claim_lucky_trigger) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/claim",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(claim_lucky_trigger["claimed"][0]["friendship_days"], 101);
    assert_eq!(claim_lucky_trigger["claimed"][0]["flame_days"], 2);
    assert_eq!(claim_lucky_trigger["claimed"][0]["lucky_unlocked"], true);

    // Social state reflects Lucky Friends + 1 unclaimed Hyper + 1 unclaimed Lucky reward
    let (_, _, alice_state) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(alice_state["friends"][0]["is_lucky_friend"], true);
    assert_eq!(alice_state["unclaimed_hyper_rewards"], 1);
    assert_eq!(alice_state["unclaimed_lucky_rewards"], 1);

    // Both Alice and Bob claim their Hyper + Lucky rewards (including lucky_trade flag & random cash ranges)
    for tok in [&alice_tok, &bob_tok] {
        let (s_h1, _, h1) =
            send_json(&app, Method::POST, "/v1/hyper/claim", Some(tok), None, None).await;
        assert_eq!(s_h1, StatusCode::OK);
        assert_eq!(h1["rewards"].as_array().unwrap().len(), 1);
        assert_eq!(h1["rewards"][0]["tier"], "hyper_friend");
        let hyper_cash = h1["rewards"][0]["cash"].as_u64().unwrap();
        assert!(
            (200..=350).contains(&hyper_cash),
            "hyper cash out of range: {h1}"
        );

        let (s_l1, _, l1) =
            send_json(&app, Method::POST, "/v1/lucky/claim", Some(tok), None, None).await;
        assert_eq!(s_l1, StatusCode::OK);
        assert_eq!(l1["rewards"].as_array().unwrap().len(), 1);
        assert_eq!(l1["rewards"][0]["reward"]["type"], "lucky_charm");
        assert_eq!(l1["rewards"][0]["reward"]["lucky_trade"], true);
        assert_eq!(l1["rewards"][0]["reward"]["iv_floor"], 12);
        let lucky_cash = l1["rewards"][0]["reward"]["cash"].as_u64().unwrap();
        assert!(
            (50..=100).contains(&lucky_cash),
            "lucky cash out of range: {l1}"
        );

        // Second claim returns empty
        let (_, _, h2) =
            send_json(&app, Method::POST, "/v1/hyper/claim", Some(tok), None, None).await;
        assert_eq!(h2["rewards"].as_array().unwrap().len(), 0);
        let (_, _, l2) =
            send_json(&app, Method::POST, "/v1/lucky/claim", Some(tok), None, None).await;
        assert_eq!(l2["rewards"].as_array().unwrap().len(), 0);
    }

    // Once both claim Lucky rewards, is_lucky_friend clears so they can trigger again on a future day
    let (_, _, alice_after_lucky) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(alice_after_lucky["friends"][0]["is_lucky_friend"], false);

    // Age claimed reward rows >30 days and verify batched cleanup removes them
    sqlx::query("UPDATE hyper_friend_rewards SET claimed_at = NOW() - INTERVAL '31 days'")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE lucky_friend_rewards SET claimed_at = NOW() - INTERVAL '31 days'")
        .execute(&db)
        .await
        .unwrap();

    let stats = cleanup::prune_old_records(&db).await.unwrap();
    assert_eq!(stats.hyper_rewards_deleted, 2);
    assert_eq!(stats.lucky_rewards_deleted, 2);

    // Unfriend check: daily_gifts survive unfriending, while friendship-scoped hyper_friend_rewards cascade-delete
    let (carol_id, carol_tok) = register_user(&app, "Carol").await;
    let (dave_id, dave_tok) = register_user(&app, "Dave").await;
    befriend(&app, &carol_tok, &dave_tok).await;
    let c_uuid = Uuid::parse_str(&carol_id).unwrap();
    let d_uuid = Uuid::parse_str(&dave_id).unwrap();
    let (u_c, u_d) = canonical_pair(c_uuid, d_uuid);
    sqlx::query(
        "INSERT INTO hyper_friend_rewards (user_a_id, user_b_id, recipient_id, reward_payload)
         VALUES ($1, $2, $3, '{\"tier\":\"hyper_friend\"}'::jsonb)",
    )
    .bind(u_c)
    .bind(u_d)
    .bind(c_uuid)
    .execute(&db)
    .await
    .unwrap();

    let (s_g, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&carol_tok),
        None,
        Some(json!({ "recipient_id": dave_id })),
    )
    .await;
    assert_eq!(s_g, StatusCode::CREATED);

    let (s_del, _, _) = send_json(
        &app,
        Method::DELETE,
        &format!("/v1/friends/{dave_id}"),
        Some(&carol_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_del, StatusCode::NO_CONTENT);

    // hyper_friend_rewards cascade-deleted on unfriend
    let (_, _, carol_hyper) = send_json(
        &app,
        Method::POST,
        "/v1/hyper/claim",
        Some(&carol_tok),
        None,
        None,
    )
    .await;
    assert_eq!(carol_hyper["rewards"].as_array().unwrap().len(), 0);

    // daily_gifts still survive unfriending and Dave can claim Carol's gift
    let (s_dave_claim, _, dave_claim) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/claim",
        Some(&dave_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_dave_claim, StatusCode::OK);
    assert_eq!(dave_claim["claimed"].as_array().unwrap().len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn profile_update_edits_name_buddy_busts_friend_etag_and_rate_limits(db: PgPool) {
    // Allow 2 profile updates per 10-min window for testing
    let app = test_app_custom(db, 200, 2, 200, 200, DEFAULT_LUCKY_CHANCE_BPS);
    let (alice_id, alice_tok) = register_user(&app, "Alice").await;
    let (_, bob_tok) = register_user(&app, "Bob").await;
    befriend(&app, &alice_tok, &bob_tok).await;

    // Capture Bob's initial ETag
    let (_, bob_h1, _) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&bob_tok),
        None,
        None,
    )
    .await;
    let bob_etag = bob_h1
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // Update #1: Alice renames and sets trainer_sprite and buddy_pokemon (level + shiny)
    let (s1, _, prof1) = send_json(
        &app,
        Method::PATCH,
        "/v1/profile",
        Some(&alice_tok),
        None,
        Some(json!({
            "display_name": "ChampionAlice",
            "trainer_sprite": "red-gen3",
            "buddy_pokemon": {
                "species_id": 197,
                "name": "Umbreon",
                "shiny": true,
                "level": 64
            }
        })),
    )
    .await;
    assert_eq!(s1, StatusCode::OK);
    assert_eq!(prof1["display_name"], "ChampionAlice");
    assert_eq!(prof1["buddy_pokemon"]["name"], "Umbreon");
    assert_eq!(prof1["buddy_pokemon"]["level"], 64);

    // Bob's old ETag is invalidated and Bob sees Alice's updated name and buddy
    let (s_bob, _, bob_state) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&bob_tok),
        Some(&bob_etag),
        None,
    )
    .await;
    assert_eq!(s_bob, StatusCode::OK);
    let alice_in_bob = &bob_state["friends"][0];
    assert_eq!(alice_in_bob["user_id"], alice_id);
    assert_eq!(alice_in_bob["display_name"], "ChampionAlice");
    assert_eq!(alice_in_bob["trainer_sprite"], "red-gen3");
    assert_eq!(alice_in_bob["buddy_pokemon"]["shiny"], true);
    assert_eq!(alice_in_bob["buddy_pokemon"]["level"], 64);

    // Update #2 succeeds; Update #3 hits profile rate limit (429)
    let (s2, _, _) = send_json(
        &app,
        Method::PATCH,
        "/v1/profile",
        Some(&alice_tok),
        None,
        Some(json!({ "trainer_sprite": "leaf-gen3" })),
    )
    .await;
    assert_eq!(s2, StatusCode::OK);

    let (s3, _, _) = send_json(
        &app,
        Method::PATCH,
        "/v1/profile",
        Some(&alice_tok),
        None,
        Some(json!({ "trainer_sprite": "ethan" })),
    )
    .await;
    assert_eq!(s3, StatusCode::TOO_MANY_REQUESTS);

    // Account deletion is intentionally NOT exposed
    let (s_del, _, _) = send_json(
        &app,
        Method::DELETE,
        "/v1/profile",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_del, StatusCode::METHOD_NOT_ALLOWED);
}

fn solve_pow(challenge: &str, bits: u8) -> String {
    for n in 0u64.. {
        let nonce = n.to_string();
        let digest = Sha256::digest(format!("{challenge}:{nonce}").as_bytes());
        if has_leading_zero_bits(&digest, bits) {
            return nonce;
        }
    }
    unreachable!()
}

#[sqlx::test(migrations = "./migrations")]
async fn stealth_client_header_and_unknown_routes_return_bare_404(db: PgPool) {
    let app = build_router(AppState {
        db,
        token_pepper: "test-pepper-secret".into(),
        user_rate_limiter: RateLimiter::new(100, Duration::from_secs(60), 10_000),
        profile_rate_limiter: RateLimiter::new(100, Duration::from_secs(600), 10_000),
        ip_rate_limiter: RateLimiter::new(100, Duration::from_secs(60), 10_000),
        register_ip_rate_limiter: RateLimiter::new(100, Duration::from_secs(3600), 10_000),
        trusted_ip_header: Some("X-Test-IP".into()),
        pow_difficulty_bits: 0,
        pow_store: PowStore::new(10_000),
        required_client_header: Some("ankimon-secret-v1".into()),
        lucky_chance_bps: DEFAULT_LUCKY_CHANCE_BPS,
    });

    // Missing header on valid route -> silent 404 (not 401/403)
    let (s_missing, _, body_missing) =
        send_json(&app, Method::GET, "/v1/auth/challenge", None, None, None).await;
    assert_eq!(s_missing, StatusCode::NOT_FOUND);
    assert_eq!(body_missing, Value::Null);

    // Unknown root path -> silent 404
    let (s_root, _, _) = send_json(&app, Method::GET, "/", None, None, None).await;
    assert_eq!(s_root, StatusCode::NOT_FOUND);

    // Correct header -> 200 OK
    let req = Request::builder()
        .method(Method::GET)
        .uri("/v1/auth/challenge")
        .header("X-Test-IP", "198.51.100.10")
        .header("X-Ankimon-Client", "ankimon-secret-v1")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
async fn registration_enforces_proof_of_work_and_blocks_replay(db: PgPool) {
    let app = build_router(AppState {
        db,
        token_pepper: "test-pepper-secret".into(),
        user_rate_limiter: RateLimiter::new(100, Duration::from_secs(60), 10_000),
        profile_rate_limiter: RateLimiter::new(100, Duration::from_secs(600), 10_000),
        ip_rate_limiter: RateLimiter::new(100, Duration::from_secs(60), 10_000),
        register_ip_rate_limiter: RateLimiter::new(100, Duration::from_secs(3600), 10_000),
        trusted_ip_header: Some("X-Test-IP".into()),
        pow_difficulty_bits: 10,
        pow_store: PowStore::new(10_000),
        required_client_header: None,
        lucky_chance_bps: DEFAULT_LUCKY_CHANCE_BPS,
    });

    // Missing PoW rejected
    let (s_no_pow, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(json!({ "display_name": "BotUser" })),
    )
    .await;
    assert_eq!(s_no_pow, StatusCode::BAD_REQUEST);

    // Fetch challenge and solve it
    let (s_ch, _, ch_body) =
        send_json(&app, Method::GET, "/v1/auth/challenge", None, None, None).await;
    assert_eq!(s_ch, StatusCode::OK);
    let challenge = ch_body["challenge"].as_str().unwrap().to_string();
    let nonce = solve_pow(&challenge, 10);

    let payload = json!({
        "display_name": "RealTrainer",
        "pow_challenge": challenge,
        "pow_nonce": nonce,
    });

    // First registration with solved PoW succeeds
    let (s_ok, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(payload.clone()),
    )
    .await;
    assert_eq!(s_ok, StatusCode::CREATED);

    // Replaying the exact same solved PoW fails
    let (s_replay, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/auth/register",
        None,
        None,
        Some(payload),
    )
    .await;
    assert_eq!(s_replay, StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = "./migrations")]
async fn concurrent_invite_redeem_and_gift_claim_are_serialized(db: PgPool) {
    let app = test_app(db);
    let (_, alice_tok) = register_user(&app, "Alice").await;
    let (bob_id, bob_tok) = register_user(&app, "Bob").await;
    let (_, charlie_tok) = register_user(&app, "Charlie").await;

    let (_, _, inv_body) = send_json(
        &app,
        Method::POST,
        "/v1/friends/invite",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    let code = inv_body["invite_code"].as_str().unwrap().to_string();

    // Race Bob and Charlie redeeming the exact same invite simultaneously
    let ((s_bob, _, _), (s_charlie, _, _)) = tokio::join!(
        send_json(
            &app,
            Method::POST,
            "/v1/friends/redeem",
            Some(&bob_tok),
            None,
            Some(json!({ "invite_code": code })),
        ),
        send_json(
            &app,
            Method::POST,
            "/v1/friends/redeem",
            Some(&charlie_tok),
            None,
            Some(json!({ "invite_code": code })),
        ),
    );

    let mut statuses = [s_bob, s_charlie];
    statuses.sort_by_key(|s| s.as_u16());
    assert_eq!(statuses, [StatusCode::NO_CONTENT, StatusCode::CONFLICT]);

    // Ensure Alice and Bob are friends for the concurrent claim test
    if s_bob != StatusCode::NO_CONTENT {
        befriend(&app, &alice_tok, &bob_tok).await;
    }

    let (s_send, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/gifts/send",
        Some(&alice_tok),
        None,
        Some(json!({ "recipient_id": bob_id })),
    )
    .await;
    assert_eq!(s_send, StatusCode::CREATED);

    // Race two claim_all calls for Bob simultaneously -> gift must only be claimed once total
    let ((sc1, _, b1), (sc2, _, b2)) = tokio::join!(
        send_json(
            &app,
            Method::POST,
            "/v1/gifts/claim",
            Some(&bob_tok),
            None,
            None
        ),
        send_json(
            &app,
            Method::POST,
            "/v1/gifts/claim",
            Some(&bob_tok),
            None,
            None
        ),
    );
    assert_eq!(sc1, StatusCode::OK);
    assert_eq!(sc2, StatusCode::OK);
    let total_claimed =
        b1["claimed"].as_array().unwrap().len() + b2["claimed"].as_array().unwrap().len();
    assert_eq!(total_claimed, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn enforces_50_friend_cap_and_allows_adding_after_unfriend(db: PgPool) {
    let app = test_app(db.clone());
    let (alice_id, alice_tok) = register_user(&app, "Alice").await;
    let (_, extra_tok) = register_user(&app, "Friend51").await;
    let alice_uuid = Uuid::parse_str(&alice_id).unwrap();

    // Seed 50 existing friends directly in SQL to keep test execution fast
    let seeded_friend: Uuid = sqlx::query_scalar(
        "WITH inserted_users AS (
             INSERT INTO social_users (user_id, token_hash, display_name, tag_code)
             SELECT gen_random_uuid(),
                    decode(md5('seed-' || i::text), 'hex'),
                    'SeedFriend' || i::text,
                    lpad(i::text, 4, '0')
             FROM generate_series(1, 50) AS i
             RETURNING user_id
         ),
         inserted_links AS (
             INSERT INTO friendships (user_a_id, user_b_id)
             SELECT LEAST($1, user_id), GREATEST($1, user_id)
             FROM inserted_users
             RETURNING user_a_id, user_b_id
         )
         SELECT user_id FROM inserted_users LIMIT 1",
    )
    .bind(alice_uuid)
    .fetch_one(&db)
    .await
    .unwrap();

    // 51st friend rejected with 409
    let (_, _, inv) = send_json(
        &app,
        Method::POST,
        "/v1/friends/invite",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    let code = inv["invite_code"].as_str().unwrap().to_string();

    let (s_full, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/friends/redeem",
        Some(&extra_tok),
        None,
        Some(json!({ "invite_code": code })),
    )
    .await;
    assert_eq!(s_full, StatusCode::CONFLICT);

    // Unfriend one -> same invite now succeeds
    let (s_del, _, _) = send_json(
        &app,
        Method::DELETE,
        &format!("/v1/friends/{seeded_friend}"),
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(s_del, StatusCode::NO_CONTENT);

    let (s_ok, _, _) = send_json(
        &app,
        Method::POST,
        "/v1/friends/redeem",
        Some(&extra_tok),
        None,
        Some(json!({ "invite_code": code })),
    )
    .await;
    assert_eq!(s_ok, StatusCode::NO_CONTENT);
}

#[sqlx::test(migrations = "./migrations")]
async fn cleanup_expires_unclaimed_gifts_lucky_and_hyper_rewards(db: PgPool) {
    let app = test_app(db.clone());
    let (alice_id, alice_tok) = register_user(&app, "Alice").await;
    let (bob_id, bob_tok) = register_user(&app, "Bob").await;
    befriend(&app, &alice_tok, &bob_tok).await;

    let a_uuid = Uuid::parse_str(&alice_id).unwrap();
    let b_uuid = Uuid::parse_str(&bob_id).unwrap();
    let (u_a, u_b) = canonical_pair(a_uuid, b_uuid);

    // Seed an active Lucky Friend flag aged 31 days + unclaimed gift (31d),
    // unclaimed Lucky reward (31d), and two unclaimed Hyper rewards (60d fresh vs 91d expired).
    sqlx::query(
        "UPDATE friendships
         SET streak_days = 100,
             hyper_unlocked_at = NOW() - INTERVAL '91 days',
             lucky_unlocked_at = NOW() - INTERVAL '31 days'
         WHERE user_a_id = $1 AND user_b_id = $2",
    )
    .bind(u_a)
    .bind(u_b)
    .execute(&db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO daily_gifts (gift_id, sender_id, recipient_id, utc_day, reward_payload, created_at)
         VALUES ($1, $2, $3, (CURRENT_DATE - 31), '{\"cash\":50}'::jsonb, NOW() - INTERVAL '31 days')",
    )
    .bind(Uuid::new_v4())
    .bind(a_uuid)
    .bind(b_uuid)
    .execute(&db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO lucky_friend_rewards (reward_id, user_a_id, user_b_id, recipient_id, partner_id, reward_payload, created_at)
         VALUES ($1, $2, $3, $4, $5, '{\"type\":\"lucky_charm\",\"lucky_trade\":true}'::jsonb, NOW() - INTERVAL '31 days')",
    )
    .bind(Uuid::new_v4())
    .bind(u_a)
    .bind(u_b)
    .bind(a_uuid)
    .bind(b_uuid)
    .execute(&db)
    .await
    .unwrap();

    // Alice's Hyper reward is 91 days old (should expire); Bob's is 60 days old (should stay)
    sqlx::query(
        "INSERT INTO hyper_friend_rewards (user_a_id, user_b_id, recipient_id, reward_payload, created_at)
         VALUES ($1, $2, $3, '{\"tier\":\"hyper_friend\"}'::jsonb, NOW() - INTERVAL '91 days'),
                ($1, $2, $4, '{\"tier\":\"hyper_friend\"}'::jsonb, NOW() - INTERVAL '60 days')",
    )
    .bind(u_a)
    .bind(u_b)
    .bind(a_uuid)
    .bind(b_uuid)
    .execute(&db)
    .await
    .unwrap();

    let stats = cleanup::prune_old_records(&db).await.unwrap();
    assert_eq!(stats.gifts_deleted, 1);
    assert_eq!(stats.lucky_rewards_deleted, 1);
    assert_eq!(stats.hyper_rewards_deleted, 1);
    assert_eq!(stats.stale_lucky_flags_cleared, 1);

    // Bob's 60-day unclaimed Hyper reward is still claimable, while Alice's 91-day one expired
    let (_, _, alice_state) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&alice_tok),
        None,
        None,
    )
    .await;
    assert_eq!(alice_state["unclaimed_hyper_rewards"], 0);
    assert_eq!(alice_state["unclaimed_lucky_rewards"], 0);
    assert_eq!(alice_state["friends"][0]["is_lucky_friend"], false);

    let (_, _, bob_state) = send_json(
        &app,
        Method::GET,
        "/v1/social/state",
        Some(&bob_tok),
        None,
        None,
    )
    .await;
    assert_eq!(bob_state["unclaimed_gifts"].as_array().unwrap().len(), 0);
    assert_eq!(bob_state["unclaimed_hyper_rewards"], 1);
}
