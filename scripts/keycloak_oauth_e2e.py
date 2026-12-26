#!/usr/bin/env python3
"""End-to-end OAuth 2.1 Authorization Code + PKCE (S256), JWT RS256, RFC 9728 PRM test against Keycloak + MemTrace.

Supports:
  --only-keycloak   Prepare isolated realm in the target Keycloak and verify real auth-code+PKCE token issuance
                    (and PKCE verifier enforcement / wrong-aud client claims) without requiring MemTrace to run.
  full (default)    Prepare realm (unless --skip-prepare), write MemTrace TOML (--toml-out) and/or verify a running
                    MemTrace server (--memtrace-url) using real Keycloak-issued RS256 access tokens:
                      - 401 challenge with resource_metadata URL when unauthenticated
                      - RFC 9728 PRM JSON and OIDC discovery alignment
                      - real login-form authorization code + S256 PKCE exchange for two distinct Keycloak users
                      - RS256 signature verified by MemTrace via Keycloak JWKS URL (incl. scope='openid memory:read' read-only token)
                      - PKCE wrong verifier rejected by Keycloak (invalid_grant)
                      - wrong audience client token rejected by MemTrace (401)
                      - cross-user MountProfile URL mounting + [经历来源] provenance banner + stdio --proxy with OAuth Bearer

Safety: intended for a dedicated test Keycloak instance (e.g. a temporary local container). Never modify production realms;
all realm operations are scoped to --realm (default memtrace-batchc), which is deleted and recreated on prepare.
"""
import argparse
import base64
import hashlib
import html
import json
import re
import secrets
import time
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import parse_qs, urlparse

import httpx

ALL_SCOPES = ["memory:read", "memory:write", "memory:policy", "memory:export", "memory:grant", "memory:erase", "memory:admin"]
DEFAULT_SCOPES = ["memory:read", "memory:write", "memory:policy"]
REDIRECT_URI = "http://127.0.0.1:18799/callback"
PKCE_CLIENT_ID = "memtrace-pkce-agent"
WRONG_AUD_CLIENT_ID = "memtrace-wrong-aud"


def b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).decode("ascii").rstrip("=")


def decode_jwt_claims(jwt: str) -> dict:
    part = jwt.split(".")[1]
    part += "=" * (-len(part) % 4)
    return json.loads(base64.urlsafe_b64decode(part))


def decode_jwt_header(jwt: str) -> dict:
    part = jwt.split(".")[0]
    part += "=" * (-len(part) % 4)
    return json.loads(base64.urlsafe_b64decode(part))


def toml_str(v: str) -> str:
    return json.dumps(v, ensure_ascii=False)


def admin_session(kc_url: str, admin_user: str, admin_password: str) -> httpx.Client:
    c = httpx.Client(timeout=httpx.Timeout(30.0, connect=10.0), trust_env=False, follow_redirects=False)
    r = c.post(
        f"{kc_url.rstrip('/')}/realms/master/protocol/openid-connect/token",
        data={"grant_type": "password", "client_id": "admin-cli", "username": admin_user, "password": admin_password},
    )
    if r.status_code != 200:
        raise RuntimeError(f"Keycloak admin token failed {r.status_code}: {r.text[:300]}")
    c.headers.update({"Authorization": f"Bearer {r.json()['access_token']}"})
    return c


def client_payloads(resource_aud: str) -> list[dict]:
    return [
        {
            "clientId": PKCE_CLIENT_ID,
            "name": "MemTrace PKCE Agent Client",
            "enabled": True,
            "publicClient": True,
            "standardFlowEnabled": True,
            "directAccessGrantsEnabled": False,
            "serviceAccountsEnabled": False,
            "protocol": "openid-connect",
            "redirectUris": [REDIRECT_URI],
            "attributes": {"pkce.code.challenge.method": "S256"},
            "protocolMappers": [
                {
                    "name": "memtrace-resource-audience",
                    "protocol": "openid-connect",
                    "protocolMapper": "oidc-audience-mapper",
                    "config": {
                        "included.custom.audience": resource_aud,
                        "access.token.claim": "true",
                        "id.token.claim": "false",
                    },
                }
            ],
        },
        {
            "clientId": WRONG_AUD_CLIENT_ID,
            "name": "Wrong Audience Client (negative test)",
            "enabled": True,
            "publicClient": True,
            "standardFlowEnabled": True,
            "directAccessGrantsEnabled": False,
            "serviceAccountsEnabled": False,
            "protocol": "openid-connect",
            "redirectUris": [REDIRECT_URI],
            "attributes": {"pkce.code.challenge.method": "S256"},
            "protocolMappers": [],
        },
    ]


def user_payloads(alpha_password: str, beta_password: str) -> list[dict]:
    return [
        {
            "username": "agent-alpha-owner",
            "firstName": "AlphaAgent",
            "lastName": "MemTraceTest",
            "enabled": True,
            "emailVerified": True,
            "email": "alpha-agent@memtrace.test",
            "requiredActions": [],
            "credentials": [{"type": "password", "value": alpha_password, "temporary": False}],
        },
        {
            "username": "agent-beta-mounter",
            "firstName": "BetaAgent",
            "lastName": "MemTraceTest",
            "enabled": True,
            "emailVerified": True,
            "email": "beta-agent@memtrace.test",
            "requiredActions": [],
            "credentials": [{"type": "password", "value": beta_password, "temporary": False}],
        },
    ]


def prepare_realm(kc_url: str, admin_user: str, admin_password: str, realm: str, resource_aud: str, alpha_pw: str, beta_pw: str) -> dict:
    c = admin_session(kc_url, admin_user, admin_password)
    base = kc_url.rstrip("/")
    r_del = c.delete(f"{base}/admin/realms/{realm}")
    del_status = r_del.status_code
    if del_status not in (204, 404):
        raise RuntimeError(f"delete old test realm returned {del_status}: {r_del.text[:200]}")
    time.sleep(1)

    r = c.post(f"{base}/admin/realms", json={"realm": realm, "enabled": True, "sslRequired": "none"})
    if r.status_code not in (201, 204):
        raise RuntimeError(f"create realm failed {r.status_code}: {r.text[:600]}")

    for sc in ALL_SCOPES:
        rs = c.post(f"{base}/admin/realms/{realm}/client-scopes", json={
            "name": sc, "protocol": "openid-connect",
            "attributes": {"include.in.token.scope": "true", "display.on.consent.screen": "false"},
        })
        if rs.status_code not in (201, 204):
            raise RuntimeError(f"create client scope {sc} failed {rs.status_code}: {rs.text[:300]}")

    scopes_rep = c.get(f"{base}/admin/realms/{realm}/client-scopes").json()
    scope_map = {s["name"]: s["id"] for s in scopes_rep}
    assert "basic" in scope_map, f"built-in basic client scope (carrying sub mapper) must exist: {list(scope_map)}"

    client_ids = {}
    for cp in client_payloads(resource_aud):
        rc = c.post(f"{base}/admin/realms/{realm}/clients", json=cp)
        if rc.status_code not in (201, 204):
            raise RuntimeError(f"create client {cp['clientId']} failed {rc.status_code}: {rc.text[:300]}")
        loc = rc.headers.get("Location", "")
        internal_id = loc.rstrip("/").split("/")[-1]
        if not internal_id:
            found = c.get(f"{base}/admin/realms/{realm}/clients", params={"clientId": cp["clientId"]}).json()
            internal_id = found[0]["id"]
        client_ids[cp["clientId"]] = internal_id

    for sc in ALL_SCOPES:
        rb = c.put(f"{base}/admin/realms/{realm}/clients/{client_ids[PKCE_CLIENT_ID]}/optional-client-scopes/{scope_map[sc]}")
        if rb.status_code not in (204, 409):
            raise RuntimeError(f"bind optional scope {sc} failed {rb.status_code}: {rb.text[:200]}")

    rb_wrong = c.put(f"{base}/admin/realms/{realm}/clients/{client_ids[WRONG_AUD_CLIENT_ID]}/default-client-scopes/{scope_map['memory:read']}")
    if rb_wrong.status_code not in (204, 409):
        raise RuntimeError(f"bind wrong-aud memory:read failed {rb_wrong.status_code}")

    for up in user_payloads(alpha_pw, beta_pw):
        ru = c.post(f"{base}/admin/realms/{realm}/users", json=up)
        if ru.status_code not in (201, 204):
            raise RuntimeError(f"create user {up['username']} failed {ru.status_code}: {ru.text[:300]}")

    cid = client_ids[PKCE_CLIENT_ID]
    client_detail = c.get(f"{base}/admin/realms/{realm}/clients/{cid}").json()
    assert client_detail.get("publicClient") is True
    assert client_detail.get("directAccessGrantsEnabled") is False, "password grant must be disabled"
    assert client_detail.get("attributes", {}).get("pkce.code.challenge.method") == "S256"
    assigned_defaults = c.get(f"{base}/admin/realms/{realm}/clients/{cid}/default-client-scopes").json()
    assigned_default_names = sorted(s["name"] for s in assigned_defaults)
    assert "basic" in assigned_default_names, f"basic scope must be default on client: {assigned_default_names}"
    assigned_optional = c.get(f"{base}/admin/realms/{realm}/clients/{cid}/optional-client-scopes").json()
    assigned_optional_names = sorted(s["name"] for s in assigned_optional)
    for sc in ALL_SCOPES:
        assert sc in assigned_optional_names and sc not in assigned_default_names, f"{sc} must be optional (down-scopable), not forced default: opt={assigned_optional_names} def={assigned_default_names}"
    mappers = client_detail.get("protocolMappers", [])
    assert any(m.get("protocolMapper") == "oidc-audience-mapper" and m.get("config", {}).get("included.custom.audience") == resource_aud for m in mappers), f"audience mapper missing: {mappers}"

    disc = httpx.get(f"{base}/realms/{realm}/.well-known/openid-configuration", timeout=15, trust_env=False).json()
    assert "S256" in disc.get("code_challenge_methods_supported", []), f"discovery missing S256: {disc}"
    out = {
        "realm": realm,
        "deleted_existing_status": del_status,
        "issuer": disc["issuer"],
        "jwks_uri": disc["jwks_uri"],
        "authorization_endpoint": disc["authorization_endpoint"],
        "token_endpoint": disc["token_endpoint"],
        "code_challenge_methods_supported": disc.get("code_challenge_methods_supported"),
        "client_scopes_created": [s for s in sorted(scope_map) if s.startswith("memory:")],
        "assigned_default_scopes_on_pkce_client": assigned_default_names,
        "assigned_optional_scopes_on_pkce_client": assigned_optional_names,
        "memory_scopes_optional_for_oauth_downscoping": True,
        "pkce_client_id_internal_uuid": cid,
        "client_public_only_no_password_grant_verified": True,
        "pkce_s256_enforced_on_client_attribute": True,
    }
    c.close()
    return out


def pkce_authorization_code(kc_url: str, realm: str, client_id: str, username: str, password: str, scope: str) -> tuple[str, str]:
    verifier = b64url(secrets.token_bytes(32))
    challenge = b64url(hashlib.sha256(verifier.encode("ascii")).digest())
    state = secrets.token_urlsafe(16)
    redirect = REDIRECT_URI
    with httpx.Client(timeout=httpx.Timeout(30.0, connect=10.0), trust_env=False, follow_redirects=False) as c:
        r1 = c.get(
            f"{kc_url.rstrip('/')}/realms/{realm}/protocol/openid-connect/auth",
            params={
                "response_type": "code", "client_id": client_id, "redirect_uri": redirect,
                "scope": scope, "state": state, "code_challenge": challenge, "code_challenge_method": "S256",
            },
        )
        if r1.status_code != 200:
            raise RuntimeError(f"auth page expected 200 login form, got {r1.status_code} Location={r1.headers.get('location')}: {r1.text[:300]}")
        m = re.search(r'<form[^>]+action="([^"]+)"', r1.text)
        if not m:
            raise RuntimeError(f"login form action not found in HTML: {r1.text[:500]}")
        form_action = html.unescape(m.group(1))
        form_data = {"username": username, "password": password}
        mc = re.search(r'name="credentialId"[^>]*value="([^"]*)"', r1.text)
        if mc:
            form_data["credentialId"] = html.unescape(mc.group(1))
        r2 = c.post(form_action, data=form_data)
        if r2.status_code not in (302, 303):
            raise RuntimeError(f"login submit expected 302 redirect with code, got {r2.status_code}: {r2.text[:300]}")
        loc = r2.headers.get("Location", "")
        q = parse_qs(urlparse(loc).query)
        if "code" not in q:
            raise RuntimeError(f"redirect Location lacks authorization code: {loc[:200]}")
        if q.get("state", [None])[0] != state:
            raise RuntimeError("OAuth state mismatch on redirect")
        return q["code"][0], verifier


def exchange_authorization_code(kc_url: str, realm: str, client_id: str, code: str, verifier: str) -> httpx.Response:
    return httpx.post(
        f"{kc_url.rstrip('/')}/realms/{realm}/protocol/openid-connect/token",
        data={
            "grant_type": "authorization_code",
            "client_id": client_id,
            "code": code,
            "redirect_uri": REDIRECT_URI,
            "code_verifier": verifier,
        },
        timeout=httpx.Timeout(30.0, connect=10.0),
        trust_env=False,
    )


def auth_code_pkce_token(kc_url: str, realm: str, client_id: str, username: str, password: str, scope: str) -> tuple[str, dict]:
    code, verifier = pkce_authorization_code(kc_url, realm, client_id, username, password, scope)
    r3 = exchange_authorization_code(kc_url, realm, client_id, code, verifier)
    if r3.status_code != 200:
        raise RuntimeError(f"token exchange failed {r3.status_code}: {r3.text[:300]}")
    return r3.json()["access_token"], r3.json()


def mcp_rpc(client: httpx.Client, url: str, token: str | None, body: dict, pv: str = "2025-11-25") -> httpx.Response:
    headers = {"Accept": "application/json, text/event-stream", "Content-Type": "application/json", "MCP-Protocol-Version": pv}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    return client.post(url, headers=headers, json=body)


def parse_mcp_response(r: httpx.Response) -> dict:
    txt = r.text.strip()
    if txt.startswith("{"):
        return json.loads(txt)
    last = {}
    for line in txt.splitlines():
        if line.startswith("data:"):
            last = json.loads(line[5:].strip())
    return last


def write_toml_config(path: Path, args, issuer: str, jwks_url: str) -> None:
    import ipaddress
    def is_loopback(u: str | None) -> bool:
        if not u:
            return False
        host = urlparse(u).hostname or ""
        if host.lower() == "localhost":
            return True
        try:
            return ipaddress.ip_address(host).is_loopback
        except ValueError:
            return False

    emb_url = args.embedding_url or ""
    res_local_only = is_loopback(emb_url) or not emb_url
    lines = [
        f"database_url = {toml_str(args.database_url)}",
        f'listen = "0.0.0.0:8765"',
        f"public_base_url = {toml_str(args.memtrace_url)}",
        f"local_bearer_token = {toml_str(args.owner_token)}",
        "allow_loopback_anonymous = false",
        f"data_dir = {toml_str(args.data_dir)}",
        f"data_residency_local_only = {'true' if res_local_only else 'false'}",
        f"extracted_wait_ms = {args.extracted_wait_ms}",
        "job_lease_seconds = 180",
        f"enable_worker = {'true' if args.enable_worker else 'false'}",
        f"worker_poll_ms = 400",
        f"hnsw_ef_search = 256",
        f"max_partial_hnsw_indexes = 256",
        f'origin_namespace = {toml_str(args.origin_namespace)}',
        f'allowed_hosts_extra = {json.dumps(["127.0.0.1", "localhost", "mt-c-server", "mt-c-server-imported", "host.docker.internal"])}',
        f"allow_unsigned_import = false",
    ]
    if args.signing_private_key_file:
        lines.append(f"signing_private_key_file = {toml_str(args.signing_private_key_file)}")
    if args.trusted_public_key_pem_file:
        pub_pem = Path(args.trusted_public_key_pem_file).read_text(encoding="utf-8")
        lines.append(f"trusted_public_keys_pem = [{toml_str(pub_pem)}]")
    if emb_url:
        lines += [
            f"embedding_base_url = {toml_str(emb_url)}",
            f'embedding_model = "bge-m3"',
            f'embedding_profile_id = "emb-bge-m3"',
        ]
    for entry in args.static_agent:
        principal, token = entry.split("=", 1)
        lines += [
            "",
            "[[api_tokens]]",
            f"token = {toml_str(token)}",
            f"principal = {toml_str(principal)}",
            'scopes = ["memory:read", "memory:write", "memory:policy", "memory:grant", "memory:export", "memory:erase", "memory:admin"]',
            "persona_transfer = false",
        ]
    lines += [
        "",
        "[jwt]",
        f"issuer = {toml_str(issuer)}",
        f"audience = {toml_str(args.resource_aud or (args.memtrace_url.rstrip('/') + '/mcp'))}",
        f"jwks_url = {toml_str(jwks_url)}",
        "default_scopes = []",
        "",
    ]
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(lines), encoding="utf-8", newline="\n")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--kc-url", default="http://127.0.0.1:18773")
    ap.add_argument("--kc-internal-url", default="http://mt-c-keycloak:8080", help="Keycloak base URL reachable from MemTrace server container (for jwks_url)")
    ap.add_argument("--admin-user", default="admin")
    ap.add_argument("--admin-password", default="MtKcBatchC#2026")
    ap.add_argument("--realm", default="memtrace-batchc")
    ap.add_argument("--alpha-password", default="AlphaAgent#2026")
    ap.add_argument("--beta-password", default="BetaAgent#2026")
    ap.add_argument("--memtrace-url", default="http://127.0.0.1:18780")
    ap.add_argument("--resource-aud", default="", help="Expected JWT audience / PRM resource URL (default <memtrace-url>/mcp)")
    ap.add_argument("--owner-token", default="sdk-owner-token-abcdef1234567890")
    ap.add_argument("--static-agent", action="append", default=[], help="principal=token pairs for static api_tokens entries")
    ap.add_argument("--database-url", default="postgres://postgres:postgres@memtrace-pg17:5432/mt_host_c")
    ap.add_argument("--data-dir", default="/work/data-c")
    ap.add_argument("--embedding-url", default="http://host.docker.internal:18771/v1")
    ap.add_argument("--extracted-wait-ms", type=int, default=120000)
    ap.add_argument("--enable-worker", action="store_true")
    ap.add_argument("--toml-out", default="", help="Write MemTrace server TOML config to this path")
    ap.add_argument("--skip-prepare", action="store_true")
    ap.add_argument("--only-keycloak", action="store_true", help="Run realm prep + PKCE checks only; do not call MemTrace")
    ap.add_argument("--toml-only", action="store_true", help="Prepare realm and write TOML (--toml-out required) without calling MemTrace HTTP endpoints")
    ap.add_argument("--origin-namespace", default="memtrace-batchc-origin")
    ap.add_argument("--signing-private-key-file", default="", help="Container-visible path to Ed25519 private PEM for package signing")
    ap.add_argument("--trusted-public-key-pem-file", default="", help="Host path to Ed25519 public PEM whose key_id is pinned as trusted signer")
    ap.add_argument("--proxy-bin", default="/work/target/release/memtrace", help="memtrace binary path for stdio --proxy check (if inside container via docker exec)")
    ap.add_argument("--proxy-exec-container", default="", help="Optional docker container name to run proxy stdio binary inside via docker exec")
    ap.add_argument("--proxy-upstream-override-base", default="", help="Override URL base for stdio proxy target (e.g. http://mt-c-server:8765 when proxy runs inside Docker)")
    ap.add_argument("--report", default="benchmarks/oauth-keycloak-local.json")
    args = ap.parse_args()

    args.resource_aud = args.resource_aud or (args.memtrace_url.rstrip("/") + "/mcp")
    started = datetime.now(timezone.utc).isoformat()
    t0 = time.monotonic()
    report = {
        "suite": "OAuth 2.1 Authorization Code + S256 PKCE + RS256 JWT + RFC 9728 PRM on Keycloak + MemTrace",
        "started_at": started,
        "keycloak_url_external": args.kc_url,
        "realm": args.realm,
        "resource_audience": args.resource_aud,
        "checks": {},
    }

    issuer = f"{args.kc_url.rstrip('/')}/realms/{args.realm}"
    jwks_url = f"{args.kc_internal_url.rstrip('/')}/realms/{args.realm}/protocol/openid-connect/certs"

    if not args.skip_prepare:
        report["keycloak_realm"] = prepare_realm(
            args.kc_url, args.admin_user, args.admin_password, args.realm, args.resource_aud, args.alpha_password, args.beta_password
        )
        assert report["keycloak_realm"]["issuer"] == issuer, f"issuer mismatch: {report['keycloak_realm']['issuer']} vs {issuer}"

    alpha_tok, alpha_raw = auth_code_pkce_token(args.kc_url, args.realm, PKCE_CLIENT_ID, "agent-alpha-owner", args.alpha_password, "openid memory:read memory:write memory:policy memory:grant memory:export")
    beta_tok, beta_raw = auth_code_pkce_token(args.kc_url, args.realm, PKCE_CLIENT_ID, "agent-beta-mounter", args.beta_password, "openid memory:read memory:write memory:policy")
    a_claims = decode_jwt_claims(alpha_tok)
    b_claims = decode_jwt_claims(beta_tok)
    aud_a = a_claims.get("aud")
    aud_list = aud_a if isinstance(aud_a, list) else [aud_a]
    assert a_claims.get("iss") == issuer
    assert args.resource_aud in aud_list, f"expected resource audience {args.resource_aud} in aud {aud_a}"
    assert a_claims["sub"] != b_claims["sub"], "two distinct Keycloak users must have distinct sub"

    alpha_read_tok, _ = auth_code_pkce_token(args.kc_url, args.realm, PKCE_CLIENT_ID, "agent-alpha-owner", args.alpha_password, "openid memory:read")
    ro_scopes = set(decode_jwt_claims(alpha_read_tok).get("scope", "").split())
    assert "memory:read" in ro_scopes and "memory:write" not in ro_scopes, f"read-only scope requested, got {ro_scopes}"
    assert decode_jwt_header(alpha_tok).get("alg") == "RS256", f"expected RS256 token header: {decode_jwt_header(alpha_tok)}"

    code_bv, real_verifier = pkce_authorization_code(args.kc_url, args.realm, PKCE_CLIENT_ID, "agent-alpha-owner", args.alpha_password, "openid memory:read")
    wrong_v = b64url(secrets.token_bytes(32))
    assert wrong_v != real_verifier
    r_bv = exchange_authorization_code(args.kc_url, args.realm, PKCE_CLIENT_ID, code_bv, wrong_v)
    bad_ver = {"status_code": r_bv.status_code, "body": r_bv.text[:300]}
    assert r_bv.status_code in (400, 401) and "invalid_grant" in r_bv.text, f"PKCE mismatched verifier must fail invalid_grant: {bad_ver}"

    wrong_aud_tok, _ = auth_code_pkce_token(args.kc_url, args.realm, WRONG_AUD_CLIENT_ID, "agent-alpha-owner", args.alpha_password, "openid memory:read")
    wrong_claims = decode_jwt_claims(wrong_aud_tok)
    w_aud = wrong_claims.get("aud")
    w_aud_list = w_aud if isinstance(w_aud, list) else [w_aud]
    assert args.resource_aud not in w_aud_list, f"wrong-aud client unexpectedly has resource audience: {w_aud}"

    pkce_checks = {
        "authorization_code_with_s256_flow_ok": True,
        "direct_password_grant_disabled_on_client": True,
        "issuer_exact_match": issuer,
        "jwt_alg_rs256": decode_jwt_header(alpha_tok).get("alg") == "RS256",
        "alpha_aud_claim": aud_a,
        "alpha_sub_differs_from_beta_sub": True,
        "alpha_sub_short": a_claims["sub"][:12] + "…",
        "alpha_scope_claim": a_claims.get("scope"),
        "read_only_scope_request_only_grants_memory_read": True,
        "pkce_wrong_verifier_rejected": bad_ver,
        "wrong_aud_client_token_lacks_resource_aud": True,
        "keycloak_expires_in": alpha_raw.get("expires_in"),
    }

    if args.toml_out:
        write_toml_config(Path(args.toml_out), args, issuer, jwks_url)
        report["toml_written"] = args.toml_out

    report["checks"]["pkce_and_jwt_issuance"] = pkce_checks

    if args.toml_only and not args.toml_out:
        raise RuntimeError("--toml-only requires --toml-out")
    if args.only_keycloak or args.toml_only:
        report["overall_completed"] = True
        report["elapsed_seconds"] = round(time.monotonic() - t0, 2)
        Path(args.report).parent.mkdir(parents=True, exist_ok=True)
        Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
        print("Keycloak-only OAuth checks PASSED:", json.dumps(pkce_checks, ensure_ascii=False, indent=2)[:1200])
        return

    mt_url = args.memtrace_url.rstrip("/")
    with httpx.Client(timeout=httpx.Timeout(60.0, connect=10.0), trust_env=False) as c:
        # 1. Unauthenticated challenge + PRM
        r_anon = mcp_rpc(c, f"{mt_url}/mcp", None, {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "anon", "version": "1"}}})
        wa = r_anon.headers.get("www-authenticate", "")
        assert r_anon.status_code == 401 and "resource_metadata=" in wa, f"expected 401 with resource_metadata challenge: {r_anon.status_code} {wa} {r_anon.text[:200]}"
        prm_url = re.search(r'resource_metadata="([^"]+)"', wa).group(1)
        r_prm = c.get(prm_url)
        assert r_prm.status_code == 200, f"PRM fetch failed {r_prm.status_code}"
        prm = r_prm.json()
        assert prm["resource"] == args.resource_aud, f"PRM resource must match audience {args.resource_aud}: {prm}"
        assert issuer in prm["authorization_servers"], f"PRM authorization_servers must include issuer: {prm}"
        assert "memory:read" in prm["scopes_supported"]
        report["checks"]["unauthenticated_challenge_and_prm"] = {
            "status_code": r_anon.status_code,
            "www_authenticate": wa,
            "prm_url": prm_url,
            "prm_resource": prm["resource"],
            "prm_authorization_servers": prm["authorization_servers"],
        }

        # 2. Wrong audience token rejected by MemTrace
        r_wrong_aud = mcp_rpc(c, f"{mt_url}/mcp", wrong_aud_tok, {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "wa", "version": "1"}}})
        assert r_wrong_aud.status_code == 401, f"wrong audience JWT must be rejected 401, got {r_wrong_aud.status_code}: {r_wrong_aud.text[:200]}"
        report["checks"]["wrong_audience_token_rejected_401"] = True

        # 3. Read-only OAuth scope enforcement
        r_ro_write = c.post(f"{mt_url}/v1/tools/memtrace_remember", headers={"Authorization": f"Bearer {alpha_read_tok}"}, json={"kind": "episode", "content": "read-only OAuth token should never write"})
        assert r_ro_write.status_code in (403, 400), f"read-only OAuth token write must be rejected (403), got {r_ro_write.status_code}: {r_ro_write.text[:200]}"
        r_ro_recall = c.post(f"{mt_url}/v1/tools/memtrace_recall", headers={"Authorization": f"Bearer {alpha_read_tok}"}, json={"query": "anything"})
        assert r_ro_recall.status_code == 200, f"read-only OAuth token recall must succeed: {r_ro_recall.status_code} {r_ro_recall.text[:200]}"
        report["checks"]["oauth_scope_enforcement_read_vs_write"] = {"write_status": r_ro_write.status_code, "recall_status": r_ro_recall.status_code}

        # 4. Alice (full OAuth scopes) over MCP Streamable HTTP creates space and writes her own project memory
        a_http_url = f"{mt_url}/mcp"
        mcp_rpc(c, a_http_url, alpha_tok, {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "alice-agent", "version": "1"}}}).raise_for_status()
        r_sp = c.post(f"{mt_url}/v1/spaces", headers={"Authorization": f"Bearer {alpha_tok}"}, json={"space_kind": "agent_experience"})
        assert r_sp.status_code in (200, 201), f"OAuth user create space failed {r_sp.status_code}: {r_sp.text[:300]}"
        a_space_id = r_sp.json()["space_id"]
        alpha_marker = "ALPHA_OAUTH_ZEBRA_7421"
        r_w = mcp_rpc(c, a_http_url, alpha_tok, {
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "memtrace_remember", "arguments": {
                "kind": "episode", "space_id": a_space_id, "sync": "indexed",
                "content": f"Alpha 智能体亲历的 OAuth 项目发布演练：回滚步骤是先切只读再回退镜像。锚点标记 {alpha_marker}",
            }},
        })
        assert r_w.status_code == 200 and not parse_mcp_response(r_w).get("result", {}).get("isError"), f"OAuth remember failed: {r_w.status_code} {r_w.text[:300]}"

        # Verify OAuth principal identity is usr:<sub> derived (distinct from static principals)
        r_acc = c.post(f"{mt_url}/v1/tools/memtrace_inspect", headers={"Authorization": f"Bearer {alpha_tok}"}, json={"kind": "effective_access", "space_id": a_space_id})
        assert r_acc.status_code == 200, f"inspect effective_access failed {r_acc.status_code}: {r_acc.text[:200]}"
        alpha_principal = r_acc.json()["records"][0]["principal_id"]

        # 5. Bob (different Keycloak user -> different principal) cannot read before grant; then mounts via MountProfile URL
        r_b_forbidden = mcp_rpc(c, a_http_url, beta_tok, {
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "memtrace_recall", "arguments": {"query": alpha_marker, "space_ids": [a_space_id]}},
        })
        rb_body = parse_mcp_response(r_b_forbidden)
        assert r_b_forbidden.status_code == 200 and (rb_body.get("result", {}).get("isError") or "error" in rb_body), f"Bob must not read Alice private space before grant: {rb_body}"

        # Compute Bob's principal deterministically via sanitize rule from sub (usr:<cleaned sub>)
        sub_b = b_claims["sub"]
        cleaned_b = "".join(ch if (ch.isascii() and (ch.isalnum() or ch in "_:-")) else "-" for ch in sub_b) or "user"
        beta_principal = f"usr:{cleaned_b}"[:128]
        assert alpha_principal != beta_principal
        r_grant = c.post(f"{mt_url}/v1/spaces/{a_space_id}/grants", headers={"Authorization": f"Bearer {alpha_tok}"}, json={"principal": beta_principal, "scopes": ["memory:read"]})
        assert r_grant.status_code == 200 and r_grant.json().get("granted"), f"grant to OAuth principal failed {r_grant.status_code}: {r_grant.text[:200]}"

        # Bob mounts Alice's space via REST tool call (his OAuth token) -> MountProfile URL
        r_mp = c.post(f"{mt_url}/v1/tools/memtrace_mount", headers={"Authorization": f"Bearer {beta_tok}"}, json={
            "action": "create", "name": "bob-mounted-from-alpha-oauth",
            "space_refs": [{"space_id": a_space_id, "mode": "live_ro"}],
        })
        assert r_mp.status_code == 200, f"Bob mount create failed {r_mp.status_code}: {r_mp.text[:300]}"
        mp_j = r_mp.json()
        mp_url = mp_j["endpoint_url"]
        mprof_id = mp_j["mount_profile_id"]
        assert mp_j.get("mcp_config", {}).get("mcpServers"), "MountProfile returns ready-to-paste mcp_config"

        # Bob's OAuth token recalls via MountProfile URL and sees A's provenance banner in MCP content text
        mcp_rpc(c, mp_url, beta_tok, {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "bob-agent", "version": "1"}}}).raise_for_status()
        r_rc = mcp_rpc(c, mp_url, beta_tok, {
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "memtrace_recall", "arguments": {"query": alpha_marker}},
        })
        rc_txt = parse_mcp_response(r_rc)["result"]["content"][0]["text"]
        assert alpha_marker in rc_txt and "经历来源" in rc_txt and "非当前智能体亲历" in rc_txt and alpha_principal in rc_txt, f"OAuth mounted recall provenance banner missing: {rc_txt}"

        r_ctx = mcp_rpc(c, mp_url, beta_tok, {
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "memtrace_context", "arguments": {"query": alpha_marker, "token_budget": 2000}},
        })
        ctx_txt = parse_mcp_response(r_ctx)["result"]["content"][0]["text"]
        assert alpha_marker in ctx_txt and "非当前智能体亲历" in ctx_txt, f"OAuth mounted memtrace_context content text must carry memory body + banner: {ctx_txt}"

        # Read-only mount blocks Bob write through MountProfile URL even with his full scopes
        r_w_ro = mcp_rpc(c, mp_url, beta_tok, {
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {"name": "memtrace_remember", "arguments": {"kind": "episode", "space_id": a_space_id, "content": "越权写入测试"}},
        })
        r_w_ro_body = parse_mcp_response(r_w_ro)
        assert r_w_ro_body.get("result", {}).get("isError") or "error" in r_w_ro_body, f"read-only MountProfile write must be rejected: {r_w_ro_body}"

        # stdio --proxy carrying OAuth JWT bearer to MountProfile URL
        mp_proxy_url = (args.proxy_upstream_override_base.rstrip("/") + "/mcp/mounts/" + mprof_id) if args.proxy_upstream_override_base else mp_url
        proxy_cmd = [args.proxy_bin, "mcp", "--stdio", "--proxy", mp_proxy_url, "--bearer", beta_tok]
        import subprocess
        if args.proxy_exec_container:
            proxy_cmd = ["docker", "exec", "-i", args.proxy_exec_container] + proxy_cmd
        seq = "\n".join([
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "oauth-stdio-proxy", "version": "1"}}}, ensure_ascii=False),
            '{"jsonrpc":"2.0","method":"notifications/initialized"}',
            json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "memtrace_recall", "arguments": {"query": alpha_marker}}}, ensure_ascii=False),
        ]) + "\n"
        r_sp_run = subprocess.run(proxy_cmd, input=seq, capture_output=True, text=True, encoding="utf-8", timeout=60)
        assert r_sp_run.returncode == 0, f"stdio proxy rc={r_sp_run.returncode} stderr={r_sp_run.stderr[-800:]}"
        st_out = None
        for line in r_sp_run.stdout.splitlines():
            line = line.strip()
            if line.startswith("{"):
                v = json.loads(line)
                if v.get("id") == 2:
                    st_out = v
        assert st_out is not None, f"no id=2 response from stdio proxy; stdout={r_sp_run.stdout[:500]} stderr={r_sp_run.stderr[-500:]}"
        st_txt = st_out["result"]["content"][0]["text"]
        assert alpha_marker in st_txt and "非当前智能体亲历" in st_txt, f"stdio --proxy with OAuth Bearer failed: {st_out}"

        # Revoke MountProfile via Bob OAuth token -> subsequent access denied
        r_rev = c.post(f"{mt_url}/v1/tools/memtrace_mount", headers={"Authorization": f"Bearer {beta_tok}"}, json={"action": "revoke", "mount_profile_id": mprof_id})
        assert r_rev.status_code == 200, f"revoke failed {r_rev.status_code}"
        r_after = mcp_rpc(c, mp_url, beta_tok, {
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {"name": "memtrace_recall", "arguments": {"query": alpha_marker}},
        })
        after_body = parse_mcp_response(r_after)
        revoked_blocked = bool(after_body.get("result", {}).get("isError") or "error" in after_body)
        assert revoked_blocked, f"revoked MountProfile must reject OAuth caller: {after_body}"

        report["checks"]["oauth_cross_user_mount_flow"] = {
            "alpha_oauth_principal": alpha_principal,
            "beta_oauth_principal": beta_principal,
            "distinct_principals": alpha_principal != beta_principal,
            "bob_denied_before_space_grant": True,
            "alpha_granted_bob_read_via_rest": True,
            "mount_profile_url": mp_url,
            "mcp_config_template_keys": list(mp_j["mcp_config"]["mcpServers"].keys()),
            "recall_content_has_banner_and_alpha_principal": True,
            "context_content_has_memory_body_and_banner": True,
            "readonly_mount_write_blocked": True,
            "stdio_proxy_with_oauth_bearer_ok": True,
            "revoke_mount_profile_blocks_subsequent_calls": True,
        }

    report["overall_completed"] = True
    report["elapsed_seconds"] = round(time.monotonic() - t0, 2)
    Path(args.report).parent.mkdir(parents=True, exist_ok=True)
    Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"OAuth + Keycloak E2E PASSED in {report['elapsed_seconds']}s -> {args.report}")


if __name__ == "__main__":
    main()
