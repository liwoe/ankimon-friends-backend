use std::time::Duration;

use sqlx::PgPool;
use tokio::sync::watch;

const PRUNE_BATCH_SIZE: i64 = 500;
const MAX_BATCHES_PER_TICK: usize = 50;

/// Periodically prunes expired invites, aged daily gifts, and already-claimed
/// Hyper/Lucky rewards in small batches so Postgres never holds long table locks.
pub async fn run_maintenance_loop(db: PgPool, mut shutdown: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(Duration::from_secs(60 * 60));

    loop {
        tokio::select! {
            _ = interval.tick() => {
                if let Err(err) = prune_old_records(&db).await {
                    tracing::error!(error = ?err, "failed to prune old records");
                }
            }
            _ = shutdown.changed() => {
                tracing::info!("stopping background maintenance loop");
                break;
            }
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PruneStats {
    pub invites_deleted: u64,
    pub gifts_deleted: u64,
    pub hyper_rewards_deleted: u64,
    pub lucky_rewards_deleted: u64,
    pub stale_lucky_flags_cleared: u64,
}

async fn delete_in_batches(db: &PgPool, sql: &str) -> Result<u64, sqlx::Error> {
    let mut total = 0u64;
    for _ in 0..MAX_BATCHES_PER_TICK {
        let deleted = sqlx::query(sql)
            .bind(PRUNE_BATCH_SIZE)
            .execute(db)
            .await?
            .rows_affected();
        total += deleted;
        if (deleted as i64) < PRUNE_BATCH_SIZE {
            break;
        }
    }
    Ok(total)
}

/// Prunes expired invites, aged/unclaimed gifts (>30d), aged/unclaimed Lucky rewards (>30d),
/// and aged/unclaimed Hyper rewards (claimed >30d or unclaimed >90d) in bounded batches.
/// Also clears `friendships.lucky_unlocked_at` when all unclaimed Lucky rewards for a pair
/// have expired so the pair can become Lucky Friends again.
pub async fn prune_old_records(db: &PgPool) -> Result<PruneStats, sqlx::Error> {
    let invites_deleted = delete_in_batches(
        db,
        "DELETE FROM friend_invites
         WHERE ctid IN (
             SELECT ctid FROM friend_invites
             WHERE expires_at < NOW() - INTERVAL '7 days'
             LIMIT $1
         )",
    )
    .await?;

    let gifts_deleted = delete_in_batches(
        db,
        "DELETE FROM daily_gifts
         WHERE ctid IN (
             SELECT ctid FROM daily_gifts
             WHERE (claimed_at IS NOT NULL AND claimed_at < NOW() - INTERVAL '30 days')
                OR (claimed_at IS NULL AND created_at < NOW() - INTERVAL '30 days')
             LIMIT $1
         )",
    )
    .await?;

    let hyper_rewards_deleted = delete_in_batches(
        db,
        "DELETE FROM hyper_friend_rewards
         WHERE ctid IN (
             SELECT ctid FROM hyper_friend_rewards
             WHERE (claimed_at IS NOT NULL AND claimed_at < NOW() - INTERVAL '30 days')
                OR (claimed_at IS NULL AND created_at < NOW() - INTERVAL '90 days')
             LIMIT $1
         )",
    )
    .await?;

    let lucky_rewards_deleted = delete_in_batches(
        db,
        "DELETE FROM lucky_friend_rewards
         WHERE ctid IN (
             SELECT ctid FROM lucky_friend_rewards
             WHERE (claimed_at IS NOT NULL AND claimed_at < NOW() - INTERVAL '30 days')
                OR (claimed_at IS NULL AND created_at < NOW() - INTERVAL '30 days')
             LIMIT $1
         )",
    )
    .await?;

    let stale_lucky_flags_cleared = delete_in_batches(
        db,
        "UPDATE friendships
         SET lucky_unlocked_at = NULL
         WHERE ctid IN (
             SELECT f.ctid FROM friendships f
             WHERE f.lucky_unlocked_at IS NOT NULL
               AND f.lucky_unlocked_at < NOW() - INTERVAL '30 days'
               AND NOT EXISTS (
                   SELECT 1 FROM lucky_friend_rewards l
                   WHERE l.user_a_id = f.user_a_id
                     AND l.user_b_id = f.user_b_id
                     AND l.claimed_at IS NULL
               )
             LIMIT $1
         )",
    )
    .await?;

    let stats = PruneStats {
        invites_deleted,
        gifts_deleted,
        hyper_rewards_deleted,
        lucky_rewards_deleted,
        stale_lucky_flags_cleared,
    };

    if stats.invites_deleted > 0
        || stats.gifts_deleted > 0
        || stats.hyper_rewards_deleted > 0
        || stats.lucky_rewards_deleted > 0
        || stats.stale_lucky_flags_cleared > 0
    {
        tracing::info!(?stats, "pruned old social records");
    }

    Ok(stats)
}
