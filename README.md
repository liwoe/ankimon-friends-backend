<div align="center">

<img src="docs/assets/ankimon-logo.png" alt="Ankimon Logo" width="132" />

# Ankimon Friends Backend

Lightweight, zero-PII Rust + PostgreSQL social backend (`ankimon-api`) for [Ankimon](https://github.com/h0tp-ftw/ankimon) — powering trainer profiles, Buddy Pokémon, invite-only friendships, daily gifts with weighted server-side rewards, cumulative Friendship Tiers, Snapchat-style daily flames, and Lucky Friends / Lucky Trades.

<p>
  <img src="https://img.shields.io/badge/Backend-Rust%20%2B%20Axum-f38020" alt="Rust and Axum" />
  <img src="https://img.shields.io/badge/Database-PostgreSQL%2016-336791" alt="PostgreSQL 16" />
  <a href="https://github.com/h0tp-ftw/ankimon/issues/1511"><img src="https://img.shields.io/badge/Tracking-Ankimon%20%231511-3b82f6" alt="Ankimon Issue 1511" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPL--3.0-6366f1" alt="GPL-3.0 License" /></a>
</p>

<p>
  <a href="#quick-start"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/buttons/quick-start-dark.png" /><source media="(prefers-color-scheme: light)" srcset="docs/assets/buttons/quick-start-light.png" /><img src="docs/assets/buttons/quick-start-dark.png" alt="Quick Start" height="38" /></picture></a>&nbsp;
  <a href="#features"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/buttons/features-dark.png" /><source media="(prefers-color-scheme: light)" srcset="docs/assets/buttons/features-light.png" /><img src="docs/assets/buttons/features-dark.png" alt="Features" height="38" /></picture></a>&nbsp;
  <a href="#friendship-tiers--rewards"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/buttons/mechanics-dark.png" /><source media="(prefers-color-scheme: light)" srcset="docs/assets/buttons/mechanics-light.png" /><img src="docs/assets/buttons/mechanics-dark.png" alt="Mechanics" height="38" /></picture></a>&nbsp;
  <a href="#architecture"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/buttons/architecture-dark.png" /><source media="(prefers-color-scheme: light)" srcset="docs/assets/buttons/architecture-light.png" /><img src="docs/assets/buttons/architecture-dark.png" alt="Architecture" height="38" /></picture></a>&nbsp;
  <a href="#api-overview"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/buttons/api-dark.png" /><source media="(prefers-color-scheme: light)" srcset="docs/assets/buttons/api-light.png" /><img src="docs/assets/buttons/api-dark.png" alt="API" height="38" /></picture></a>&nbsp;
  <a href="https://github.com/h0tp-ftw/ankimon"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/buttons/ankimon-dark.png" /><source media="(prefers-color-scheme: light)" srcset="docs/assets/buttons/ankimon-light.png" /><img src="docs/assets/buttons/ankimon-dark.png" alt="Ankimon" height="38" /></picture></a>&nbsp;
  <a href="https://discord.gg/eY8jPHZw4z"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/buttons/discord-dark.png" /><source media="(prefers-color-scheme: light)" srcset="docs/assets/buttons/discord-light.png" /><img src="docs/assets/buttons/discord-dark.png" alt="Discord" height="38" /></picture></a>&nbsp;
  <a href="#contributing"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/buttons/contribute-dark.png" /><source media="(prefers-color-scheme: light)" srcset="docs/assets/buttons/contribute-light.png" /><img src="docs/assets/buttons/contribute-dark.png" alt="Contribute" height="38" /></picture></a>
</p>

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-light.png" />
  <img src="docs/assets/hero-dark.png" alt="Ankimon Friends Overview, Buddy Pokémon, Daily Flames, Cumulative Tiers, and Lucky Friends" width="100%" />
</picture>

<sub><b>Friends, Daily Flames, Cumulative Tiers, and Lucky Friends.</b> Switch your GitHub appearance to compare dark and light mode.</sub>

</div>

> **Production Endpoint:** `https://ankimon-backend.nozomi-home.art` *(Ankimon add-on clients only — run all development, demos, and tests locally).*
> **Contributor Guide:** See [`CONTRIBUTING.md`](./CONTRIBUTING.md).

---

## Features

- **Zero-PII Authentication:** No emails, passwords, or AnkiWeb credentials. Clients solve a quick SHA-256 Proof-of-Work challenge once on registration and store a 256-bit `Bearer` token locally; the server only stores `SHA-256(pepper ":" token)`.
- **Trainer Profiles (`PATCH /v1/profile`):** Rate-limited profile updates let trainers edit their display name, trainer sprite, and **Buddy Pokémon** (species, name, level, and shiny status). Accounts stay tied to the trainer's Ankimon save (no destructive delete endpoint).
- **Invite-Only Friendships:** Single-use, 24-hour Base32 invite codes (max **5 active invites** per user, max **50 friends**) prevent user enumeration and reject already-friended pairs without wasting invite codes.
- **Daily Gifts & Per-Friend Status:** Max **5 gifts sent per UTC day** (max 1 per friend per UTC day) with **unlimited claims**. `GET /v1/social/state` reports `gift_sent_today` on every friend so multi-device clients always know who has already received a gift today.
- **Cumulative Friendship Tiers + Daily Flames:** Cumulative `friendship_days` advance at most **+1 per UTC day** and **never reset** on missed days, unlocking permanent Pokémon GO-style tiers (**Good → Great → Ultra → Hyper**). Alongside them, Snapchat-style **`flame_days`** track consecutive daily gift exchanges (with `flame_at_risk` when you exchanged yesterday but not yet today) to reward coming back to study every day.
- **Server-Side Weighted Rewards & Lucky Trades:** Daily gifts, **Hyper-Friend** milestones, and **Lucky-Friend** bonuses roll structured JSON rewards on the server calibrated to Ankimon's economy. Already-sent `daily_gifts` survive unfriending while friendship-scoped Hyper/Lucky rewards cascade with the friendship; claimed rows are pruned after 30 days.
- **Bandwidth-Friendly Sync:** `GET /v1/social/state` emits `ETag: "v<state_version>-<YYYY-MM-DD>"` and returns `304 Not Modified` when nothing changed.

---

## Friendship Tiers, Daily Flames & Rewards

Each friend pair earns at most **+1 cumulative `friendship_days`** per UTC day (on claiming a gift or reciprocating an unclaimed gift). Cumulative tier progress never resets if you miss a day.

In parallel, **`flame_days`** tracks your consecutive daily exchange streak:
- Exchanges on back-to-back UTC days grow `flame_days` by `+1`.
- If you exchanged yesterday but haven't exchanged yet today, `GET /v1/social/state` sets `flame_at_risk: true` so the client can show a warning indicator before UTC midnight.
- Missing a full UTC day resets `flame_days` back to `0` (`1` on the next exchange) without touching your cumulative `friendship_days` or tier.

Reward tables are calibrated for **~5 gifts received/day** against Ankimon's **400-coin daily study cap** and Mart prices — Pokédollar drops roll a random amount inside a range, keeping daily gift income a fun bonus (~50–105¥/day average cash) while unlocking rare item hits at higher tiers:

| Tier | `friendship_tier` | Cumulative Days | Common / Uncommon Drops | Rare / Jackpot Odds |
| --- | --- | --- | --- | --- |
| **Good Friend** | `good` | `1–6` | **10–25¥** (45%), Oran Berry (28%), **25–45¥** (14%), Poké Ball (8%) | Potion (5%) |
| **Great Friend** | `great` | `7–29` | **15–35¥** (40%), Oran Berry (22%), Sitrus Berry (16%), Poké Ball (10%), Potion (7%) | Great Ball (3%), Super Potion (2%) |
| **Ultra Friend** | `ultra` | `30–99` | **25–55¥** (40%), Sitrus Berry (22%), Poké Ball (15%), Potion (10%), Great Ball (6%) | Super Potion (3.5%), Ultra Ball (2%), Hyper Potion (1%), **Rare Candy (0.5%)** |
| **Hyper Friend** | `hyper` | `100+` | **35–75¥** (38%), Sitrus Berry (20%), Poké Ball (14%), Great Ball (10%), Super Potion (7%) | Ultra Ball (5%), Hyper Potion (3%), Revive (2%), **Rare Candy (1%)** |

- **Hyper-Friend One-Time Milestone (`100` days):** Unlocks a one-time bundle of **1× Master Ball + 200–350¥** for both trainers, plus **Lucky Friends** eligibility.

### Lucky Friends & Lucky Trades

Once two trainers reach **Hyper Friend** (`100+` days), their first daily exchange on a new UTC day rolls a **5%** chance (`DEFAULT_LUCKY_CHANCE_BPS = 500` in `src/logic.rs`) to become **Lucky Friends**:

- Both trainers see `is_lucky_friend: true` and receive an unclaimed reward in `POST /v1/lucky/claim`: a **Lucky Charm / Lucky Trade** boost (`lucky_trade: true`, `iv_floor: 12`, `xp_multiplier: 1.5`) plus **1× Ultra Ball** and **50–100¥**.
- Once both friends have claimed their Lucky reward, `is_lucky_friend` resets so the pair can become Lucky Friends again on a future day.
- Already-sent `daily_gifts` survive unfriending (`ON DELETE CASCADE` applies only to friendship-scoped `hyper_friend_rewards` and `lucky_friend_rewards`), and claimed rows are pruned cleanly 30 days later.

---

## Architecture

<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/architecture-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/architecture-light.png" />
    <img src="docs/assets/architecture-dark.png" alt="Ankimon Friends Backend Request and Security Pipeline" width="100%" />
  </picture>
  <sub><b>Request &amp; Security Pipeline.</b> Stealth client header filtering, DDoS-bounded IP &amp; user rate limiters, and deadlock-free sorted UUID locking in PostgreSQL 16.</sub>
</div>

<br />

- **DDoS-Safe Rate Limiting & Memory Guardrail:** Enforces **120 req/min** per IP (pre-auth), **60 req/min** per authenticated `user_id` (`src/auth.rs`), **5 req/hour** per IP on registration, and **15 req/10 min** per user on `PATCH /v1/profile`. Each in-memory limiter enforces a strict **50,000 simultaneous unique-key ceiling** per window (pruning expired entries and failing closed if saturated) so spoofed/distributed floods cannot OOM the host.
- **Deadlock-Free Transactions:** Every multi-user transaction acquires `social_users` row locks in canonical ascending UUID order before touching `friend_invites`, `friendships`, or `daily_gifts`.
- **Batched Maintenance & Automatic Reward Expiry:** Hourly background maintenance prunes expired invites (`>7d`), daily gifts & Lucky-Friend rewards (claimed or unclaimed `>30d`, clearing stale Lucky flags so pairs can roll again), and Hyper-Friend milestone rewards (claimed `>30d` or unclaimed `>90d`) in bounded 500-row batches so Postgres never holds long table locks.

---

## Quick Start

### 1. Check Prerequisites (Rust + Docker)

```bash
chmod +x scripts/setup.sh scripts/test.sh
./scripts/setup.sh
```

*(Alternatively, open this repo in VS Code Dev Containers or GitHub Codespaces — `.devcontainer/devcontainer.json` preconfigures everything.)*

### 2. Run the Full Local Integration Test Suite

Spins up an ephemeral, RAM-only PostgreSQL container on port `5433`, checks `rustfmt` and `clippy -D warnings`, runs all unit and `#[sqlx::test]` integration tests, and cleans up automatically:

```bash
./scripts/test.sh
```

### 3. Run Locally & Execute the Python Walkthrough

No `.env` file or Cloudflare token is needed for local development:

```bash
# Starts Postgres + ankimon-api on http://127.0.0.1:8080 (client header: dev-local)
docker compose up -d --build

# Run the zero-dependency Python walkthrough against your local server
python3 examples/api_walkthrough.py

# Stop and wipe local dev data when finished
docker compose down -v
```

---

## API Overview

All `/v1/*` requests must include:

- `User-Agent: Ankimon-Addon/1.0` *(avoid default `Python-urllib/...`)*
- `X-Ankimon-Client: <value>` *(missing or mismatched header returns an empty `404`)*
- `Authorization: Bearer <64-char-hex-token>` *(required on all routes except `/v1/auth/*`)*

| Method | Endpoint | Auth | Purpose | Success |
| --- | --- | --- | --- | --- |
| `GET` | `/v1/auth/challenge` | No | Fetch 120s HMAC-signed PoW challenge | `200 OK` |
| `POST` | `/v1/auth/register` | No | Solve PoW & create trainer account | `201 Created` |
| `PATCH` | `/v1/profile` | Bearer | Update display name, sprite, or Buddy Pokémon *(rate-limited)* | `200 OK` |
| `GET` | `/v1/social/state` | Bearer | Fetch profile, friends, tiers, daily flames, `gift_sent_today`, pending gifts & rewards (`ETag`) | `200 OK` / `304` |
| `POST` | `/v1/friends/invite` | Bearer | Create 24h single-use invite code (max 5 active) | `201 Created` |
| `POST` | `/v1/friends/redeem` | Bearer | Redeem invite code to become friends (max 50 friends) | `204 No Content` |
| `DELETE` | `/v1/friends/{friend_id}` | Bearer | Remove a friendship *(pending `daily_gifts` survive; friendship rewards cascade)* | `204 No Content` |
| `POST` | `/v1/gifts/send` | Bearer | Send daily gift with server-rolled loot (max 5/day, 1/friend/day) | `201 Created` |
| `POST` | `/v1/gifts/claim` | Bearer | Claim all pending gifts (unlimited claims, advances tiers, flames & Lucky rolls) | `200 OK` |
| `POST` | `/v1/hyper/claim` | Bearer | Claim unlocked 100-day Hyper-Friend reward bundles | `200 OK` |
| `POST` | `/v1/lucky/claim` | Bearer | Claim unlocked Lucky-Friend / Lucky-Trade bundles | `200 OK` |

> `GET /health` is container-internal for Docker `HEALTHCHECK` and returns a bare `404` if reached through a proxy header (`TRUSTED_IP_HEADER`).

<details>
<summary><b>Sample <code>PATCH /v1/profile</code> &amp; <code>GET /v1/social/state</code> Payloads</b></summary>

<br />

```json
// PATCH /v1/profile
{
  "display_name": "Morganite",
  "trainer_sprite": "red-gen3",
  "buddy_pokemon": {
    "species_id": 197,
    "name": "Umbreon",
    "shiny": true,
    "level": 64
  }
}
```

```json
// Friend entry inside GET /v1/social/state
{
  "user_id": "11111111-2222-3333-4444-555555555555",
  "display_name": "Alice",
  "tag_code": "1337",
  "trainer_sprite": "red-gen3",
  "buddy_pokemon": { "species_id": 197, "name": "Umbreon", "shiny": true, "level": 64 },
  "streak_days": 104,
  "friendship_days": 104,
  "friendship_tier": "hyper",
  "flame_days": 19,
  "flame_at_risk": false,
  "is_hyper_friend": true,
  "is_lucky_friend": true,
  "gift_sent_today": false
}
```

</details>

---

## Self-Hosting (Docker Compose + Cloudflare Tunnel)

1. Copy `.env.example` to `.env` and fill in generated secrets (`chmod 600 .env`). Keeping `COMPOSE_FILE=docker-compose.yml:docker-compose.prod.yml` in `.env` enables `cloudflared` and cleanly resets (`!reset []`) the local host port binding.
2. Create a Cloudflare Tunnel routing your API hostname to `http://ankimon-api:8080`, and disable **Browser Integrity Check** on that hostname via a Cloudflare Configuration Rule so Python clients are never blocked with `1010`.
3. Run the pre-deploy test suite and build/start the isolated stack:

```bash
./scripts/deploy.sh
```

*(Runs `./scripts/test.sh` against an ephemeral Postgres container and only runs `docker compose up -d --build` if all checks pass. GitHub Actions CI also runs the full test suite plus a live Docker container smoke test on every push, PR, and release tag.)*

| Environment Variable | Default | Description |
| --- | --- | --- |
| `DATABASE_URL` | *(required)* | PostgreSQL connection URL |
| `TOKEN_PEPPER` | *(required)* | Server-side secret pepper for token hashing & PoW HMACs |
| `BIND_ADDR` | `127.0.0.1:8080` | Bind address (`0.0.0.0:8080` inside Docker) |
| `RUST_LOG` | `info` | `tracing` log filter |
| `TRUSTED_IP_HEADER` | *(none)* | Reverse proxy IP header (`CF-Connecting-IP` behind Cloudflare) |
| `POW_DIFFICULTY_BITS` | `18` | Leading zero bits required for registration (`0` disables PoW) |
| `ANKIMON_CLIENT_HEADER` | *(none)* | Expected `X-Ankimon-Client` value (`404` on mismatch) |

---

## Contributing

Contributions are welcome! Read [`CONTRIBUTING.md`](./CONTRIBUTING.md) for full endpoint contracts, lock-ordering rules, migration guidelines, and PR checklists. Always run `./scripts/test.sh` before opening a Pull Request.

---

## License

This project is licensed under the [GNU General Public License v3.0](LICENSE).

Pokémon and Pokémon character names are trademarks of Nintendo, Creatures Inc., and GAME FREAK inc. Ankimon is a fan-made, non-commercial open-source project and is not affiliated with Nintendo, The Pokémon Company, or Anki.
