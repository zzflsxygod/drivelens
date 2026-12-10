# api-mcp — MCP server and its OAuth authorization server

> Written for the change that adds it (issue #119), on top of `main` @ b2c82b8 (app v1.7.0, drivelens-api 0.19.0, API level 25); the feature is API level 26.
> Code is cited as `path` plus a symbol name.
> Sources: `api/src/mcp.rs`, `api/src/oauth.rs`; wiring in `api/src/main.rs` (`AppState.mcp`, `router`, `mcp_gate`, `health`, `health_full`, `main`); the MCP helpers in `api/src/auth.rs` (`mcp_device`, `mcp_device_by_id`, `mcp_blocked`, `mcp_failed`, `create_granted_device`); tests `api/src/main.rs` `auth_tests::mcp_protocol_and_auth`, `auth_tests::db_mcp_oauth_flow`, `mcp::tests`, `oauth::tests`; `docs/install.md` "AI assistants (MCP)".
> In this document, "the system" means the drivelens-api MCP component: `POST /mcp`, its tools, and the OAuth endpoints under `/.well-known/oauth-*` and `/oauth/*`.

## 1. Goal

Let AI assistants (Claude, ChatGPT, Cursor, other MCP clients) answer questions about the owner's own TeslaMate / DriveLens data, read-only, without a separate service: the existing server exposes an MCP endpoint and a small OAuth authorization server so that OAuth-only clients (claude.ai custom connectors, Claude Desktop and mobile) can connect as well as clients that send a token header. (doc: issue #119; doc: docs/install.md "AI assistants (MCP)")

## 2. Responsibility boundaries

### 2.1 In scope
- `POST /mcp` (MCP Streamable HTTP, stateless, JSON responses), `GET` / `DELETE /mcp` (405).
- Protocol handling for modern (2026-07-28) and legacy (2025-03-26, 2025-06-18, 2025-11-25) clients.
- The tool list, argument handling, and the post-processing of handler results (privacy filter, caps).
- Bearer authentication on `/mcp` (read-only devices only) and the `401` / `403` challenges.
- OAuth discovery documents, dynamic client registration, the authorize page, the token and revocation endpoints, and the tables `drivelens.oauth_clients`, `drivelens.oauth_codes`, `drivelens.oauth_tokens`.
- The MCP switch (`mcp` in `GET`/`PUT /api/settings`, stored in `drivelens.settings`; `DRIVELENS_MCP` as lock / default) and the `mcp` / `mcp_oauth` fields of `/health` / `/api/health`.

### 2.2 Out of scope
- The data itself and its SQL: every tool calls an existing handler → `api-records`, `api-summary`, `api-insights`, `api-journeys`.
- Device tokens, pairing codes, the device index and its reload, failure-limit buckets → `api-auth`.
- The idempotent migration policy → `api-storage` (the DDL text is in `oauth.rs`).
- The "Connect AI assistant" section of Settings → `app-connection`; its demo mock → `app-demo`.

### 2.3 Interfaces and dependencies
- **Depends on:** `api-core` (`AppState`, `ApiError`, `cors_origins`, `ListParams`, router); `api-auth` (`AuthState`, `Scope`, `client_ip`, `key_of`, `normalize_code`, `sha256`, `create_granted_device`, pairing failure limits); `api-records` (`list_cars`, `drives_route`, `charges_route`, `get_drive`, `get_charge`); `api-summary` (`car_summary`); `api-insights` (`car_report`, `car_trends`, `year_review`, `charging_costs`, `battery`, `vampire`); `places::places`; `timeline::timeline`; `api-journeys` (`journey::list`, `journey::get`); `api-storage` (the `drivelens` schema and `drivelens.devices`, `drivelens.pairing_codes`).
- **Used by:** MCP clients over the internet; `app-connection` (`mcp` on `/health`, `POST /api/auth/pairings` with `scope: read`, `POST /api/auth/pair`).

## 3. External behavior

### 3.1 Switch and availability
- **MCP-001** While the switch is off, the system SHALL answer every MCP and OAuth path (`/mcp`, `/.well-known/oauth-*`, `/oauth/*`) with `404` and code `mcp_off`; the rest of the API SHALL be unchanged. (src: api/src/main.rs `mcp_gate`; src: api/src/mcp.rs `handle`; test: api/src/main.rs auth_tests::mcp_protocol_and_auth, auth_tests::db_mcp_switch)
- **MCP-002** The public `GET /health` SHALL report `mcp: true|false`; `GET /api/health` SHALL also report `mcp_oauth` (the OAuth tables are usable). (src: api/src/main.rs `health`, `health_full`)
- **MCP-003** When the switch is on at startup, or is turned on, the system SHALL create the three OAuth tables (and never while it stays off), idempotently and never fatally; if they cannot be created or are not writable, OAuth endpoints SHALL answer `503 temporarily_unavailable` with a setup hint while `/mcp` keeps accepting read-only device tokens. (src: api/src/oauth.rs `try_migrate`, `tables_ok`; test: auth_tests::db_mcp_oauth_flow)
- **MCP-004** The MCP and OAuth routes SHALL allow any CORS origin (no cookies are used) and expose `WWW-Authenticate`. (src: api/src/main.rs `router`)
- **MCP-005** The switch SHALL be changed in the web app: `PUT /api/settings` with `{mcp: {enabled}}` (full-access callers only; read-only devices get 403 from the auth middleware) SHALL store `{"enabled": bool}` under key `mcp` in `drivelens.settings` and take effect at once, without a restart. `GET` and `PUT /api/settings` SHALL report `mcp: {enabled, locked}`. Turning it off SHALL NOT revoke devices or tokens; they work again when it is turned back on. Without a writable settings table, `PUT` SHALL answer 503 (as INS-237). (src: api/src/repos.rs `put`, `body`; src: api/src/mcp.rs `Switch`; test: auth_tests::db_mcp_switch)
- **MCP-006** At startup the switch SHALL be: off and locked when `DRIVELENS_MCP` is `off` / `false` / `0` / `no`; else the stored value; else on when `DRIVELENS_MCP` is `on` / `true` / `1` / `yes`; else off. While locked, `PUT` with `enabled: true` SHALL answer 409 with a hint, and the stored value SHALL be ignored. (src: api/src/mcp.rs `init`, `env_mode`; test: auth_tests::db_mcp_switch)

### 3.2 Authentication on /mcp
- **MCP-010** A request without a bearer token SHALL get `401` with `WWW-Authenticate: Bearer scope="read", resource_metadata="<base>/.well-known/oauth-protected-resource/mcp"`, and SHALL NOT count as a failed attempt. (src: api/src/mcp.rs `authenticate`, `challenge`; test: auth_tests::mcp_protocol_and_auth)
- **MCP-011** A live `read`-scope device token (`dlt_…`) or a live OAuth access token (`dlm_…`) whose device is live and `read` SHALL be accepted; its use SHALL be noted on the device like any other request. (src: api/src/mcp.rs `authenticate`; api/src/auth.rs `mcp_device`, `mcp_device_by_id`)
- **MCP-012** The owner key SHALL be refused with `401 invalid_token`; a `full`-scope device SHALL be refused with `403 insufficient_scope`. (test: auth_tests::mcp_protocol_and_auth)
- **MCP-013** An unknown, expired or revoked token SHALL get `401 invalid_token` and count in the client's failure bucket shared with the API; beyond the limit the system SHALL answer `429`. (src: api/src/auth.rs `mcp_blocked`, `mcp_failed`)
- **MCP-014** Revoking or expiring the device SHALL end its OAuth tokens at once (in-memory device index) and delete them (`ON DELETE CASCADE`). (test: auth_tests::db_mcp_oauth_flow)
- **MCP-015** A request whose `Origin` header is present and is not the server's own origin, a configured CORS origin, `https://claude.ai`, `https://claude.com` or a loopback origin SHALL get `403`. (src: api/src/mcp.rs `origin_ok`; test: auth_tests::mcp_protocol_and_auth)

### 3.3 Protocol
- **MCP-020** Each POST SHALL carry one JSON-RPC message (a batch array is accepted for 2025-03-26 clients). Notifications and client responses SHALL get `202` with no body; requests SHALL get `200 application/json` (no SSE, no `Mcp-Session-Id`). `GET` and `DELETE` SHALL get `405` with `Allow: POST`. (src: api/src/mcp.rs `handle`, `dispatch`, `method_not_allowed`)
- **MCP-021** A request is *modern* when its `MCP-Protocol-Version` header or `_meta["io.modelcontextprotocol/protocolVersion"]` is `2026-07-28`. For modern requests the header SHALL equal the `_meta` version, `Mcp-Method` SHALL equal `method`, and for `tools/call` `Mcp-Name` (after decoding the `=?base64?…?=` form) SHALL equal `params.name`; otherwise `400` with JSON-RPC error `-32020`. (test: auth_tests::mcp_protocol_and_auth)
- **MCP-022** An `MCP-Protocol-Version` header or `_meta` version the system does not support SHALL get `400` with error `-32022` and `data.supported` / `data.requested`. (test: auth_tests::mcp_protocol_and_auth)
- **MCP-023** `initialize` SHALL answer with the requested legacy version when supported (else `2025-11-25`), `capabilities.tools.listChanged = false`, `serverInfo` and `instructions`. `server/discover` SHALL answer `supportedVersions` (newest first), `capabilities`, `instructions` and caching hints. `ping`, `tools/list`, `tools/call`, and empty `resources/list`, `resources/templates/list`, `prompts/list` SHALL be served. (src: api/src/mcp.rs `dispatch`)
- **MCP-024** Modern results SHALL carry `resultType: "complete"` and `_meta["io.modelcontextprotocol/serverInfo"]`; legacy results SHALL NOT. An unknown method SHALL get error `-32601` (HTTP `404` for modern requests, `200` for legacy). (test: auth_tests::mcp_protocol_and_auth)

### 3.4 Tools
- **MCP-030** The system SHALL offer, in this fixed order, the read-only tools `list_cars`, `car_status`, `list_drives`, `get_drive`, `list_charges`, `get_charge`, `monthly_report`, `trends`, `year_review`, `battery_health`, `vampire_drain`, `charging_costs`, `frequent_places`, `energy_by_temperature` (since API level 28, INS-258), `list_journeys`, `get_journey`, `day_timeline`, each with `readOnlyHint: true`, `destructiveHint: false`, `openWorldHint: false` and an object `inputSchema`. (src: api/src/mcp.rs `tool_list`; test: mcp::tests::tools_are_read_only_and_valid)
- **MCP-031** Every tool SHALL call the existing handler of the matching endpoint, so it reads TeslaMate exactly as the app does and never writes. (src: api/src/mcp.rs `call_tool`)
- **MCP-032** `car_id` SHALL default to the first car (by `display_priority`, id); `tz` SHALL default to `DRIVELENS_TZ`, else `TZ`, else `UTC`; costs with an unknown currency SHALL use `DRIVELENS_CURRENCY` when set. (src: api/src/mcp.rs `car_or_default`, `default_tz`, `default_currency`)
- **MCP-033** `list_drives` / `list_charges` SHALL return at most `limit` items (default 20, max 50), newest first, from the local day `to` (inclusive) or `cursor` back to the local day `from` (inclusive), with `next_cursor` when more items may exist; `list_drives` SHALL accept `place` (place-name search). (src: api/src/mcp.rs `ranged`; test: auth_tests::db_mcp_oauth_flow)
- **MCP-034** Results SHALL NOT contain coordinates, GPS paths, chart series or VINs: the keys `latitude`, `longitude`, `lat`, `lng`, `lon`, `start_lat`, `start_lng`, `end_lat`, `end_lng`, `vin`, `lines`, `raw_points`, `points`, `spark`, `half_months` SHALL be removed at any depth, and a journey's `candidates` dropped. `get_charge` SHALL return at most 48 samples of its power curve as `curve`. `battery_health` SHALL use the handler's summary form. (src: api/src/mcp.rs `sanitize`, `call_tool`; test: mcp::tests::sanitize_drops_positions_everywhere, auth_tests::db_mcp_oauth_flow)
- **MCP-035** A tool result SHALL be one text content item with compact JSON, cut to 60,000 characters with a note; a handler error (4xx) SHALL be returned as `isError: true` with the handler's message, and a 500 as a generic "internal error" (details only in the server log). An unknown tool name SHALL get JSON-RPC error `-32602`. (src: api/src/mcp.rs `body`, `to_text`)
- **MCP-036** The `frequent_places` description SHALL say that `home: true` marks the owner's home (more than one is possible) and should be left out of a "most visited" answer, and that places the owner hid are not returned (`hidden` counts them), as the app's list (api-insights, api_level 27). (src: api/src/mcp.rs `tool_list`)

### 3.5 OAuth discovery
- **MCP-040** The base URL SHALL be `DRIVELENS_PUBLIC_URL` when set, else `X-Forwarded-Proto` (http/https) + `Host`, with `http` only for localhost when no proto header is present. (src: api/src/oauth.rs `public_base`; test: oauth::tests::names_and_base)
- **MCP-041** `GET /.well-known/oauth-protected-resource` and `…/mcp` SHALL return `resource: <base>/mcp`, `authorization_servers: [<base>]`, `scopes_supported: ["read"]`, `bearer_methods_supported: ["header"]`. (test: auth_tests::mcp_protocol_and_auth)
- **MCP-042** `GET /.well-known/oauth-authorization-server` (and `…/mcp`) SHALL return the issuer and endpoints, `response_types_supported: ["code"]`, `grant_types_supported: ["authorization_code", "refresh_token"]`, `code_challenge_methods_supported: ["S256"]`, `token_endpoint_auth_methods_supported: ["none"]` and `authorization_response_iss_parameter_supported: true`. It SHALL NOT advertise Client ID Metadata Documents. (src: api/src/oauth.rs `authorization_server`)

### 3.6 Client registration
- **MCP-050** `POST /oauth/register` SHALL register a public client (`token_endpoint_auth_method: "none"`) with 1–10 redirect URIs, each `https`, or `http` on `localhost` / `127.0.0.1` / `[::1]`, without fragment or credentials; other values SHALL get `400 invalid_redirect_uri`. Only the `authorization_code` / `refresh_token` grants and `code` response type are accepted. The client name SHALL be cleaned (control characters removed, 40 characters, default "AI assistant"). (src: api/src/oauth.rs `register`, `valid_redirect`; test: oauth::tests::redirects, auth_tests::db_mcp_oauth_flow)
- **MCP-051** Registrations older than a day that never got a token SHALL be deleted on each registration; with 200 clients registered, registration SHALL answer `503`. (src: api/src/oauth.rs `register`)

### 3.7 Authorize page
- **MCP-060** `GET /oauth/authorize` SHALL show an error page (never a redirect) for an unknown `client_id` or a `redirect_uri` that is not registered; loopback redirect URIs SHALL match on any port. Other request errors (response type, PKCE S256 missing, unknown `resource`) SHALL redirect back with an OAuth error. (src: api/src/oauth.rs `check_request`, `redirect_matches`; test: oauth::tests::redirects, auth_tests::db_mcp_oauth_flow)
- **MCP-061** The page SHALL name the client and the redirect host, say that access is read-only and what is sent to the AI service, warn when the redirect is a loopback address, ask for the connection code, and say the device name it will get ("<client> (MCP)"). It SHALL be English, Chinese or Japanese by `Accept-Language`, and SHALL be sent with `X-Frame-Options: DENY`, `Cache-Control: no-store` and a CSP whose `form-action` allows itself plus, for an https redirect URI, any https URL (browsers apply `form-action` to every redirect after the form post, and a client's callback may redirect on to another host, e.g. Meta's Muse: agent.meta.ai → muse.ai), or, for a loopback redirect URI, only its origin. (src: api/src/oauth.rs `page`, `html`, `form_targets`, `Lang`; test: oauth::tests::languages, oauth::tests::form_action_follows_redirect_chain, auth_tests::db_mcp_oauth_flow)
- **MCP-062** On submit with a live **read-only** pairing code, the system SHALL consume the code and redirect to the client with `code` (single use, 5 minutes), `state` and `iss`. A full-access code SHALL be refused and NOT consumed. A wrong, used or expired code SHALL count in the pairing failure limits shared with `POST /api/auth/pair` (then `429`-equivalent message). "Cancel" SHALL redirect with `error=access_denied`. (test: auth_tests::db_mcp_oauth_flow)

### 3.8 Tokens
- **MCP-070** `POST /oauth/token` (form-encoded) with `grant_type=authorization_code` SHALL require `client_id`, the code issued to that client, the same `redirect_uri` when given, and a `code_verifier` that matches the S256 challenge; the code SHALL be deleted on first use whatever the outcome. On success it SHALL create one read-only device named "<client name> (MCP)" with the pairing code's lifetime, and return `access_token` (`dlm_`, 1 hour), `refresh_token` (`dlr_`), `token_type: Bearer`, `expires_in: 3600`, `scope: read`, with `Cache-Control: no-store`. (src: api/src/oauth.rs `token`, `issue`, `pkce_ok`; test: oauth::tests::pkce, auth_tests::db_mcp_oauth_flow)
- **MCP-071** `grant_type=refresh_token` SHALL rotate: the presented refresh token is deleted and a new pair is issued for the same device; refresh tokens SHALL last 365 days from their issue but never past the device's expiry. A used, unknown or expired refresh token, or one whose device is gone, SHALL get `invalid_grant`. (test: auth_tests::db_mcp_oauth_flow)
- **MCP-072** At most 50 live devices: when none can be added, the token endpoint SHALL answer `invalid_grant` with a hint to revoke one. (src: api/src/auth.rs `create_granted_device`)
- **MCP-073** `POST /oauth/revoke` SHALL delete the given token and always answer `200`; it SHALL NOT delete the device. (src: api/src/oauth.rs `revoke`)
- **MCP-074** Only SHA-256 hashes of authorization codes and tokens SHALL be stored, and neither tokens nor codes SHALL be logged. (src: api/src/oauth.rs `issue`, `authorize_submit`)

## 4. Key design decisions
- **Built into drivelens-api** (owner decision, issue #119): no extra container, hostname or auth system; clients use `https://<server>/mcp` through the existing tunnel.
- **OAuth in phase 1** (owner decision, 2026-12-08), so claude.ai web and mobile work from the first release; header tokens ship at the same time.
- **Switched in the web app, not by environment** (owner decision 2026-12-09): turning MCP on or off must not need a container restart, so the switch lives in `drivelens.settings`; `DRIVELENS_MCP=off` remains as a server-side lock for admins who never want it.
- **Read-only devices only** (owner decision): each AI connection is a revocable device in Settings › Devices; the owner key cannot connect.
- **Pairing code as the login** (owner decision): the authorize page asks for a read-only pairing code made in the web app ("Connect AI assistant"), reusing `drivelens.pairing_codes` and its scope / lifetime; there is no password.
- **Hand-written protocol layer instead of `rmcp`** (Confirmed (current scope / design)): the stateless JSON subset is five methods, and staying off the SDK's transport keeps the dependency tree and the axum version independent. The issue named `rmcp` as the recommended SDK; this was the implementer's choice, open to the maintainer.
- **DCR only, no CIMD** (Confirmed (current scope / design)): Claude falls back to DCR when CIMD is not advertised; CIMD would make the server fetch client-supplied URLs (SSRF surface). DCR is deprecated in MCP 2026-07-28 but still supported; CIMD can be added later.
- **Short-lived access tokens bound to a device** rather than handing out the device token: a leaked access token expires within the hour, refresh tokens rotate, and revoking the device ends everything.
- **Device created at the token step**, not on the authorize page, so an abandoned authorization leaves no device behind.

## 5. Constraints
- TeslaMate tables are only read, through the existing handlers; the OAuth tables live in the `drivelens` schema and reference `drivelens.devices` (STOR rules).
- Tokens only in the `Authorization` header (OVERVIEW 5.4); the authorize page never puts tokens in URLs (the authorization code in the redirect is single-use and short-lived, as OAuth requires).
- The OAuth tables are created only when the switch is on; enabling it needs no SQL from the owner.

## 6. Non-goals
- Write tools (renaming a journey, editing costs): not planned; they would need full-scope tokens.
- SSE streams, server-initiated notifications, `subscriptions/listen`, resources and prompts.
- Client ID Metadata Documents (see section 4), confidential clients, `client_credentials`.
- GPS tracks, coordinates or the footprint map in tool results.

## 7. Current behavior vs. intended behavior

| # | Current behavior | Why it may be unintended | Confidence | Presumed intent |
|---|------------------|--------------------------|-----------|-----------------|
| CB-1 | Place names fall back to the street address (road + house number, city) when a place has no alias or geofence (`drive_select` / `charge_select` / `places`). (src: api/src/main.rs `drive_select`) | Issue #119 says "places by name only (alias, frequent-place name, geofence name)"; an unnamed home would be sent as its street address. | Medium | Keep the app's display names; the install guide tells the owner to give home an alias or geofence. **Review:** Confirmed (owner decision 2026-12-09): keep the street-address fallback. |
| CB-2 | The OAuth base URL comes from `Host` / `X-Forwarded-Proto` unless `DRIVELENS_PUBLIC_URL` is set. (src: api/src/oauth.rs `public_base`) | Behind a proxy that rewrites the host, discovery documents would point at the internal address. | Low | Documented; set `DRIVELENS_PUBLIC_URL` in that case. **Review:** design choice, not a bug. |
