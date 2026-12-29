use std::collections::BTreeSet;

use axum::{
    extract::{Path, State},
    http::{
        header::{ETAG, IF_NONE_MATCH},
        HeaderMap, HeaderValue, StatusCode,
    },
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{
    auth::{generate_raw_token, hash_token, AuthUser},
    error::AppError,
    logic::{
        advance_flame_days, advance_friendship_days, canonical_pair, effective_flame_days,
        friendship_tier, generate_invite_code, generate_tag_code, hyper_friend_reward_payload,
        lucky_friend_reward_payload, roll_daily_gift_reward, should_trigger_lucky,
        validate_buddy_pokemon, validate_display_name, validate_invite_code,
        validate_trainer_sprite, BuddyPokemon, DAILY_GIFT_SEND_CAP, HYPER_FRIEND_DAYS,
        MAX_ACTIVE_INVITES, MAX_FRIENDS,
    },
    stealth, AppState,
};

/// Internal health endpoint (returns silent 404 if reached through a proxy/tunnel).
pub async fn health(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    if let Some(hdr) = state.trusted_ip_header.as_deref() {
        if headers.contains_key(hdr) {
            return Ok(stealth::not_found_stealth().await);
        }
    }
    sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.db)
        .await?;
    Ok((StatusCode::OK, Json(json!({ "status": "ok" }))).into_response())
}

#[derive(Serialize)]
pub struct ChallengeRes {
    pub challenge: String,
    pub difficulty_bits: u8,
    pub expires_at: i64,
}

pub async fn get_pow_challenge(State(state): State<AppState>) -> Json<ChallengeRes> {
    let (challenge, expires_at) =
        stealth::issue_challenge(&state.token_pepper, state.pow_difficulty_bits);
    Json(ChallengeRes {
        challenge,
        difficulty_bits: state.pow_difficulty_bits,
        expires_at,
    })
}

#[derive(Deserialize)]
pub struct RegisterReq {
    pub display_name: String,
    #[serde(default)]
    pub pow_challenge: String,
    #[serde(default)]
    pub pow_nonce: String,
}

#[derive(Serialize)]
pub struct RegisterRes {
    pub user_id: Uuid,
    pub display_name: String,
    pub tag_code: String,
    pub bearer_token: String,
}

pub async fn register(
    State(state): State<AppState>,
    Json(req): Json<RegisterReq>,
) -> Result<(StatusCode, Json<RegisterRes>), AppError> {
    let display_name = validate_display_name(&req.display_name).map_err(AppError::BadRequest)?;
    if state.pow_difficulty_bits > 0 {
        stealth::verify_and_consume_challenge(
            &state.pow_store,
            &state.token_pepper,
            state.pow_difficulty_bits,
            &req.pow_challenge,
            &req.pow_nonce,
        )
        .map_err(AppError::BadRequest)?;
    }
    let user_id = Uuid::new_v4();
    let raw_token = generate_raw_token();
    let token_hash = hash_token(&state.token_pepper, &raw_token);

    for _ in 0..5 {
        let tag_code = generate_tag_code();
        let res = sqlx::query(
            "INSERT INTO social_users (user_id, token_hash, display_name, tag_code)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(user_id)
        .bind(&token_hash)
        .bind(&display_name)
        .bind(&tag_code)
        .execute(&state.db)
        .await;

        match res {
            Ok(_) => {
                return Ok((
                    StatusCode::CREATED,
                    Json(RegisterRes {
                        user_id,
                        display_name,
                        tag_code,
                        bearer_token: raw_token,
                    }),
                ));
            }
            Err(sqlx::Error::Database(db_err)) if db_err.code().as_deref() == Some("23505") => {
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(AppError::Conflict("could not allocate unique tag_code"))
}

#[derive(Deserialize)]
pub struct UpdateProfileReq {
    pub display_name: Option<String>,
    pub trainer_sprite: Option<String>,
    pub buddy_pokemon: Option<BuddyPokemon>,
}

#[derive(Serialize)]
pub struct ProfileRes {
    pub user_id: Uuid,
    pub display_name: String,
    pub tag_code: String,
    pub trainer_sprite: Option<String>,
    pub buddy_pokemon: Option<Value>,
}

/// Rate-limited trainer profile update (rename, trainer sprite, buddy Pokemon).
/// Accounts are tied to the player's Ankimon save and cannot be deleted via this endpoint.
pub async fn update_profile(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(req): Json<UpdateProfileReq>,
) -> Result<Json<ProfileRes>, AppError> {
    if !state.profile_rate_limiter.check(&auth.user_id.to_string()) {
        return Err(AppError::TooManyRequests);
    }

    if req.display_name.is_none() && req.trainer_sprite.is_none() && req.buddy_pokemon.is_none() {
        return Err(AppError::BadRequest(
            "at least one profile field must be provided",
        ));
    }

    let validated_name = match req.display_name {
        Some(raw) => Some(validate_display_name(&raw).map_err(AppError::BadRequest)?),
        None => None,
    };
    let validated_sprite = match req.trainer_sprite {
        Some(raw) => Some(validate_trainer_sprite(&raw).map_err(AppError::BadRequest)?),
        None => None,
    };
    let validated_buddy = match req.buddy_pokemon {
        Some(buddy) => Some(
            serde_json::to_value(validate_buddy_pokemon(buddy).map_err(AppError::BadRequest)?)
                .map_err(|_| AppError::BadRequest("invalid buddy_pokemon"))?,
        ),
        None => None,
    };

    let mut tx = state.db.begin().await?;

    // Collect friend IDs so we lock all affected users in canonical order and bust their ETags
    let friend_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT CASE WHEN user_a_id = $1 THEN user_b_id ELSE user_a_id END
         FROM friendships
         WHERE user_a_id = $1 OR user_b_id = $1",
    )
    .bind(auth.user_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut all_ids = friend_ids;
    all_ids.push(auth.user_id);
    lock_users_sorted(&mut tx, &all_ids).await?;

    let cur = sqlx::query(
        "SELECT display_name, tag_code, trainer_sprite, buddy_pokemon
         FROM social_users
         WHERE user_id = $1",
    )
    .bind(auth.user_id)
    .fetch_one(&mut *tx)
    .await?;

    let cur_name: String = cur.get("display_name");
    let mut next_tag: String = cur.get("tag_code");
    let next_name = validated_name.unwrap_or(cur_name);
    let next_sprite = validated_sprite.or_else(|| cur.get("trainer_sprite"));
    let next_buddy = validated_buddy.or_else(|| cur.get("buddy_pokemon"));

    // Use a SAVEPOINT around display_name/tag_code updates so a rare unique collision
    // can safely retry with a freshly generated tag_code without aborting the transaction.
    let mut updated = false;
    for attempt in 0..6 {
        if attempt > 0 {
            next_tag = generate_tag_code();
        }
        sqlx::query("SAVEPOINT sp_profile_update")
            .execute(&mut *tx)
            .await?;
        let res = sqlx::query(
            "UPDATE social_users
             SET display_name = $1,
                 tag_code = $2,
                 trainer_sprite = $3,
                 buddy_pokemon = $4
             WHERE user_id = $5",
        )
        .bind(&next_name)
        .bind(&next_tag)
        .bind(&next_sprite)
        .bind(&next_buddy)
        .bind(auth.user_id)
        .execute(&mut *tx)
        .await;

        match res {
            Ok(_) => {
                sqlx::query("RELEASE SAVEPOINT sp_profile_update")
                    .execute(&mut *tx)
                    .await?;
                updated = true;
                break;
            }
            Err(sqlx::Error::Database(db_err)) if db_err.code().as_deref() == Some("23505") => {
                sqlx::query("ROLLBACK TO SAVEPOINT sp_profile_update")
                    .execute(&mut *tx)
                    .await?;
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    }

    if !updated {
        return Err(AppError::Conflict("could not allocate unique tag_code"));
    }

    bump_state_versions(&mut tx, &all_ids, Some(auth.user_id)).await?;
    tx.commit().await?;

    Ok(Json(ProfileRes {
        user_id: auth.user_id,
        display_name: next_name,
        tag_code: next_tag,
        trainer_sprite: next_sprite,
        buddy_pokemon: next_buddy,
    }))
}

#[derive(Serialize)]
pub struct FriendSummary {
    pub user_id: Uuid,
    pub display_name: String,
    pub tag_code: String,
    pub trainer_sprite: Option<String>,
    pub buddy_pokemon: Option<Value>,
    pub streak_days: i32,
    pub friendship_days: i32,
    pub friendship_tier: &'static str,
    pub flame_days: i32,
    pub flame_at_risk: bool,
    pub is_hyper_friend: bool,
    pub is_lucky_friend: bool,
    pub gift_sent_today: bool,
}

#[derive(Serialize)]
pub struct PendingGift {
    pub gift_id: Uuid,
    pub sender_id: Uuid,
    pub utc_day: NaiveDate,
    pub created_at: DateTime<Utc>,
}

#[derive(Serialize)]
pub struct SocialStateRes {
    pub user_id: Uuid,
    pub display_name: String,
    pub tag_code: String,
    pub trainer_sprite: Option<String>,
    pub buddy_pokemon: Option<Value>,
    pub state_version: i64,
    pub gifts_sent_today: i64,
    pub daily_gift_send_cap: i64,
    pub friends: Vec<FriendSummary>,
    pub unclaimed_gifts: Vec<PendingGift>,
    pub unclaimed_hyper_rewards: i64,
    pub unclaimed_lucky_rewards: i64,
}

pub async fn get_social_state(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let today = Utc::now().date_naive();

    let user_row = sqlx::query(
        "SELECT display_name, tag_code, trainer_sprite, buddy_pokemon, state_version
         FROM social_users
         WHERE user_id = $1",
    )
    .bind(auth.user_id)
    .fetch_one(&state.db)
    .await?;

    let state_version: i64 = user_row.get("state_version");
    // Include UTC date so cached clients refresh automatically when daily send quota
    // and daily flame status roll over at UTC midnight.
    let etag_str = format!("\"v{state_version}-{today}\"");

    if let Some(inm) = headers.get(IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.trim() == etag_str {
            let mut resp = StatusCode::NOT_MODIFIED.into_response();
            resp.headers_mut()
                .insert(ETAG, HeaderValue::from_str(&etag_str).unwrap());
            return Ok(resp);
        }
    }

    let gifts_sent_today: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM daily_gifts WHERE sender_id = $1 AND utc_day = $2",
    )
    .bind(auth.user_id)
    .bind(today)
    .fetch_one(&state.db)
    .await?;

    let friend_rows = sqlx::query(
        "SELECT u.user_id,
                u.display_name,
                u.tag_code,
                u.trainer_sprite,
                u.buddy_pokemon,
                f.streak_days AS friendship_days,
                f.flame_days,
                f.last_exchange_utc_day,
                (f.hyper_unlocked_at IS NOT NULL) AS is_hyper,
                (f.lucky_unlocked_at IS NOT NULL) AS is_lucky,
                EXISTS (
                    SELECT 1 FROM daily_gifts dg
                    WHERE dg.sender_id = $1
                      AND dg.recipient_id = u.user_id
                      AND dg.utc_day = $2
                ) AS gift_sent_today
         FROM friendships f
         JOIN social_users u
           ON u.user_id = CASE WHEN f.user_a_id = $1 THEN f.user_b_id ELSE f.user_a_id END
         WHERE f.user_a_id = $1 OR f.user_b_id = $1
         ORDER BY f.streak_days DESC, u.display_name ASC",
    )
    .bind(auth.user_id)
    .bind(today)
    .fetch_all(&state.db)
    .await?;

    let friends = friend_rows
        .into_iter()
        .map(|r| {
            let days: i32 = r.get("friendship_days");
            let stored_flames: i32 = r.get("flame_days");
            let last_exchange: Option<NaiveDate> = r.get("last_exchange_utc_day");
            let (flame_days, flame_at_risk) =
                effective_flame_days(stored_flames, last_exchange, today);
            FriendSummary {
                user_id: r.get("user_id"),
                display_name: r.get("display_name"),
                tag_code: r.get("tag_code"),
                trainer_sprite: r.get("trainer_sprite"),
                buddy_pokemon: r.get("buddy_pokemon"),
                streak_days: days,
                friendship_days: days,
                friendship_tier: friendship_tier(days),
                flame_days,
                flame_at_risk,
                is_hyper_friend: r.get("is_hyper"),
                is_lucky_friend: r.get("is_lucky"),
                gift_sent_today: r.get("gift_sent_today"),
            }
        })
        .collect();

    let gift_rows = sqlx::query(
        "SELECT gift_id, sender_id, utc_day, created_at
         FROM daily_gifts
         WHERE recipient_id = $1 AND claimed_at IS NULL
         ORDER BY created_at ASC",
    )
    .bind(auth.user_id)
    .fetch_all(&state.db)
    .await?;

    let unclaimed_gifts = gift_rows
        .into_iter()
        .map(|r| PendingGift {
            gift_id: r.get("gift_id"),
            sender_id: r.get("sender_id"),
            utc_day: r.get("utc_day"),
            created_at: r.get("created_at"),
        })
        .collect();

    let unclaimed_hyper_rewards: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM hyper_friend_rewards
         WHERE recipient_id = $1 AND claimed_at IS NULL",
    )
    .bind(auth.user_id)
    .fetch_one(&state.db)
    .await?;

    let unclaimed_lucky_rewards: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM lucky_friend_rewards
         WHERE recipient_id = $1 AND claimed_at IS NULL",
    )
    .bind(auth.user_id)
    .fetch_one(&state.db)
    .await?;

    let body = SocialStateRes {
        user_id: auth.user_id,
        display_name: user_row.get("display_name"),
        tag_code: user_row.get("tag_code"),
        trainer_sprite: user_row.get("trainer_sprite"),
        buddy_pokemon: user_row.get("buddy_pokemon"),
        state_version,
        gifts_sent_today,
        daily_gift_send_cap: DAILY_GIFT_SEND_CAP,
        friends,
        unclaimed_gifts,
        unclaimed_hyper_rewards,
        unclaimed_lucky_rewards,
    };

    let mut resp = (StatusCode::OK, Json(body)).into_response();
    resp.headers_mut()
        .insert(ETAG, HeaderValue::from_str(&etag_str).unwrap());
    Ok(resp)
}

#[derive(Serialize)]
pub struct CreateInviteRes {
    pub invite_code: String,
    pub expires_at: DateTime<Utc>,
}

pub async fn create_invite(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<(StatusCode, Json<CreateInviteRes>), AppError> {
    let mut tx = state.db.begin().await?;

    sqlx::query("SELECT user_id FROM social_users WHERE user_id = $1 FOR UPDATE")
        .bind(auth.user_id)
        .fetch_one(&mut *tx)
        .await?;

    let active_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM friend_invites
         WHERE creator_id = $1 AND redeemed_by_id IS NULL AND expires_at > NOW()",
    )
    .bind(auth.user_id)
    .fetch_one(&mut *tx)
    .await?;

    if active_count >= MAX_ACTIVE_INVITES {
        return Err(AppError::Conflict("active invite limit reached"));
    }

    let code = generate_invite_code();
    let expires_at = Utc::now() + Duration::hours(24);

    sqlx::query(
        "INSERT INTO friend_invites (invite_code, creator_id, expires_at)
         VALUES ($1, $2, $3)",
    )
    .bind(&code)
    .bind(auth.user_id)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(CreateInviteRes {
            invite_code: code,
            expires_at,
        }),
    ))
}

#[derive(Deserialize)]
pub struct RedeemInviteReq {
    pub invite_code: String,
}

pub async fn redeem_invite(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(req): Json<RedeemInviteReq>,
) -> Result<StatusCode, AppError> {
    let code = validate_invite_code(&req.invite_code).map_err(AppError::BadRequest)?;

    // Read creator_id without locking first so we ALWAYS acquire social_users locks
    // in canonical ascending UUID order BEFORE locking friend_invites (deadlock-free).
    let creator_id: Uuid =
        sqlx::query_scalar("SELECT creator_id FROM friend_invites WHERE invite_code = $1")
            .bind(&code)
            .fetch_optional(&state.db)
            .await?
            .ok_or(AppError::NotFound("invite not found"))?;

    if creator_id == auth.user_id {
        return Err(AppError::BadRequest("cannot redeem own invite"));
    }

    let mut tx = state.db.begin().await?;

    let (a, b) = canonical_pair(creator_id, auth.user_id);
    lock_users_sorted(&mut tx, &[a, b]).await?;

    let inv = sqlx::query(
        "SELECT expires_at, redeemed_by_id
         FROM friend_invites
         WHERE invite_code = $1
         FOR UPDATE",
    )
    .bind(&code)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound("invite not found"))?;

    let expires_at: DateTime<Utc> = inv.get("expires_at");
    let redeemed_by: Option<Uuid> = inv.get("redeemed_by_id");

    if redeemed_by.is_some() {
        return Err(AppError::Conflict("invite already redeemed"));
    }
    if expires_at < Utc::now() {
        return Err(AppError::BadRequest("invite expired"));
    }

    // Track existing friendships before checking limits so we never consume an invite
    // when two users are already friends.
    let already_friends: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM friendships WHERE user_a_id = $1 AND user_b_id = $2)",
    )
    .bind(a)
    .bind(b)
    .fetch_one(&mut *tx)
    .await?;

    if already_friends {
        return Err(AppError::Conflict("already friends"));
    }

    for uid in [a, b] {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM friendships WHERE user_a_id = $1 OR user_b_id = $1",
        )
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
        if count >= MAX_FRIENDS {
            return Err(AppError::Conflict("friend limit reached"));
        }
    }

    sqlx::query(
        "INSERT INTO friendships (user_a_id, user_b_id)
         VALUES ($1, $2)",
    )
    .bind(a)
    .bind(b)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE friend_invites
         SET redeemed_by_id = $1, redeemed_at = NOW()
         WHERE invite_code = $2",
    )
    .bind(auth.user_id)
    .bind(&code)
    .execute(&mut *tx)
    .await?;

    bump_state_versions(&mut tx, &[a, b], Some(auth.user_id)).await?;

    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove_friend(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(friend_id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    if friend_id == auth.user_id {
        return Err(AppError::BadRequest("cannot remove self"));
    }

    let (a, b) = canonical_pair(auth.user_id, friend_id);
    let mut tx = state.db.begin().await?;

    lock_users_sorted(&mut tx, &[a, b]).await?;

    // Unfriending removes the friendship row (cascade-deleting friendship-scoped Hyper/Lucky
    // rewards), while already-sent daily_gifts survive because they reference social_users.
    let deleted = sqlx::query("DELETE FROM friendships WHERE user_a_id = $1 AND user_b_id = $2")
        .bind(a)
        .bind(b)
        .execute(&mut *tx)
        .await?;

    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("friendship not found"));
    }

    bump_state_versions(&mut tx, &[a, b], Some(auth.user_id)).await?;

    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SendGiftReq {
    pub recipient_id: Uuid,
}

#[derive(Serialize)]
pub struct SendGiftRes {
    pub gifts_sent_today: i64,
    pub daily_gift_send_cap: i64,
    pub streak_days: i32,
    pub friendship_days: i32,
    pub friendship_tier: &'static str,
    pub flame_days: i32,
    pub hyper_unlocked: bool,
    pub lucky_unlocked: bool,
}

pub async fn send_gift(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(req): Json<SendGiftReq>,
) -> Result<(StatusCode, Json<SendGiftRes>), AppError> {
    if req.recipient_id == auth.user_id {
        return Err(AppError::BadRequest("cannot send gift to self"));
    }

    let now = Utc::now();
    let today = now.date_naive();
    let (a, b) = canonical_pair(auth.user_id, req.recipient_id);

    let mut tx = state.db.begin().await?;

    // Lock both users in ascending UUID order so concurrent reciprocal sends never deadlock
    lock_users_sorted(&mut tx, &[a, b]).await?;

    let f_row = sqlx::query(
        "SELECT streak_days, flame_days, last_exchange_utc_day, hyper_unlocked_at, lucky_unlocked_at
         FROM friendships
         WHERE user_a_id = $1 AND user_b_id = $2
         FOR UPDATE",
    )
    .bind(a)
    .bind(b)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::Forbidden("not friends"))?;

    // Enforce max 5 gifts sent per UTC day
    let sent_today: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM daily_gifts WHERE sender_id = $1 AND utc_day = $2",
    )
    .bind(auth.user_id)
    .bind(today)
    .fetch_one(&mut *tx)
    .await?;

    if sent_today >= DAILY_GIFT_SEND_CAP {
        return Err(AppError::Conflict("daily gift send limit reached"));
    }

    let mut cur_days: i32 = f_row.get("streak_days");
    let stored_flames: i32 = f_row.get("flame_days");
    let last_day: Option<NaiveDate> = f_row.get("last_exchange_utc_day");
    let already_hyper: Option<DateTime<Utc>> = f_row.get("hyper_unlocked_at");
    let already_lucky: Option<DateTime<Utc>> = f_row.get("lucky_unlocked_at");
    let (mut cur_flames, _) = effective_flame_days(stored_flames, last_day, today);

    // Server-side weighted item / Pokédollar reward roll based on cumulative friendship tier
    let reward_payload = roll_daily_gift_reward(cur_days);

    let res = sqlx::query(
        "INSERT INTO daily_gifts (gift_id, sender_id, recipient_id, utc_day, reward_payload, created_at)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(Uuid::new_v4())
    .bind(auth.user_id)
    .bind(req.recipient_id)
    .bind(today)
    .bind(&reward_payload)
    .bind(now)
    .execute(&mut *tx)
    .await;

    match res {
        Ok(_) => {}
        Err(sqlx::Error::Database(db_err)) if db_err.code().as_deref() == Some("23505") => {
            return Err(AppError::Conflict("gift already sent today"));
        }
        Err(e) => return Err(e.into()),
    }

    // Reciprocation only applies to UNCLAIMED, unreciprocated gifts from the recipient
    // (prevents an already-claimed gift from yesterday from awarding a free friendship day).
    let reciprocated_ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE daily_gifts
         SET reciprocated_at = $1
         WHERE sender_id = $2
           AND recipient_id = $3
           AND claimed_at IS NULL
           AND reciprocated_at IS NULL
         RETURNING gift_id",
    )
    .bind(now)
    .bind(req.recipient_id)
    .bind(auth.user_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut unlock_hyper = false;
    let mut unlock_lucky = false;
    if !reciprocated_ids.is_empty() {
        let (next_days, advanced_today) = advance_friendship_days(cur_days, last_day, today);
        let next_flames = advance_flame_days(stored_flames, last_day, today);
        unlock_hyper = already_hyper.is_none() && next_days >= HYPER_FRIEND_DAYS;
        unlock_lucky = already_hyper.is_some()
            && advanced_today
            && already_lucky.is_none()
            && should_trigger_lucky(state.lucky_chance_bps);

        sqlx::query(
            "UPDATE friendships
             SET streak_days = $1,
                 flame_days = $2,
                 last_exchange_utc_day = $3,
                 hyper_unlocked_at = CASE WHEN $4 THEN NOW() ELSE hyper_unlocked_at END,
                 lucky_unlocked_at = CASE WHEN $5 THEN NOW() ELSE lucky_unlocked_at END
             WHERE user_a_id = $6 AND user_b_id = $7",
        )
        .bind(next_days)
        .bind(next_flames)
        .bind(today)
        .bind(unlock_hyper)
        .bind(unlock_lucky)
        .bind(a)
        .bind(b)
        .execute(&mut *tx)
        .await?;

        if unlock_hyper {
            insert_hyper_rewards(&mut tx, a, b).await?;
        }
        if unlock_lucky {
            insert_lucky_rewards(&mut tx, a, b).await?;
        }
        cur_days = next_days;
        cur_flames = next_flames;
    }

    bump_state_versions(&mut tx, &[a, b], Some(auth.user_id)).await?;

    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(SendGiftRes {
            gifts_sent_today: sent_today + 1,
            daily_gift_send_cap: DAILY_GIFT_SEND_CAP,
            streak_days: cur_days,
            friendship_days: cur_days,
            friendship_tier: friendship_tier(cur_days),
            flame_days: cur_flames,
            hyper_unlocked: unlock_hyper,
            lucky_unlocked: unlock_lucky,
        }),
    ))
}

#[derive(Serialize)]
pub struct ClaimedGift {
    pub gift_id: Uuid,
    pub sender_id: Uuid,
    pub reward: Value,
    pub new_streak: i32,
    pub friendship_days: i32,
    pub friendship_tier: &'static str,
    pub flame_days: i32,
    pub streak_broken: bool,
    pub hyper_unlocked: bool,
    pub lucky_unlocked: bool,
}

#[derive(Serialize)]
pub struct ClaimAllRes {
    pub claimed: Vec<ClaimedGift>,
}

pub async fn claim_all_gifts(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<ClaimAllRes>, AppError> {
    let now = Utc::now();
    let today = now.date_naive();
    let mut tx = state.db.begin().await?;

    // Snapshot distinct senders of pending gifts, then lock all involved users in sorted order
    let sender_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT sender_id
         FROM daily_gifts
         WHERE recipient_id = $1 AND claimed_at IS NULL",
    )
    .bind(auth.user_id)
    .fetch_all(&mut *tx)
    .await?;

    if sender_ids.is_empty() {
        return Ok(Json(ClaimAllRes { claimed: vec![] }));
    }

    let mut lock_ids = sender_ids.clone();
    lock_ids.push(auth.user_id);
    lock_users_sorted(&mut tx, &lock_ids).await?;

    // Unlimited claims: claim every pending gift from the locked senders in chronological order
    let pending = sqlx::query(
        "SELECT gift_id, sender_id, reward_payload
         FROM daily_gifts
         WHERE recipient_id = $1
           AND claimed_at IS NULL
           AND sender_id = ANY($2)
         ORDER BY created_at ASC
         FOR UPDATE",
    )
    .bind(auth.user_id)
    .bind(&sender_ids)
    .fetch_all(&mut *tx)
    .await?;

    let mut claimed = Vec::with_capacity(pending.len());
    let mut affected_users = BTreeSet::new();

    for row in pending {
        let gift_id: Uuid = row.get("gift_id");
        let sender_id: Uuid = row.get("sender_id");
        let reward: Value = row.get("reward_payload");

        affected_users.insert(auth.user_id);

        sqlx::query("UPDATE daily_gifts SET claimed_at = $1 WHERE gift_id = $2")
            .bind(now)
            .bind(gift_id)
            .execute(&mut *tx)
            .await?;

        let (a, b) = canonical_pair(auth.user_id, sender_id);
        let Some(f_row) = sqlx::query(
            "SELECT streak_days, flame_days, last_exchange_utc_day, hyper_unlocked_at, lucky_unlocked_at
             FROM friendships
             WHERE user_a_id = $1 AND user_b_id = $2
             FOR UPDATE",
        )
        .bind(a)
        .bind(b)
        .fetch_optional(&mut *tx)
        .await?
        else {
            // Sender and recipient are no longer friends; still deliver the pending gift safely
            claimed.push(ClaimedGift {
                gift_id,
                sender_id,
                reward,
                new_streak: 0,
                friendship_days: 0,
                friendship_tier: "none",
                flame_days: 0,
                streak_broken: false,
                hyper_unlocked: false,
                lucky_unlocked: false,
            });
            continue;
        };

        let cur_days: i32 = f_row.get("streak_days");
        let stored_flames: i32 = f_row.get("flame_days");
        let last_day: Option<NaiveDate> = f_row.get("last_exchange_utc_day");
        let already_hyper: Option<DateTime<Utc>> = f_row.get("hyper_unlocked_at");
        let already_lucky: Option<DateTime<Utc>> = f_row.get("lucky_unlocked_at");

        let (next_days, advanced_today) = advance_friendship_days(cur_days, last_day, today);
        let next_flames = advance_flame_days(stored_flames, last_day, today);
        let unlock_hyper = already_hyper.is_none() && next_days >= HYPER_FRIEND_DAYS;
        let unlock_lucky = already_hyper.is_some()
            && advanced_today
            && already_lucky.is_none()
            && should_trigger_lucky(state.lucky_chance_bps);

        sqlx::query(
            "UPDATE friendships
             SET streak_days = $1,
                 flame_days = $2,
                 last_exchange_utc_day = $3,
                 hyper_unlocked_at = CASE WHEN $4 THEN NOW() ELSE hyper_unlocked_at END,
                 lucky_unlocked_at = CASE WHEN $5 THEN NOW() ELSE lucky_unlocked_at END
             WHERE user_a_id = $6 AND user_b_id = $7",
        )
        .bind(next_days)
        .bind(next_flames)
        .bind(today)
        .bind(unlock_hyper)
        .bind(unlock_lucky)
        .bind(a)
        .bind(b)
        .execute(&mut *tx)
        .await?;

        if unlock_hyper {
            insert_hyper_rewards(&mut tx, a, b).await?;
        }
        if unlock_lucky {
            insert_lucky_rewards(&mut tx, a, b).await?;
        }
        affected_users.insert(sender_id);

        claimed.push(ClaimedGift {
            gift_id,
            sender_id,
            reward,
            new_streak: next_days,
            friendship_days: next_days,
            friendship_tier: friendship_tier(next_days),
            flame_days: next_flames,
            streak_broken: false,
            hyper_unlocked: unlock_hyper,
            lucky_unlocked: unlock_lucky,
        });
    }

    if !affected_users.is_empty() {
        let ids: Vec<Uuid> = affected_users.into_iter().collect();
        bump_state_versions(&mut tx, &ids, Some(auth.user_id)).await?;
    }

    tx.commit().await?;
    Ok(Json(ClaimAllRes { claimed }))
}

#[derive(Serialize)]
pub struct ClaimHyperRes {
    pub rewards: Vec<Value>,
}

pub async fn claim_hyper_rewards(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<ClaimHyperRes>, AppError> {
    let mut tx = state.db.begin().await?;

    lock_users_sorted(&mut tx, &[auth.user_id]).await?;

    let rows = sqlx::query(
        "UPDATE hyper_friend_rewards
         SET claimed_at = NOW()
         WHERE recipient_id = $1 AND claimed_at IS NULL
         RETURNING reward_payload",
    )
    .bind(auth.user_id)
    .fetch_all(&mut *tx)
    .await?;

    let rewards: Vec<Value> = rows.into_iter().map(|r| r.get("reward_payload")).collect();

    if !rewards.is_empty() {
        bump_state_versions(&mut tx, &[auth.user_id], Some(auth.user_id)).await?;
    }

    tx.commit().await?;
    Ok(Json(ClaimHyperRes { rewards }))
}

#[derive(Serialize)]
pub struct ClaimedLuckyReward {
    pub reward_id: Uuid,
    pub partner_id: Uuid,
    pub reward: Value,
}

#[derive(Serialize)]
pub struct ClaimLuckyRes {
    pub rewards: Vec<ClaimedLuckyReward>,
}

pub async fn claim_lucky_rewards(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<ClaimLuckyRes>, AppError> {
    let mut tx = state.db.begin().await?;

    let partner_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT partner_id
         FROM lucky_friend_rewards
         WHERE recipient_id = $1 AND claimed_at IS NULL",
    )
    .bind(auth.user_id)
    .fetch_all(&mut *tx)
    .await?;

    if partner_ids.is_empty() {
        return Ok(Json(ClaimLuckyRes { rewards: vec![] }));
    }

    let mut lock_ids = partner_ids;
    lock_ids.push(auth.user_id);
    lock_users_sorted(&mut tx, &lock_ids).await?;

    let rows = sqlx::query(
        "UPDATE lucky_friend_rewards
         SET claimed_at = NOW()
         WHERE recipient_id = $1 AND claimed_at IS NULL
         RETURNING reward_id, user_a_id, user_b_id, partner_id, reward_payload",
    )
    .bind(auth.user_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut rewards = Vec::with_capacity(rows.len());
    let mut pairs_to_check: BTreeSet<(Uuid, Uuid)> = BTreeSet::new();
    let mut affected_users: BTreeSet<Uuid> = BTreeSet::new();

    for r in rows {
        let a: Uuid = r.get("user_a_id");
        let b: Uuid = r.get("user_b_id");
        let partner_id: Uuid = r.get("partner_id");
        pairs_to_check.insert((a, b));
        affected_users.insert(auth.user_id);
        affected_users.insert(partner_id);
        rewards.push(ClaimedLuckyReward {
            reward_id: r.get("reward_id"),
            partner_id,
            reward: r.get("reward_payload"),
        });
    }

    // Clear lucky_unlocked_at on a friendship once both friends have claimed so the pair
    // becomes eligible to roll Lucky Friends again on a future day.
    for (a, b) in pairs_to_check {
        let remaining_unclaimed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM lucky_friend_rewards
             WHERE user_a_id = $1 AND user_b_id = $2 AND claimed_at IS NULL",
        )
        .bind(a)
        .bind(b)
        .fetch_one(&mut *tx)
        .await?;

        if remaining_unclaimed == 0 {
            sqlx::query(
                "UPDATE friendships
                 SET lucky_unlocked_at = NULL
                 WHERE user_a_id = $1 AND user_b_id = $2",
            )
            .bind(a)
            .bind(b)
            .execute(&mut *tx)
            .await?;
        }
    }

    if !affected_users.is_empty() {
        let ids: Vec<Uuid> = affected_users.into_iter().collect();
        bump_state_versions(&mut tx, &ids, Some(auth.user_id)).await?;
    }

    tx.commit().await?;
    Ok(Json(ClaimLuckyRes { rewards }))
}

// --- Transaction helpers ---

async fn lock_users_sorted(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
) -> Result<(), sqlx::Error> {
    let mut sorted = ids.to_vec();
    sorted.sort();
    sorted.dedup();
    if sorted.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "SELECT user_id FROM social_users WHERE user_id = ANY($1) ORDER BY user_id FOR UPDATE",
    )
    .bind(&sorted)
    .fetch_all(&mut **tx)
    .await?;
    Ok(())
}

async fn bump_state_versions(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
    active_user: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    let mut sorted = ids.to_vec();
    sorted.sort();
    sorted.dedup();
    if sorted.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE social_users
         SET state_version = state_version + 1,
             last_seen_at = CASE WHEN user_id = $2 THEN NOW() ELSE last_seen_at END
         WHERE user_id = ANY($1)",
    )
    .bind(&sorted)
    .bind(active_user)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn insert_hyper_rewards(
    tx: &mut Transaction<'_, Postgres>,
    a: Uuid,
    b: Uuid,
) -> Result<(), sqlx::Error> {
    let payload = hyper_friend_reward_payload();
    for recipient in [a, b] {
        sqlx::query(
            "INSERT INTO hyper_friend_rewards (user_a_id, user_b_id, recipient_id, reward_payload)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT DO NOTHING",
        )
        .bind(a)
        .bind(b)
        .bind(recipient)
        .bind(&payload)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn insert_lucky_rewards(
    tx: &mut Transaction<'_, Postgres>,
    a: Uuid,
    b: Uuid,
) -> Result<(), sqlx::Error> {
    let payload = lucky_friend_reward_payload();
    for (recipient, partner) in [(a, b), (b, a)] {
        sqlx::query(
            "INSERT INTO lucky_friend_rewards
                 (reward_id, user_a_id, user_b_id, recipient_id, partner_id, reward_payload)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(Uuid::new_v4())
        .bind(a)
        .bind(b)
        .bind(recipient)
        .bind(partner)
        .bind(&payload)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}
