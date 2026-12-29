-- ============================================================================
-- Ankimon Social API — Profile Showcase, Daily Flames, Lucky Friends / Trades,
--                      and Unclaimed Reward Expiry Indexes
-- ============================================================================

-- 1. Trainer profile showcase (trainer sprite & buddy Pokemon with level/shiny)
ALTER TABLE social_users
    ADD COLUMN IF NOT EXISTS trainer_sprite VARCHAR(48),
    ADD COLUMN IF NOT EXISTS buddy_pokemon  JSONB;

-- 2. Snapchat-style consecutive daily flames & Lucky-Friend status on friendships.
--    `streak_days` holds cumulative friendship days (never resets, drives tiers);
--    `flame_days` tracks consecutive daily gift-exchange streaks (resets if a day is missed).
ALTER TABLE friendships
    ADD COLUMN IF NOT EXISTS flame_days        INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS lucky_unlocked_at TIMESTAMPTZ;

ALTER TABLE friendships
    DROP CONSTRAINT IF EXISTS chk_flame_non_neg;
ALTER TABLE friendships
    ADD CONSTRAINT chk_flame_non_neg CHECK (flame_days >= 0);

-- 3. Cleanup indexes for daily_gifts and hyper_friend_rewards (keeps original ON DELETE CASCADE)
CREATE INDEX IF NOT EXISTS idx_daily_gifts_unclaimed_expiry
    ON daily_gifts (created_at)
    WHERE claimed_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_hyper_rewards_claimed_cleanup
    ON hyper_friend_rewards (claimed_at)
    WHERE claimed_at IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_hyper_rewards_unclaimed_expiry
    ON hyper_friend_rewards (created_at)
    WHERE claimed_at IS NULL;

-- 4. Lucky-Friend / Lucky-Trade rewards (repeatable per Hyper-Friend pair, cascades on unfriend)
CREATE TABLE IF NOT EXISTS lucky_friend_rewards (
    reward_id      UUID PRIMARY KEY,
    user_a_id      UUID NOT NULL,
    user_b_id      UUID NOT NULL,
    recipient_id   UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    partner_id     UUID NOT NULL REFERENCES social_users(user_id) ON DELETE CASCADE,
    reward_payload JSONB NOT NULL,
    claimed_at     TIMESTAMPTZ,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT fk_lucky_friendship
        FOREIGN KEY (user_a_id, user_b_id)
        REFERENCES friendships (user_a_id, user_b_id) ON DELETE CASCADE,
    CONSTRAINT chk_lucky_recipient_member
        CHECK (recipient_id = user_a_id OR recipient_id = user_b_id),
    CONSTRAINT chk_lucky_partner_diff
        CHECK (partner_id <> recipient_id)
);

CREATE INDEX IF NOT EXISTS idx_lucky_rewards_unclaimed
    ON lucky_friend_rewards (recipient_id)
    WHERE claimed_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_lucky_rewards_pair_unclaimed
    ON lucky_friend_rewards (user_a_id, user_b_id)
    WHERE claimed_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_lucky_rewards_claimed_cleanup
    ON lucky_friend_rewards (claimed_at)
    WHERE claimed_at IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_lucky_rewards_unclaimed_expiry
    ON lucky_friend_rewards (created_at)
    WHERE claimed_at IS NULL;
