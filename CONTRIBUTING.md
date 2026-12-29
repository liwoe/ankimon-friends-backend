# Contributing to Ankimon Friends Backend

Welcome! This repository hosts the Rust + PostgreSQL social backend (`ankimon-api`) for the Ankimon Anki add-on. It manages zero-PII trainer profiles, friend invites, daily gifts, 24-hour gift streaks, and Hyper-Friend unlocks.

**ALWAYS** run ./scripts/setup.sh && ./scripts/test.sh before making a **pull** request

> **Important:** Never run automated tests, fuzzers, or development scripts against the production server (`https://ankimon-backend.nozomi-home.art`). Always run the local test suite (`./scripts/test.sh`) or a local dev instance against your own Docker PostgreSQL container.

---

## 1. Quick Start & Prerequisites

You only need two tools installed locally:
1. **Rust (stable)** with `rustfmt` and `clippy`
2. **Docker** with the `docker compose` plugin (used to run an ephemeral, RAM-only PostgreSQL container for tests)

Run the setup helper to check your environment and install missing Rust components:

```bash
chmod +x scripts/setup.sh scripts/test.sh
./scripts/setup.sh
```

Alternatively, open the repo in **VS Code Dev Containers** or **GitHub Codespaces** (`.devcontainer/devcontainer.json` pre-installs Rust, `clippy`, `rustfmt`, and Docker automatically).

---

## 2. How the Backend Works

### Design Split: Server vs. Anki Add-on (Client)
* **Handled by the Client (Ankimon Add-on):**
  * Determining when a gift drops during Anki card reviews (max 5 drops/day).
  * Applying the server-returned `reward` / `reward_payload` items, Pokédollars, and Lucky Charm buffs to the player's local save.
* **Handled by the Backend (Source of Truth):**
  * Zero-PII trainer accounts (no emails, no passwords, no cleartext tokens stored — only `SHA-256(pepper ":" bearer_token)`).
  * Trainer profile showcase (`PATCH /v1/profile`, rate-limited at 15 req/10 min): display name, trainer sprite, and Buddy Pokémon (species, name, level, shiny). Accounts stay tied to Ankimon saves (no account deletion route).
  * Friendships (canonical `(user_a_id < user_b_id)` pairs, max **50 friends** per user).
  * Single-use 24-hour invite codes (max **5 active invites** per user; prevents user enumeration and never consumes an invite if two users are already friends).
  * Daily gifts: max **5 gifts sent per UTC day** per user, max **1 gift per friend per UTC day**, **unlimited claims**, with server-rolled basic Ankimon item / Pokédollar rewards scaled by friendship tier and `gift_sent_today` reported per friend.
  * Cumulative Friendship Tiers, Daily Flames & Lucky Friends:
    * Cumulative `friendship_days` advance at most **+1 day per UTC day** when a gift is claimed or an unclaimed gift is reciprocated — missing a day never resets tier progress to `0`.
    * Snapchat-style `flame_days` track consecutive daily exchanges (`flame_at_risk: true` when exchanged yesterday but not yet today; resets to `0` after a missed UTC day).
    * Tiers: **Good** (`1–6d`), **Great** (`7–29d`), **Ultra** (`30–99d`), **Hyper** (`100+d`, one-time Master Ball + 200–350¥ bundle), each with weighted loot tables and randomized Pokédollar ranges calibrated for ~5 gifts/day against Ankimon's 400-coin daily cap.
    * Once **Hyper Friend**, the first daily exchange rolls a **5%** chance (`DEFAULT_LUCKY_CHANCE_BPS = 500` in `src/logic.rs`) to unlock **Lucky Friends** and grant both trainers a claimable Lucky Charm / Lucky Trade bundle (`POST /v1/lucky/claim`: `1× Ultra Ball` + `50–100¥`).
    * Already-sent `daily_gifts` survive unfriending (`hyper_friend_rewards` and `lucky_friend_rewards` cascade-delete with the friendship), and claimed rows are pruned 30 days after being claimed.
  * Bandwidth-friendly polling via `ETag` (`"v<state_version>-<YYYY-MM-DD>"`) and `304 Not Modified`.

### Project Layout
| Path | Responsibility |
| --- | --- |
| `src/main.rs` | Entrypoint, env config, `PgPool` with `5s` statement timeout, background maintenance loop, graceful `SIGTERM` shutdown |
| `src/lib.rs` | `AppState` and Axum router / middleware stack |
| `src/routes.rs` | All HTTP handlers and transactional SQL (locks `social_users` in sorted UUID order before touching any other table) |
| `src/logic.rs` | Domain constants (`DEFAULT_LUCKY_CHANCE_BPS`), validation (`BuddyPokemon`), cumulative tier & daily flame math, Lucky rolls, and weighted server-side reward tables |
| `src/auth.rs` | 256-bit hex Bearer token generation, peppered SHA-256 hashing, `AuthUser` extractor (60 req/min per user) |
| `src/stealth.rs` | Stateless HMAC-SHA256 Proof-of-Work challenges, fail-closed 50k-entry replay store, `X-Ankimon-Client` middleware, bare `404` fallback |
| `src/rate_limit.rs` | Fail-closed 50k-entry DDoS-bounded fixed-window rate limiters (per-IP before auth/DB, per-user after auth, and per-user profile edits) |
| `src/cleanup.rs` | Batched hourly maintenance: prunes expired invites (>7d), daily gifts & Lucky rewards (claimed/unclaimed >30d, clearing stale Lucky flags), and Hyper rewards (claimed >30d or unclaimed >90d) |
| `src/error.rs` | `AppError` to HTTP status + `{"error": "..."}` JSON mapping |
| `migrations/` | Numbered PostgreSQL migrations (`0001_init.sql`, `0002_social_extensions.sql`, embedded via `sqlx::migrate!`) |
| `scripts/deploy.sh` | Pre-deploy helper: runs `./scripts/test.sh` before `docker compose up -d --build` |
| `tests/api_tests.rs` | End-to-end `#[sqlx::test]` integration suite (isolated DB per test) |

### Middleware & Request Lifecycle
Every `/v1/*` request passes through layers in this order:
1. `TraceLayer` -> `RequestBodyLimitLayer` (16 KB max) -> `TimeoutLayer` (10s max).
2. `stealth::require_client_header` — Drops requests missing the configured `X-Ankimon-Client` header with an empty `404` before touching rate limiters or Postgres.
3. `rate_limit::global_ip_rate_limit` — 120 req/min per IP (uses `TRUSTED_IP_HEADER`, e.g. `CF-Connecting-IP` in production).
4. `rate_limit::register_ip_rate_limit` (only on `POST /v1/auth/register`) — 5 registrations/hour per IP.
5. `AuthUser` extractor (on authenticated routes) — Validates `Bearer <64-char hex>`, looks up `token_hash`, enforces 60 req/min per `user_id` (plus 15 updates/10 min on `PATCH /v1/profile`).

---

## 3. Calling the API (Add-on Developer Guide)

### Base URL & Required Headers
* **Production URL:** `https://ankimon-backend.nozomi-home.art`
* **Local Dev URL:** `http://127.0.0.1:8080`

Include these headers on **every** `/v1/*` request:
```http
User-Agent: Ankimon-Addon/1.0
X-Ankimon-Client: <configured client header value>
Content-Type: application/json
```
> Always set a custom `User-Agent` (not Python's default `Python-urllib/...`) so Cloudflare never flags requests. `X-Ankimon-Client` is a public noise filter (not a secret) used to silently drop generic scanners with a bare `404`.

Authenticated endpoints also require:
```http
Authorization: Bearer <64-char-hex-token>
```

### Polling & Caching Rules (Please Follow!)
* **Never** poll `/v1/social/state` on a tight background timer.
* Only fetch `/v1/social/state` on:
  1. Anki startup / profile load
  2. Opening the Social/Friends UI tab
  3. Completing a review session (or right after sending/claiming)
* Cache the returned `ETag` header and send `If-None-Match: <etag>` on subsequent calls. When nothing changed, the server returns `304 Not Modified` with an empty body.

---

### Endpoints Reference

#### 1. Get Proof-of-Work Challenge (Unauthenticated)
`GET /v1/auth/challenge`

Returns a short-lived (120s) HMAC-signed challenge required for registration.
```json
// 200 OK
{
  "challenge": "<32-hex-salt>:<expires_unix_ts>:<difficulty_bits>:<hmac_sig>",
  "difficulty_bits": 18,
  "expires_at": 1798555174
}
```

#### 2. Register Trainer Account (Unauthenticated)
`POST /v1/auth/register`

Solve the challenge by finding a `pow_nonce` (1..=64 chars) such that `SHA-256("{challenge}:{pow_nonce}")` has `difficulty_bits` leading zero bits (~100–200 ms in Python at 18 bits, once per install). Each challenge can only be redeemed once.

```json
// Request
{
  "display_name": "liwoe",
  "pow_challenge": "<challenge from /v1/auth/challenge>",
  "pow_nonce": "142857"
}

// 201 Created
{
  "user_id": "550e8400-e29b-41d4-a716-446655440000",
  "display_name": "liwoe",
  "tag_code": "0420",
  "bearer_token": "<64-char hex token — store securely locally, never shown again>"
}
```
* `display_name`: 2..=24 characters, alphanumeric plus `_`, `-`, and space.
* Errors: `400` (bad name or invalid/expired/replayed PoW), `409` (tag collision), `429` (IP registration limit).

**Reference Python PoW Solver (stdlib only):**
```python
import hashlib

def solve_pow(challenge: str, difficulty_bits: int) -> str:
    if difficulty_bits == 0:
        return "0"
    full_bytes, rem_bits = divmod(difficulty_bits, 8)
    mask = (0xFF << (8 - rem_bits)) & 0xFF
    prefix = f"{challenge}:".encode()
    n = 0
    while True:
        nonce = str(n)
        digest = hashlib.sha256(prefix + nonce.encode()).digest()
        if all(b == 0 for b in digest[:full_bytes]) and (
            rem_bits == 0 or (digest[full_bytes] & mask) == 0
        ):
            return nonce
        n += 1
```

#### 3. Fetch Full Social State (Authenticated)
`GET /v1/social/state`

Optional header: `If-None-Match: "v12-2026-12-29"` -> returns `304 Not Modified` if unchanged.
```json
// 200 OK  (Header: ETag: "v12-2026-12-29")
{
  "user_id": "550e8400-e29b-41d4-a716-446655440000",
  "display_name": "liwoe",
  "tag_code": "0420",
  "state_version": 12,
  "gifts_sent_today": 2,
  "daily_gift_send_cap": 5,
  "friends": [
    {
      "user_id": "11111111-2222-3333-4444-555555555555",
      "display_name": "Alice",
      "tag_code": "1337",
      "streak_days": 14,
      "is_hyper_friend": false
    }
  ],
  "unclaimed_gifts": [
    {
      "gift_id": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
      "sender_id": "11111111-2222-3333-4444-555555555555",
      "utc_day": "2026-12-29",
      "created_at": "2026-12-29T10:15:00Z",
      "streak_expires_at": "2026-12-30T10:15:00Z"
    }
  ],
  "unclaimed_hyper_rewards": 0
}
```

#### 4. Create Friend Invite (Authenticated)
`POST /v1/friends/invite` (empty body)

```json
// 201 Created
{
  "invite_code": "K7M9P2X4Q8",
  "expires_at": "2026-12-30T14:30:00Z"
}
```
* Max **5 active invites** per user (`409` if exceeded). Expires after 24 hours.

#### 5. Redeem Friend Invite (Authenticated)
`POST /v1/friends/redeem`
```json
// Request
{ "invite_code": "K7M9P2X4Q8" }
```
* Returns `204 No Content`.
* Errors: `400` (malformed, expired, or own invite), `404` (not found), `409` (already redeemed, already friends, or either user hit 50 friends).

#### 6. Remove Friend (Authenticated)
`DELETE /v1/friends/{friend_id}`
* Returns `204 No Content` (`400` if self, `404` if not friends).

#### 7. Send Daily Gift (Authenticated)
`POST /v1/gifts/send`
```json
// Request
{ "recipient_id": "11111111-2222-3333-4444-555555555555" }

// 201 Created
{
  "gifts_sent_today": 3,
  "daily_gift_send_cap": 5,
  "streak_days": 15,
  "hyper_unlocked": false
}
```
* Errors: `400` (self), `403` (not friends), `409` (already sent to this friend today, or 5/day total send cap reached).
* If the recipient sent you a gift within the last 24 hours, sending back marks it reciprocated and advances/preserves the streak even before you open their gift.

#### 8. Claim All Pending Gifts (Authenticated)
`POST /v1/gifts/claim` (empty body)

Claims all unclaimed gifts in your inbox (no daily claim cap).
```json
// 200 OK
{
  "claimed": [
    {
      "gift_id": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
      "sender_id": "11111111-2222-3333-4444-555555555555",
      "reward": {},
      "new_streak": 15,
      "streak_broken": false,
      "hyper_unlocked": false
    }
  ]
}
```

#### 9. Claim Hyper-Friend Rewards (Authenticated)
`POST /v1/hyper/claim` (empty body)
```json
// 200 OK
{
  "rewards": [ {} ]
}
```

#### Error Responses
All application errors return `{ "error": "<reason>" }` with standard HTTP statuses (`400`, `401`, `403`, `404`, `409`, `429`, `500`). Requests missing `X-Ankimon-Client` or targeting unknown paths return an empty `404`.

---

## 4. Running Tests Locally

All tests run completely locally using an ephemeral in-memory (`tmpfs`) PostgreSQL container on port `5433` — nothing touches your system Postgres or the production server.

```bash
./scripts/test.sh
```

What `./scripts/test.sh` runs (identical to GitHub Actions CI):
1. Starts `docker-compose.test.yml` (`postgres:16-alpine` on `127.0.0.1:5433`) and waits until healthy.
2. `cargo fmt --check`
3. `cargo clippy --all-targets -- -D warnings`
4. `cargo test -- --nocapture` (runs unit tests + all `#[sqlx::test]` integration tests with an isolated DB per test).
5. Tears down and removes the test container automatically on exit.

### Running a Local Backend for Add-on Development
No `.env` file or Cloudflare token is needed locally.

**Option A — Docker (fastest, zero setup):**
```bash
docker compose up -d --build
python3 examples/api_walkthrough.py
```
The API is available at `http://127.0.0.1:8080` with `X-Ankimon-Client: dev-local` and `POW_DIFFICULTY_BITS=10`. Tear down with `docker compose down -v`.

**Option B — `cargo run` (fast Rust iteration):**
```bash
docker compose -f docker-compose.test.yml up -d --wait

DATABASE_URL="postgres://postgres:testpassword@127.0.0.1:5433/ankimon_test" \
TOKEN_PEPPER="local-dev-pepper" \
BIND_ADDR="127.0.0.1:8080" \
POW_DIFFICULTY_BITS=0 \
ANKIMON_CLIENT_HEADER="dev-local" \
cargo run
```
---

## 5. Pull Request Guidelines

Before opening a PR:
1. Run `cargo fmt` and `./scripts/test.sh` — CI rejects formatting diffs and Clippy warnings.
2. **Database changes:** Add new numbered files in `migrations/` (e.g. `0002_...sql`); do not edit already-deployed migrations in place.
3. **Concurrency safety:** Any transaction locking multiple `social_users` rows **must** use `lock_users_sorted` (ascending UUID order) to prevent PostgreSQL deadlocks.
4. **ETag consistency:** Any route mutating a friendship, streak, or gift must bump `state_version` for **every** affected user.
5. **Write an integration test:** Every new endpoint or bugfix should include a `#[sqlx::test(migrations = "./migrations")]` test in `tests/api_tests.rs`.
6. **Never commit secrets:** Keep `.env`, tunnel tokens, peppers, and passwords out of git.

