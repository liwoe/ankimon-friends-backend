#!/usr/bin/env python3
"""
End-to-end Ankimon Friends API walkthrough (Python 3 standard library only).

Demonstrates every public /v1/* endpoint using two demo trainers (Alice & Bob):
  1. Stealth check (missing X-Ankimon-Client header -> bare 404)
  2. GET  /v1/auth/challenge + PoW solver
  3. POST /v1/auth/register
  4. GET  /v1/social/state + ETag / If-None-Match (304 Not Modified)
  5. POST /v1/friends/invite
  6. POST /v1/friends/redeem
  7. POST /v1/gifts/send
  8. POST /v1/gifts/claim
  9. POST /v1/hyper/claim
 10. DELETE /v1/friends/{friend_id}

Usage (against a local dev server):
  python3 examples/api_walkthrough.py

Optional environment variables:
  API_URL                Base URL (default: http://127.0.0.1:8080)
  ANKIMON_CLIENT_HEADER  Value for X-Ankimon-Client (default: dev-local)
"""

from __future__ import annotations

import hashlib
import json
import os
import sys
import time
import urllib.error
import urllib.request
from typing import Any

API_URL = os.environ.get("API_URL", "http://127.0.0.1:8080").rstrip("/")
CLIENT_HEADER = os.environ.get("ANKIMON_CLIENT_HEADER", "dev-local")
USER_AGENT = "Ankimon-Addon/1.0"


def api_request(
    method: str,
    path: str,
    *,
    token: str | None = None,
    payload: dict[str, Any] | None = None,
    if_none_match: str | None = None,
    include_client_header: bool = True,
) -> tuple[int, dict[str, str], Any]:
    headers: dict[str, str] = {"User-Agent": USER_AGENT}
    if include_client_header and CLIENT_HEADER:
        headers["X-Ankimon-Client"] = CLIENT_HEADER
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if if_none_match:
        headers["If-None-Match"] = if_none_match

    body: bytes | None = None
    if payload is not None:
        headers["Content-Type"] = "application/json"
        body = json.dumps(payload).encode("utf-8")

    req = urllib.request.Request(f"{API_URL}{path}", data=body, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            raw = resp.read()
            parsed = json.loads(raw.decode("utf-8")) if raw else None
            return resp.status, {k.lower(): v for k, v in resp.headers.items()}, parsed
    except urllib.error.HTTPError as err:
        raw = err.read()
        try:
            parsed = json.loads(raw.decode("utf-8")) if raw else None
        except json.JSONDecodeError:
            parsed = raw.decode("utf-8", errors="replace")
        return err.code, {k.lower(): v for k, v in err.headers.items()}, parsed


def solve_pow(challenge: str, difficulty_bits: int) -> str:
    """Find a nonce such that SHA-256('{challenge}:{nonce}') starts with difficulty_bits zero bits."""
    if difficulty_bits == 0:
        return "0"
    full_bytes, rem_bits = divmod(difficulty_bits, 8)
    mask = (0xFF << (8 - rem_bits)) & 0xFF
    prefix = f"{challenge}:".encode("utf-8")

    nonce_int = 0
    while True:
        nonce = str(nonce_int)
        digest = hashlib.sha256(prefix + nonce.encode("utf-8")).digest()
        if all(b == 0 for b in digest[:full_bytes]) and (
            rem_bits == 0 or (digest[full_bytes] & mask) == 0
        ):
            return nonce
        nonce_int += 1


def pp(obj: Any) -> str:
    return json.dumps(obj, indent=2)


def register_trainer(display_name: str) -> dict[str, Any]:
    st, _, ch = api_request("GET", "/v1/auth/challenge")
    assert st == 200, f"GET /v1/auth/challenge failed: {st} {ch}"
    bits = ch["difficulty_bits"]
    print(f"[{display_name}] GET  /v1/auth/challenge -> {st} (difficulty={bits} bits)")

    t0 = time.monotonic()
    nonce = solve_pow(ch["challenge"], bits)
    elapsed_ms = int((time.monotonic() - t0) * 1000)
    print(f"[{display_name}] Solved PoW in {elapsed_ms}ms (nonce={nonce})")

    st, _, reg = api_request(
        "POST",
        "/v1/auth/register",
        payload={
            "display_name": display_name,
            "pow_challenge": ch["challenge"],
            "pow_nonce": nonce,
        },
    )
    assert st == 201, f"POST /v1/auth/register failed: {st} {reg}"

    redacted = {**reg, "bearer_token": "<redacted-64-char-hex>"}
    print(f"[{display_name}] POST /v1/auth/register -> {st}\n{pp(redacted)}")
    return reg


def main() -> int:
    if not API_URL.startswith(("http://127.0.0.1", "http://localhost")):
        print(
            f"Refusing to run demo against non-local URL ({API_URL}).\n"
            "Run against a local dev server or set ALLOW_REMOTE_DEMO=1 if you own the staging host.",
            file=sys.stderr,
        )
        if os.environ.get("ALLOW_REMOTE_DEMO") != "1":
            return 1

    print(f"Target API: {API_URL}\n")

    # 0. Optional stealth header verification
    st_no_hdr, _, _ = api_request("GET", "/v1/auth/challenge", include_client_header=False)
    print(f"[Stealth] GET /v1/auth/challenge (without X-Ankimon-Client) -> {st_no_hdr}")

    # 1. Register Alice & Bob
    print("\n=== 1. Register Alice & Bob (GET /v1/auth/challenge -> POST /v1/auth/register) ===")
    alice = register_trainer("Alice")
    bob = register_trainer("Bob")

    alice_id, alice_tok = alice["user_id"], alice["bearer_token"]
    bob_id, bob_tok = bob["user_id"], bob["bearer_token"]

    # 2. ETag caching check
    print("\n=== 2. ETag Caching (GET /v1/social/state + If-None-Match) ===")
    st, hdrs, _ = api_request("GET", "/v1/social/state", token=bob_tok)
    assert st == 200
    bob_etag = hdrs["etag"]
    print(f"[Bob]   GET  /v1/social/state -> {st} | ETag: {bob_etag}")

    st_304, _, _ = api_request("GET", "/v1/social/state", token=bob_tok, if_none_match=bob_etag)
    assert st_304 == 304, f"Expected 304 Not Modified, got {st_304}"
    print(f"[Bob]   GET  /v1/social/state (If-None-Match: {bob_etag}) -> {st_304} Not Modified")

    # 3. Create & redeem friend invite
    print("\n=== 3. Friend Invite & Redeem ===")
    st, _, inv = api_request("POST", "/v1/friends/invite", token=alice_tok)
    assert st == 201, f"create_invite failed: {st} {inv}"
    print(f"[Alice] POST /v1/friends/invite -> {st}\n{pp(inv)}")

    st, _, err = api_request(
        "POST",
        "/v1/friends/redeem",
        token=bob_tok,
        payload={"invite_code": inv["invite_code"]},
    )
    assert st == 204, f"redeem_invite failed: {st} {err}"
    print(f"[Bob]   POST /v1/friends/redeem -> {st} No Content")

    # 4. Send gift & claim gift
    print("\n=== 4. Send Gift & Claim Gift ===")
    st, _, sent = api_request(
        "POST",
        "/v1/gifts/send",
        token=alice_tok,
        payload={"recipient_id": bob_id},
    )
    assert st == 201, f"send_gift failed: {st} {sent}"
    print(f"[Alice] POST /v1/gifts/send -> {st}\n{pp(sent)}")

    st, _, claimed = api_request("POST", "/v1/gifts/claim", token=bob_tok)
    assert st == 200, f"claim_all_gifts failed: {st} {claimed}"
    print(f"[Bob]   POST /v1/gifts/claim -> {st}\n{pp(claimed)}")

    # 5. Update profile (trainer sprite & buddy Pokemon), fetch updated state & check hyper/lucky rewards
    print("\n=== 5. Update Profile, Check State & Hyper/Lucky Rewards ===")
    st, _, prof = api_request(
        "PATCH",
        "/v1/profile",
        token=alice_tok,
        payload={
            "trainer_sprite": "red-gen3",
            "buddy_pokemon": {"species_id": 197, "name": "Umbreon", "shiny": True, "level": 64},
        },
    )
    assert st == 200, f"update_profile failed: {st} {prof}"
    print(f"[Alice] PATCH /v1/profile -> {st}\n{pp(prof)}")

    st, alice_hdrs, alice_state = api_request("GET", "/v1/social/state", token=alice_tok)
    assert st == 200
    print(
        f"[Alice] GET  /v1/social/state -> {st} | ETag: {alice_hdrs['etag']}\n"
        f"{pp(alice_state)}"
    )

    st, _, hyper = api_request("POST", "/v1/hyper/claim", token=alice_tok)
    assert st == 200
    print(f"[Alice] POST /v1/hyper/claim -> {st} {json.dumps(hyper)}")

    st, _, lucky = api_request("POST", "/v1/lucky/claim", token=alice_tok)
    assert st == 200
    print(f"[Alice] POST /v1/lucky/claim -> {st} {json.dumps(lucky)}")

    # 6. Unfriend
    print(f"\n=== 6. Remove Friend (DELETE /v1/friends/{bob_id}) ===")
    st, _, err = api_request("DELETE", f"/v1/friends/{bob_id}", token=alice_tok)
    assert st == 204, f"remove_friend failed: {st} {err}"
    print(f"[Alice] DELETE /v1/friends/{bob_id} -> {st} No Content")

    print("\nWalkthrough completed successfully!")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
