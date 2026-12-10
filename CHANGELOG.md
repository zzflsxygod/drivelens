# Changelog

User-facing changes in DriveLens. "Server" means the drivelens-api Docker image; when a version says
*no server update needed*, only the app changed. Release notes: [Releases](https://github.com/zzflsxygod/drivelens/releases).
The API upgrades its own `drivelens` schema on start; no manual SQL is needed after the one-time `setup.sql`.

## v1.8.1 — 2026-12-10
- **AI assistant connection with Muse:** entering the connection code on your server's authorize page no longer seems to do nothing when the assistant's sign-in address forwards you on to another site (Meta's Muse goes from agent.meta.ai to muse.ai). The page's security policy only allowed the first address, so the browser stopped the forward. For an https sign-in address it now allows the forward; local addresses (`localhost`) stay limited to themselves. Claude was not affected.
- The setup screen now recommends server 0.20.1.
- **Server 0.20.1** (`api_level` 28, unchanged). Watchtower updates it automatically; no manual SQL.

## v1.8.0 — 2026-12-10
- **Connect an AI assistant (MCP, #119):** your server can now act as an MCP server, so Claude, ChatGPT or another AI assistant can answer questions such as "how much did charging cost this month?" or "how is my battery doing?" from your own data. It is read-only and off until you turn it on in **Settings › Connect AI assistant** (takes effect at once, no restart; see the install guide, "AI assistants"). The same card shows the MCP URL and creates a **connection code** for Claude on the web, desktop and mobile (Settings › Connectors › Add custom connector; your server shows a page where you enter the code), or a **read-only token** with a ready-made `claude mcp add` command for Claude Code and other clients. Each connection is a read-only device in Settings › Devices, e.g. "Claude (MCP)", that you can disconnect at any time; the server token and full-access devices cannot connect. 17 tools cover cars and status, drives, charging sessions, monthly report, trends, year in review, battery health, parking drain, charging costs, frequent places, energy by temperature, journeys and the day timeline. GPS tracks and coordinates are never returned, places appear by name, VINs are left out and lists return at most 50 items per call. Works in demo mode (fictional code and token). Needs server update (below).
- **Frequent places: home and hidden places (#127):** home is now pinned at the top of Frequent places with a house mark instead of taking first place, so the ranking starts with the places you go to besides home (the Home card's top three leave it out too). DriveLens finds home the same way as the charging split: a place you set to "Home" charging, else the place where you charge most at AC rates. A place's page has **Set as home / Not home** (this also sets the place's charging type, so its charges count as home charging or other) and **Hide from list**, for home, your workplace or any place you don't want ranked; hidden places are listed collapsed at the end of the page, where you can show them again. The hidden list is stored on your server, so every device shows the same; read-only devices only see the marks. Drives, charges, reports and the year in review are unchanged. Works in demo mode. Needs server update (below).
- **Temperature & energy (#120):** a new **Temperature & energy** card on Home shows how outside temperature changes your energy use, e.g. "At 0–5 °C you use 18% more energy per km than at 15–25 °C", with a small chart. **Details** opens a page with Wh/km for every 5 °C band over the last 12 months or all time, the difference to 15–25 °C and the average cabin temperature. Drives under 2 km are left out; bands with only a few drives are shown faded and not compared. Works in demo mode. Needs server update (below); with an older server the card does not appear.
- **Home layout:** **Settings › Home layout** lets you change the order of the cards on Home with ↑ ↓ buttons; the vehicle card stays on top, and **Restore default order** puts everything back. The order is saved on this device only, so your phone and computer can each have their own. Cards stay where they are — none can be hidden yet, because several pages (monthly report, battery, parking drain, charging costs, frequent places …) open from their Home card. Works in demo mode. No server update needed.
- **Foldable Settings:** tap a section title in Settings (Display, Journeys, Notifications, Devices …) to fold or unfold it, so the sections you rarely use take one line. Sections start open; what you fold stays folded on this device. The Server section keeps its own compact row. Works in demo mode. No server update needed.
- **Small fixes:** on narrow phones (320 px) the parking-drain card no longer runs "6 parked periods" into the range next to it, and longer page titles such as "Temperature & energy" are no longer cut off; the temperature chart labels each bar with its whole band ("5–10") instead of its lower edge, and the Home card no longer shows a "Wh/km" label without values; a place's page now says that more than one place can be home. The MCP tool `frequent_places` tells the assistant which place is home and that hidden places are left out. No server update needed for the app fixes.
- **Server** (`api_level` 26): new `POST /mcp` (MCP Streamable HTTP, stateless JSON; protocol 2026-07-28 and 2025-03-26 … 2025-11-25), OAuth 2.1 for MCP clients (`/.well-known/oauth-protected-resource`, `/.well-known/oauth-authorization-server`, `/oauth/register` (dynamic client registration), `/oauth/authorize` (enter a read-only pairing code), `/oauth/token` (PKCE S256, rotating refresh tokens), `/oauth/revoke`), `mcp` on `/health`, and `mcp: {enabled, locked}` on `GET`/`PUT /api/settings` (the switch, stored in `drivelens.settings`; `DRIVELENS_MCP=off` locks it off). All these paths answer 404 while it is off. When it is first turned on, the API creates `drivelens.oauth_clients`, `drivelens.oauth_codes` and `drivelens.oauth_tokens` on start — no manual SQL after the one-time `setup.sql`; if they can't be created, OAuth is unavailable and read-only device tokens in the header still work. New optional variables `DRIVELENS_MCP` (lock / default), `DRIVELENS_TZ`, `DRIVELENS_PUBLIC_URL`, `DRIVELENS_CURRENCY`.
- **Server** (`api_level` 27): frequent places carry `hidden` and `home`, the response `hidden` (count); hidden places are left out unless `include_hidden=true` (the place page's `address_id` always finds them); new `PUT /api/places/hidden` `{address_ids, hidden}` (full-access devices). The hidden list is a row (key `places`) in the existing `drivelens.settings` table — no new table, no manual SQL.
- **Server** (`api_level` 28): new `GET /api/cars/{id}/temperature?months=` (drives ≥ 2 km grouped into 5 °C bands of outside temperature: drives, km, kWh, Wh/km, cabin temperature, difference to 15–25 °C) and the MCP tool `energy_by_temperature`. Read-only, no database change.
- The setup screen now recommends server 0.20.0.
- **Server 0.20.0** (`api_level` 28). Watchtower updates it automatically; no manual SQL (the OAuth tables are created on start once MCP is turned on).

## v1.7.0 — 2026-12-08
- **Install guide:** the self-hosted web build/update clone snippets now say the leading `v` in `TAG=vX.Y.Z` is part of the tag name (#111). Docs only.
- **Re-parking no longer counts twice:** when you park, then move the car a few metres (into the garage, to the next bay), that short drive is now merged into the visit before it. Frequent places count one arrival and the time spent runs until you really leave; the drive list, a place's page and journeys fold it under the drive before it ("Includes 1 re-park", tap to see it); drive and stop counts (Home, month headers, report, trends, year in review, journeys) leave it out, while distance, energy and driving time still include it, so totals match TeslaMate. No trip summary notification is sent for a re-park. **Settings › Re-park merging** sets how soon after arriving (0–60 minutes, default 10; 0 turns it off) and how short (0.1–5 km, default 1) such a drive is; the values are stored on your server, so every device counts the same, and read-only devices can only view them. Works in demo mode. Needs server update (below).
- **Places with the same name are one place:** addresses you renamed to the same name (case and spaces ignored), or that lie in the same TeslaMate geofence, now show as one place in Frequent places, with their arrivals, time spent and charges added up; the place's page lists the drives and charges of all of them, and renaming it renames them all. Nearby addresses are not merged automatically. Needs server update (below).
- **Small fixes:** a charge's detail page shows "—" instead of "null%" when a battery level is missing; the car name on Home falls back to the model name like the car switcher (instead of "Car 1"); the monthly report's map is titled "Routes" instead of "This month's routes" when you look at a past month; short dates (report days, year in review) show the same day in every language, in your own time zone, and a date like "2026-10-19" no longer shows as the day before on devices west of UTC; signing out with an owner key now also stops notifications on the server; screen readers announce action menus (device ⋯) as menu items instead of unchecked options; the app no longer checks the server twice right after it opens. No server update needed for these.
- **Server fixes:** the API stops within a second on `docker stop` / Watchtower updates instead of waiting 10 seconds to be killed (in-flight requests still finish); a journey's weather says "some weather data couldn't be fetched" when a long trip needed more than 20 map cells and the rest fills in later, instead of leaving gaps without a note; the all-time charging cost no longer shows float leftovers such as 1234.5600000000002 to other API clients; a journey request that lists a drive twice is accepted instead of failing with "already belongs to another journey". No database migration.
- **Server** (`api_level` 25): new `GET` / `PUT /api/settings` (re-park thresholds); drives carry `reposition_of` / `repositions`; `GET /api/cars/{id}/places` merges addresses by name or geofence and lists them in `address_ids`; `GET /api/drives` / `GET /api/charges` accept `address_ids`; drive counts in stats, month totals, report, trends, year in review, journeys and the monthly notification leave re-parks out. The API creates the new table `drivelens.settings` on start — no manual SQL after the one-time `setup.sql`; if it can't be created, the default thresholds apply and only changing them is unavailable.
- The setup screen now recommends server 0.19.0.
- **Server 0.19.0** (`api_level` 25). Watchtower updates it automatically; the new table `drivelens.settings` is created on start, no manual SQL.

## v1.6.0 — 2026-12-07
- **Journey summary card (#90):** a new button on a journey's page opens a portrait recap of the trip: name and dates, the route on a map with start and end, total distance, driving time, energy, average efficiency, the number of charging sessions and their known cost, and the places you stopped at in order (place names applied, long lists shortened to "+N more"). **Save PNG** saves the card as an image on your device; where the device can share files, a share button sends it to other apps. Works on read-only devices and in demo mode. No server update needed.
- **Battery page error:** when the battery data can't be loaded, the page now shows the error with a **Retry** button instead of leaving "Loading…" on screen above the error. No server update needed.
- **Home map title for unnamed places:** when the current place has no name in TeslaMate, Home now shows "Last location" instead of an empty title. No server update needed.
- **New versions load without a private window:** the web app now looks for a new version when you return to it, when the connection comes back and every 30 minutes, and installs it by itself when that loses nothing: right at start-up before you tap anything, or when you switch away from the app while Home is showing with nothing open. While you are on a detail page, in a sheet or typing, it keeps your page and shows **A new version of DriveLens is available · Reload** instead. Other open tabs follow without a forced reload, and the very first visit no longer reloads once by itself. No server update needed.
- **Day timeline (#103):** tap the state badge on Home (Asleep, Online …) to see what the car did all day: a 24-hour bar and a list of driving, charging, awake (on but not driving or charging), asleep and offline times, with the total of each and how often the car woke up. Switch days with the arrows; tap a drive or charge to open it. The parking drain page links to it too, because awake time is when most parking drain happens. Works in demo mode. Needs server update (below); with an older server the badge stays as it is.
- **Frequent places (#106):** a new **Frequent places** card on Home shows where the car arrived most in the last 90 days. **All** opens the full ranking, by arrivals, time spent or charges, over 30 days, a year or all time. Tap a place to see how often and how long you were there, the energy charged there, and its drives (from or to it) and charging sessions; you can rename the place there too. Works in demo mode. Needs server update (below); with an older server the card does not appear.
- **Server:** places with no alias, geofence or address details are now sent as no name (`null`) instead of an empty string, so drives, charges and a journey's drives and stops show "—" instead of a blank place. A journey's total charging cost no longer falls back to yen when the currency of a session is unknown: it is counted in your default currency, like the session itself (before, a journey could show a session in USD and the total in ¥). No database migration.
  - **Day timeline** (`api_level` 23): new endpoint `GET /api/cars/{id}/timeline?date=YYYY-MM-DD&tz=`, built from TeslaMate's `states`, `drives` and `charging_processes`. Read-only; no database migration.
  - **Frequent places** (`api_level` 24): new endpoint `GET /api/cars/{id}/places?days=&sort=&limit=&address_id=`, and `GET /api/drives` / `GET /api/charges` accept `address_id`. Read-only; no database migration.
- The setup screen now recommends server 0.18.0.
- **Server 0.18.0** (`api_level` 24). Watchtower updates it automatically; no database migration.

## v1.5.0 — 2026-11-13
- **Charging type per place (#84):** when TeslaMate doesn't report the charger brand, a Supercharger visit at a place without "Supercharger" in its name was counted as "Other". You can now set the type yourself: on a charge's detail page, tap the place name and choose Automatic, Home, Supercharger or Other under **Charging type**. The choice applies to every charge at that place — past and future — in the monthly report, the 12-month trends, the charging cost stats and the year in review; choose Automatic to go back to the automatic detection. The dialog also shows what the current session is counted as. Renaming a place is no longer needed for this. Needs server update (below); with an older server the dialog only renames. Demo mode supports it too.
- **Server** (`api_level` 22): new place charging category endpoints `GET /api/addresses/categories`, `PUT` / `DELETE /api/addresses/{id}/category` (`home` | `supercharger` | `other`); the charge detail adds `category` and `charge_kind`. The API creates the new table `drivelens.address_categories` on start — no manual SQL after the one-time `setup.sql`. If it can't be created, charging types stay automatic and only this setting is unavailable.
- **Data export (CSV / GPX):** a download button in the Drives and Charges toolbars exports every drive or charging session of the current view (selected car, and the place search on Drives) as a CSV file for spreadsheets and bookkeeping — not only the rows loaded on screen, up to 50,000 records. Drive details and journey details export the route as GPX 1.1 with a timestamp on every point (journeys: one track segment per drive). Files are built on your device from your own server's data and work in demo mode too. No server update needed.
- **Setup hints point to `setup.sql`:** when notifications aren't enabled on the server, Settings → Notifications now says to run `deploy/setup.sql` once as the TeslaMate DB admin and restart drivelens-api, instead of the old `deploy/drivelens-v0.16.0.sql`.
- **Legacy files removed:** `deploy/drivelens-init.sql`, `drivelens-v0.6.0.sql`, `drivelens-v0.6.1.sql`, `drivelens-v0.7.0.sql`, `drivelens-v0.16.0.sql` and the unused systemd unit `api/drivelens-api.service` are gone; `setup.sql` (plus the API's own startup migration) replaces the SQL files, and Docker is the only supported deployment. Very old installs that still need them can find them in git history and older release tags.
- **Several cars — notification opens the right car:** tapping a trip or parking-drain notification now switches to the car it is about, so going back from the drive shows that car's list. No server update needed.
- **Several cars — consistent cold start:** when the app starts straight into Drives, Journeys or Charges, the list now loads the remembered car (the one shown in the header and used for month totals) instead of every car. No server update needed.
- **Login gates (Cloudflare Access, oauth2-proxy) are recognised:** when a login page answers instead of drivelens-api — a redirect to the gate's sign-in, or a non-JSON 401/403 — the connection test now says the server seems to be behind a login gate, explains that the web app only works through one when the web app and the API share one address behind it, and links to the install guide; before, it showed a CORS, "invalid token" or "not a DriveLens API" error. In the app, an expired gate session now says "sign in again" instead of "Invalid token (401)". The API's own errors keep their messages, and a gate never signs the device out (#82). No server update needed.
- **Expired login-gate sessions recover with a reload:** the installed web app no longer replaces a page load's 401 or redirect with the cached app, so reloading shows the gate's login page again. The cached app is still used when the network is down (offline start) or the site answers with a server error (5xx, e.g. a tunnel's 502 while the web server is down). No server update needed.
- **Install guide:** the login-gate notes are now their own appendix for internet-facing setups, with the requirements spelled out — a fixed hostname (Quick Tunnels / `trycloudflare.com` don't work), the Server URL equal to the page address, and the tunnel pointing at the web server rather than the API port (en / ja / zh).
- **Demo mode follows the server's rules:** the in-browser demo now applies the same limits and answers as drivelens-api — journey notes up to 2,000 and charging-cost notes up to 500 characters, at most 1,000 drives per dismissed suggestion, duplicate drives counted once when a journey is created or edited, a journey rename with no name leaves the name as it is, removing a place name that does not exist answers "no alias", and `/api/health` reports the full server status. No server update needed.
- **Server:** the 503 hints for missing web-push tables and the dismissed-suggestions table now say to run `deploy/setup.sql` and restart the API, like the other features. Text only; no database migration.
  - Removing a place alias or a manual charging cost with an id above the 32-bit range (`DELETE /api/addresses/{id}/alias`, `DELETE /api/charges/{id}/cost`) now answers 404 and deletes nothing; before, the id wrapped around and could remove another place's alias or another session's cost. No database migration.
- **Server:** drives, charges, journeys, the monthly report, trends, charging cost stats and year in review keep working when the place-alias table `drivelens.address_aliases` is missing or not readable — they show places without aliases instead of failing with HTTP 500. The alias endpoints and journey speed bands now answer 503 with a setup hint instead of 500 when their tables are missing. No database migration.
- The setup screen now recommends server 0.17.0.
- **Server 0.17.0** (`api_level` 22). Watchtower updates it automatically; no database migration.

## v1.4.3 — 2026-11-05
- **Year in review HTTP 500:** opening the annual report no longer fails on every car. The handler had decoded TeslaMate `cars.id` (`smallint`) as `i64`, which sqlx rejects before any aggregation — including partial years with only a few months of data. Uses the same `SELECT 1` existence check as the monthly report. `api_level` unchanged (21).
- The setup screen now recommends server 0.16.3.
- **Server 0.16.3** (`api_level` 21, unchanged). Watchtower updates it automatically; no database migration.

## v1.4.2 — 2026-11-05
- **Vampire drain % precision:** pack-% (segment loss, 合计损耗, 停车日均 / ring, push threshold) is derived from rated-range loss ÷ full rated range (same ratio as battery health), at 0.1% steps. Flat integer SoC with a real km drop no longer shows "−0%"; values that round to 0.0 with range evidence show "<0.1%". Falls back to SoC delta only when range is missing. `api_level` unchanged (21).
- The setup screen now recommends server 0.16.2.
- **Server 0.16.2** (`api_level` 21, unchanged). Watchtower updates it automatically; no database migration.

## v1.4.1 — 2026-11-05
- **Vampire drain on real TeslaMate data:** parked periods are split around charging sessions instead of dropping any gap that touched a charge (home overnight charging no longer zeroes the Home card). Stale open `charging_processes` rows (`end_date IS NULL` older than 48 hours) are ignored so they cannot extend to "now" and blank every park. Timestamps are formatted as naive UTC like the rest of the API.
- The setup screen now recommends server 0.16.1.
- **Server 0.16.1** (`api_level` 21, unchanged). Watchtower updates it automatically; no database migration.

## v1.4.0 — 2026-11-05
- **Vampire drain (parking drain):** Home shows average daily SoC lost while parked between drives (gaps that included a charge are excluded), with a detail page of recent parked periods. Settings → Notifications adds an optional alert (default off) when one parked period loses more than a threshold you set (default 5% SoC). Demo mode includes sample periods.
- **Charging cost stats:** Home card with 12-month spend, average ¥/kWh, ¥/100 km and charged energy; a detail page adds home / Supercharger / other unit prices and monthly spend / ¥/100 km charts. Uses manual costs when set, otherwise TeslaMate. Does not replace the monthly report (still the place for one-month MoM deltas). When some sessions have no cost, a one-line warning appears under the grid.
- **Battery health trend:** detail page Trend pane (%/10k km, %/yr, 100k/200k km projections); home card sparkline + rate chip when the server is level ≥ 19.
- **Year in review:** annual totals, monthly distance chart, highlights, and year-over-year when prior-year data exists. Entry from the monthly report; optional Home link in Dec–Jan. Partial years show “data since &lt;month&gt;”.
- **TPMS history chart:** tap the home TPMS tile to open pressure trends for 7 / 30 / 90 days (hourly or daily buckets). Threshold line matches the home low-pressure warning.
- **Back navigation keeps scroll position** on the parent page (anchor-based restore while async Home cards finish loading).
- The setup screen now recommends server 0.16.0.
- **Server 0.16.0** (`api_level` 21; recommended, Watchtower updates it automatically). Additive columns on `drivelens.push_subscriptions` (`vampire_drain`, `vampire_threshold_pct`) are applied on API start when the role can ALTER — no manual SQL after the one-time `setup.sql`. Older servers keep working; new features stay hidden until you update:
  - **Vampire drain:** `GET /api/cars/{id}/vampire?days=&tz=` (level 17); optional push fields above.
  - **Charging costs:** `GET /api/cars/{id}/charging-costs?months=&tz=&currency=` (level 18).
  - **Battery trend:** `tm.trend` on `GET /api/cars/{id}/battery` (level 19).
  - **Year in review:** `GET /api/cars/{id}/year-review` (level 20).
  - **TPMS history:** `GET /api/cars/{id}/tpms-history?days=&tz=` (level 21); `positions.date` bounded for BRIN.

## v1.3.1 — 2026-10-29
- **Home tire pressure layout:** the four wheels are now the fourth tile in the 2×2 home grid (front axle on top, rear below), matching the other status tiles. A low wheel uses the warning color and a warning icon on the tile title; turning the feature off restores the previous three-tile row.
- **Settings:** tire-pressure options moved out of the Journeys card into their own Tire pressure card.
- No server update needed.

## v1.3.0 — 2026-10-29
- **Place search on Drives and Journeys:** a search field above the list filters by place name (or journey name). The same query stays when you switch between the two tabs; suggestions and the month jump hide while you search. Clearing is the × inside the field.
- **Speed color upper limit is now a number you type** (30–250 km/h, default 120) instead of fixed presets. The drive detail map has the same speed / plain color toggle as journeys (shared setting).
- **Tire pressure on Home:** when the car reported pressures on a recent drive, the home card shows the four wheels (FL / FR / RL / RR) and how long ago they were measured. Below a threshold you set (default 2.5 bar, 1.5–4.0), that wheel is highlighted and a short warning appears. Toggle and threshold live in Settings. Demo mode includes a low front-left wheel so the warning is visible.
- **Install guide:** new unofficial appendix for putting the web app and API behind an auth proxy (oauth2-proxy / Cloudflare Access / Traefik ForwardAuth) on the same origin. Root path only; sub-path installs are not supported.
- The setup screen now recommends server 0.15.0.
- **Server 0.15.0** (`api_level` 16; recommended, Watchtower updates it automatically; no database changes). Older servers keep working — search and tire pressure stay hidden until you update:
  - **Place search:** `GET /api/drives?q=` and `GET /api/journeys?q=` (trim, max 100 characters, case-insensitive match on place / journey names).
  - **Tire pressure:** optional `tpms: {date, fl, fr, rl, rr}` (bar) on `GET /api/cars/{id}/status`, taken from the latest drive that recorded pressures (cached ~5 minutes).
  - **Monthly report Superchargers:** a DC charge counts as a Supercharger when `fast_charger_brand` is Tesla, or `fast_charger_type` starts with `tesla`, or the place name matches Supercharger / 超充 / スーパーチャージャー / tesla. Non-Tesla DC chargers are no longer counted as Superchargers.

## v1.2.3 — 2026-10-26
- **Journey notes can be cleared again:** emptying the note in a journey's edit dialog now removes it. Before, the old note stayed. This works with any server version; server 0.14.1 also accepts `null` to clear the note.
- **A short server or database hiccup no longer signs devices out:** the app now forgets its saved connection only when the server really rejects the device token (401 `unauthorized`), not on 5xx errors or network failures.
- **Sign-out text:** the English confirmation said nothing changes on the server. All three languages (English, 中文, 日本語) now say that signing out also disconnects this device on the server and revokes its access, removes the local data, and leaves the data on the server untouched. Connections that use the server token get their own text (only local data is removed).
- The setup screen now recommends server 0.14.1.
- **Server 0.14.1** (`api_level` 15, unchanged; recommended, Watchtower updates it automatically; no database changes):
  - **Monthly report notifications fixed:** the VAPID signature of every notification is now valid for 12 hours, independent of how long the push service keeps the message. Before, the monthly reminder (kept for 3 days) was signed for 72 hours, which push services reject (RFC 8292 allows at most 24 hours), so the first monthly reminder on November 1 would have failed. Trip summaries were at the 24-hour limit and are now well below it.
  - **Device sign-ins survive database hiccups:** a database error during the 5-minute device reload no longer turns device auth off and clears the device list; the current list is kept. If device auth really is unavailable, device tokens get `503 device_auth_unavailable` instead of `401`, so apps keep their connection. Unknown or revoked tokens still get `401`.
  - **Journeys:** `PATCH /api/journeys/{id}` with `"note": null` clears the note; leaving `note` out keeps it, as before.

## v1.2.2 — 2026-10-25
- **Demo mode:** the demo car's home is now an obviously fictional place, 「🗼 Demo Home」 at Tokyo Tower (東京タワー（デモ）), instead of a made-up spot on a residential street that could look like someone's real house. The office moves to Haneda Innovation City (羽田イノベーションシティ), so the commute stays about 14 km. The demo drives, charging, journeys and reports were rebuilt on real road routes from the new places.
- README screenshots retaken from the new demo data.
- No server update needed.

## v1.2.1 — 2026-10-24
- **Back button:** the Android back button and the browser's back button now go back inside the app instead of closing it or leaving the page. Back first closes an open sheet, menu or share preview (or leaves select mode), then returns from a detail page (drive, charge, journey, report, battery) to the screen it was opened from, and from the Drives, Charges or Settings tab to Home. The installed Android app closes only when you press back on Home. Lists keep their scroll position when you come back.
- No server update needed.

## v1.2.0 — 2026-10-23
**Every device now signs in with its own token**, so a lost phone can be disconnected without changing the server token everywhere.
- **Automatic switch:** with drivelens-api 0.14.0+, the app replaces a saved server token with a token of its own for this device the next time it starts. Nothing to do.
- **Setup with a pairing code:** the second field now takes a **pairing code** (for example `7KQ2-M9XD`) or the server token. A connected device creates the code in **Settings → Devices → Add device**; it is valid for 10 minutes and works once. With a server token, the app exchanges it for a device token and does not keep it. Older servers keep working with the server token; a code shows a hint to update the server.
- **Settings → Devices:** every connected device with its last use and address, a "This device" mark and a read-only badge. ⋯ renames or disconnects a device; **Disconnect all other devices** signs out everything else.
- **Read-only devices** (for family or a car screen, optionally expiring after 7 or 30 days): everything can be viewed, and editing entry points (place names, charging costs, journeys, covers, suggestions) are hidden.
- **Sign out of this device** (Settings): removes the connection, cached data and the notification subscription from this device and disconnects it on the server. A device that was disconnected elsewhere returns to the setup screen with a message and its cached data removed.
- Settings → Server no longer shows the saved token; leave the field empty to keep the current connection. Switching to another server clears the old server's cached data.
- Demo mode includes the device section (offline, nothing is sent).
- **Server 0.14.0** (`api_level` 15) — device auth. Apps older than 1.2.0 keep working unchanged:
  - **Device tokens:** each device can get its own token (`dlt_…`); the server stores only a hash. Devices can be listed, renamed and revoked one by one (`/api/auth/devices`), so a lost phone no longer means changing `.env` on every device. Rotating `API_TOKEN` does not sign devices out.
  - **Pairing codes:** a connected device creates a short code (`XXXX-XXXX`, 10 minutes, single use) that signs a new device in without typing the server token there. Codes can create **read-only** devices, optionally expiring after a number of days.
  - **`DRIVELENS_OWNER_KEY_MODE`:** `full` (default, as before) or `pair-only` — the server token then only adds and manages devices, and is not even checked after too many failed attempts, while device tokens keep working.
  - Removing a device also removes its notifications. The server token is compared in constant time regardless of its length.
  - **Database:** two new tables in the `drivelens` schema (`devices`, `pairing_codes`) and a `device_id` column on `push_subscriptions`, created by the API on start. Servers where the API account cannot create tables keep working as before with the server token, but device auth stays off (the log says `device auth disabled`).
  - **Upgrade note:** if your server was set up with the older SQL files, the `drivelens` tables may be owned by the TeslaMate admin and `drivelens_ro` may lack `CREATE` on the schema. Re-run the current [`setup.sql`](https://github.com/zzflsxygod/drivelens/blob/main/deploy/setup.sql) once as the admin (or just `GRANT USAGE, CREATE ON SCHEMA drivelens TO drivelens_ro;` and the table-ownership handover, see [install guide, Upgrading to 0.14.0](https://github.com/zzflsxygod/drivelens/blob/main/docs/install.md#upgrading-to-0140)), then restart drivelens-api; the log then shows `device auth enabled`.

## v1.1.2 — 2026-10-23
- **DriveLens is now open source** under the [GNU AGPL-3.0-or-later](https://github.com/zzflsxygod/drivelens/blob/main/LICENSE). Source code, install guide, releases and issues are all in one place: [zzflsxygod/drivelens](https://github.com/zzflsxygod/drivelens). The old `drivelens-releases` repository is retired.
- **Links updated:** the install guide (including the Tailscale section), "Releases & changelog" and feedback links in the app now open the main repository.
- **Install guide rewritten** (English, 中文, 日本語): https via Cloudflare Tunnel or `tailscale serve`, notifications, automatic updates with Watchtower, environment variables, troubleshooting and uninstall.
- **Text fix:** the setup screen said the saved token could be cleared in Settings. It now explains the actual way: clear this site's data in the browser settings.
- **Settings → Help & feedback:** new "Source code (AGPL-3.0)" and "Third-party licenses" links.
- **Hardening:** stricter Content Security Policy in the Windows/Android app shell (`base-uri`, `form-action`), safer rendering of values in a few menus and the report deep link, and Android backups of app data turned off.
- **Server 0.13.1** (recommended; Watchtower updates it automatically):
  - Failed-login limit: the client address is now the connection's own address; `CF-Connecting-IP` / `X-Forwarded-For` are only used with the new `DRIVELENS_TRUST_PROXY_HEADERS=true` and only from a local proxy. A correct token is always accepted, even while the limit is active, so you can never lock yourself out. The tracking table is size-limited.
  - Notifications are only sent to the push services browsers use (Chrome/Edge, Firefox, Safari; more via `DRIVELENS_PUSH_HOSTS`), never to internal addresses, and without following redirects. Error messages show only the HTTP status.
  - The default contact sent to push services now points to the main repository. The Docker image includes the licenses of all bundled libraries (`/usr/share/doc/drivelens/THIRD_PARTY_LICENSES.txt`).
  - No database changes; `api_level` stays 14, so 0.13.0 keeps working with this app.
- **Credits:** the battery-health calculation is derived from TeslaMate (AGPL-3.0-or-later); demo routes © OpenStreetMap contributors (ODbL), elevation Copernicus DEM via Open-Meteo (CC BY 4.0).

## v1.1.1 — 2026-10-22
- **Privacy:** removed a legacy URL parameter that could set the server address and token from the page address (`?api=…&token=…`). The app no longer reads them from the URL at all; if such a link is opened, the parameters are removed from the address bar immediately and ignored, and an installed app answers it from its local cache without sending the address over the network. Your server address and token stay only on your device and are sent only to your own server.
- No server update needed.

## v1.1.0 — 2026-10-22
**Battery health now uses the same method as TeslaMate's "Battery Health" dashboard**, so DriveLens shows the same number you see in Grafana (which many owners find close to what a Tesla service centre measures).
- **Home card:** battery health % as the big number, current and new usable capacity (kWh), degradation % and charge cycles.
- **Battery page:** health, degradation, current / new capacity, cycles and the rated consumption factor; new charts **Capacity by mileage** and **Capacity over time** (one dot per day, half-month median line, new-capacity reference line).
- **How it is calculated** (exactly as TeslaMate): capacity per charging sample = rated range × rated consumption ÷ usable battery level; current = average of the latest 100 charging samples; new = the highest value at the end of any charge; health = current ÷ new. The one difference: obviously wrong samples outside 20–150 kWh are ignored, so a single bad battery reading cannot distort the maximum.
- **New capacity can be set by hand** (kWh, like TeslaMate's `custom_kwh_new`, e.g. from a service-centre report). A full-range baseline (km) you set in an earlier version is converted to kWh automatically.
- With an older server, or too little charging data, the app keeps showing the previous range-based estimate.
- **Server update needed:** drivelens-api **0.13.0** (`docker compose pull && docker compose up -d`, or automatic with Watchtower). Read-only as before; no database change.

## v1.0.2 — 2026-10-20
- **Fixed on iPhone / iPad (app added to the home screen):** the area under the status bar showed a blurred, see-through band above the header. The header is now one solid bar that reaches up under the status bar (clock / notch / Dynamic Island), with the divider line only at its bottom edge; content no longer shows through while scrolling. Light and dark themes both match the status bar.
- No server update needed.

## v1.0.1 — 2026-10-20
- **Fixed on iPhone / iPad:** renaming a journey (and renaming a place or entering a charging cost) could show no input box. The edit sheet now always stays above the on-screen keyboard, the keyboard opens right away and the page no longer zooms in. Enter saves, Esc cancels.
- The pencil buttons are easier to tap on phones.
- Battery health: an invalid baseline value and a failed "create journey" from a suggestion now show an inline message instead of a browser pop-up.
- No server update needed.

## v1.0.0 — 2026-10-20
**DriveLens 1.0.0, the first stable release.**

DriveLens is a companion app for [TeslaMate](https://github.com/teslamate-org/teslamate). Open the web app at **[https://drivelens-app.oharuru.com](https://drivelens-app.oharuru.com)** on any phone or computer and add it to your home screen (PWA). It talks directly to a small read-only API on your own server, so your token and data never pass through any DriveLens service. You can also [try the demo](https://drivelens-app.oharuru.com/?demo) without a server.

**Highlights**
- **Overview:** battery level and range, odometer, software version, outside / inside temperature, current location on a map, this month at a glance.
- **Drives and charging:** endless lists with month headers, route maps coloured by speed, charging curves, weather per drive, energy by speed band, your own place names and charging costs (any currency).
- **Journeys:** group drives into trips (with automatic suggestions), cover photo, notes and a share card.
- **Monthly reports:** distance, energy, charging cost, home vs. Supercharger split, daily breakdown, footprint map, 12-month trends; battery health curve.
- **Maps:** OpenFreeMap basemaps in light and dark, place labels in your language.
- **Push notifications:** a trip summary when a drive ends and a monthly-report reminder on the 1st, each switchable (Android, desktop, iPhone / iPad on iOS 16.4+ from the home screen).
- **Demo mode:** every feature with a fictional car, entirely in your browser.
- **Languages and themes:** English, 中文, 日本語; light and dark themes that follow your system or can be set in Settings; the new instrument-style “Telemetry” design.
- **Secure access guidance:** the setup screen and install guide explain how to give your server an https address with Cloudflare Tunnel or `tailscale serve` (Tailscale).
- **New in this version:** the “Support DriveLens” card at the bottom of Settings ([Buy Me a Coffee](https://buymeacoffee.com/zzflsxygod)).

**Server / install**
- Server: drivelens-api **0.12.0** (no update needed if you already run it). Public image `ghcr.io/zzflsxygod/drivelens-api` for amd64 and arm64.
- New installs: [install guide](https://github.com/zzflsxygod/drivelens-releases/blob/main/docs/install.md) ([中文](https://github.com/zzflsxygod/drivelens-releases/blob/main/docs/install.zh.md) · [日本語](https://github.com/zzflsxygod/drivelens-releases/blob/main/docs/install.ja.md)), with `deploy/setup.sql` (one-time read-only database account) and `deploy/docker-compose.drivelens.yml`. TeslaMate's own tables are never modified.

**Support:** DriveLens is free to use and built by one person. If it helps you, [buy me a coffee](https://buymeacoffee.com/zzflsxygod) ☕

**中文摘要：** DriveLens 1.0.0 是第一个正式版。网页版 [https://drivelens-app.oharuru.com](https://drivelens-app.oharuru.com) ，包含首页概览、行程与充电、旅程、月度报告、地图、演示模式、推送通知（行程小结 / 月报提醒）、中英日三语、浅色 / 深色主题和全新的 Telemetry 界面；安装指南介绍了用 Cloudflare Tunnel 或 `tailscale serve` 提供 https 的方法。设置页底部新增「支持 DriveLens」（Buy Me a Coffee）。服务器保持 0.12.0，无需更新。

**日本語の概要：** DriveLens 1.0.0 は最初の正式版です。ウェブ版 [https://drivelens-app.oharuru.com](https://drivelens-app.oharuru.com) で、概要、走行と充電、旅程、月次レポート、地図、デモモード、プッシュ通知（走行サマリー / 月次レポートのお知らせ）、日中英の 3 言語、ライト / ダークテーマ、新しい Telemetry デザインを利用できます。インストールガイドでは Cloudflare Tunnel や `tailscale serve` で https 化する方法を説明しています。「設定」の一番下に「DriveLens を応援する」（Buy Me a Coffee）を追加しました。サーバーは 0.12.0 のままで更新は不要です。

## v0.17.4 — 2026-10-20
- Home: the three tiles on the vehicle card (odometer, software, outside / inside temperature) always stay on one line, even on small phones; temperatures are shown in whole degrees (e.g. `20° / 22°`) and long values shrink slightly to fit.
- No server update needed.

## v0.17.3 — 2026-10-20
- Settings: once your server is set up, the **Server** section folds into one compact row (status dot, host name, app / server version). Tap it to change the address or token, test the connection or check the server version. It opens by itself when the server can't be reached or isn't set up.
- Settings order: Display, Journeys and Notifications come first; Server and Demo mode moved down, just above Help & feedback.
- No server update needed.

## v0.17.2 — 2026-10-20
- Setup screen: clearer note on why the server address must be https: the web app runs on https, so browsers block any http address, including LAN and Tailscale IPs. Tailscale users can get a free https address with `tailscale serve`; the note links to the new guide section.
- Install guide: step-by-step Tailscale setup for the web app (MagicDNS + HTTPS Certificates, `tailscale serve --bg 8080`, the `https://<machine>.<tailnet>.ts.net` address, Chrome's local network prompt).
- No server update needed.

## v0.17.1 — 2026-10-20
- Settings > Display: the setting labelled "Map theme" is now called **Theme** — it always switched the whole app (and the map follows it). Options: Follow system (default) / Light / Dark.
- No server update needed.

## v0.17.0 — 2026-10-20
- **New look**: a cleaner, instrument-style design across every screen (home, drives, journeys, charges, monthly report, battery, settings, setup and the share card). Light and dark are both fully designed and still follow your system setting (or the theme chosen in Settings).
- Numbers use a monospaced font so values line up; line icons replace the emoji; calmer basemap in light mode and restyled map controls; higher text contrast.
- Settings are grouped into sections (Server, Display, Journeys, Notifications, Help & feedback).
- The web app shows "new version available" as before; tap Reload to switch.
- No server update needed.

## v0.16.0 — 2026-10-20
- **Notifications** (web app): Settings → Notifications. A **trip summary** when a drive ends (distance, time, energy, from → to) and a **monthly report** reminder on the 1st; each can be turned off separately, and tapping a notification opens that trip or report. Includes a "send test notification" button. iPhone / iPad: iOS 16.4+, added to the Home Screen.
- Server 0.12.0: sends the notifications (detects finished drives every minute, read-only). It creates two new tables in the `drivelens` schema by itself; no configuration needed (see the install guide, section 7).
- The web app is offered only at [https://drivelens-app.oharuru.com](https://drivelens-app.oharuru.com) (no more web zip in the releases).

## v0.15.1 — 2026-10-20
- Public home for DriveLens: this repository (install guide, setup files, changelog, issue tracker).
- The install guide no longer needs the source code: the server runs the prebuilt image `ghcr.io/zzflsxygod/drivelens-api`.
- App: install-guide link in the setup screen and a new "Help & feedback" section in Settings (install guide in your language, releases, feedback).
- Web app: `?demo` opens demo mode directly ([https://drivelens-app.oharuru.com/?demo](https://drivelens-app.oharuru.com/?demo)).
- No server update needed.

## v0.15.0 — 2026-10-20
- **Web app (PWA)** at [https://drivelens-app.oharuru.com](https://drivelens-app.oharuru.com): works in any modern browser and can be installed to the home screen (also on iPhone / iPad). Share cards are downloaded or shared with the system share sheet; cover photos are picked from files.
- The setup screen explains the web requirements (https, CORS) and tells apart blocked cross-origin requests, http addresses, certificate / connection errors and being offline.
- Server 0.11.0: `DRIVELENS_CORS_ORIGINS` (allows the official web app and the Windows / Android apps by default). No database changes.

## v0.14.2 — 2026-10-20
- Demo mode: the bar with the Exit button stays fixed at the top while scrolling.
- Sticky month headers are no longer partly hidden under the top bar.
- Android: portrait only.

## v0.14.1 — 2026-10-20
- All dropdowns and menus stay inside the screen: they align to the nearest edge, open up or down depending on the space, scroll inside when long and follow rotation / keyboard.

## v0.14.0 — 2026-10-19
- **Android app** (APK / AAB): edge-to-edge layout, back gesture, saving and sharing share cards, photo picker for covers.

## v0.13.1 — 2026-10-19
- Demo mode keeps its data completely separate from your real server (selected car, caches, battery baseline).
- Server 0.10.1: journey suggestions work without a car filter again.

## v0.13.0 — 2026-10-19
- **Demo mode**: try every screen with a fictional "Demo Car" and Tokyo-area sample data, offline, without a server.

## v0.12.0 – v0.12.5 — 2026-10-19
- Unified glass-style controls (back button, page headers, pills, edit chips) with animations.
- Sliding segmented switches with direction-aware transitions (Drives / Journeys).
- Month switcher pill; page titles in the sticky header; flicker-free month changes in the report.
- Overlay scrollbar that no longer narrows the layout; consistent spacing between sections.

## v0.11.0 – v0.11.2 — 2026-10-19
- **Languages: English, 中文, 日本語** (follows the system by default, can be changed in Settings).
- Install guide in English and Japanese.
- New list toolbar (segmented control, round icon buttons, popover menus) and a matching car selector.

## v0.10.0 — 2026-10-19
- **Self-hosting for every TeslaMate user**: one `setup.sql` (read-only account + `drivelens` schema); the API creates and upgrades its tables automatically and disables only the affected features if something is missing.
- First-run setup screen with a connection test that explains what's wrong (wrong token, unreachable, not a DriveLens server, too old).
- Protection against token guessing: 10 wrong tokens from one IP within 10 minutes → temporarily refused (HTTP 429).

## v0.9.0 – v0.9.1 — 2026-10-19
- **Battery health**: degradation curve on the home screen and a detail page; baseline is the factory rated range (or the highest seen), adjustable per car; never above 100%.
- Monthly report: footprint map and 12-month trends.

## v0.8.0 — 2026-10-16
- New visual style: soft gradients, glass cards and a floating bottom bar (light and dark).

## v0.7.0 – v0.7.4 — 2026-10-16
- **Journeys, part 2**: cover image (map snapshot or your own photo, stored as a small JPEG), notes, share card (1080×1350), weather for each drive (Open-Meteo), energy by speed band.
- Continuous speed-coloured routes at every zoom level, also on covers and share cards.

## v0.6.0 – v0.6.3 — 2026-10-16
- **Journeys**: combine drives into trips, with automatic suggestions that can be dismissed.
- Infinite scrolling lists with sticky month headers and "jump to month"; scroll position is kept when going back.
- Back-to-top button; tapping the active tab scrolls to the top.

## v0.5.0 – v0.5.1 — 2026-10-16
- **Monthly report**: overview with changes vs. last month, energy and cost split (home / Supercharger / other), daily chart and calendar, records.
- The app checks the server version and hides features the server doesn't support yet instead of failing.

## v0.4.0 — 2026-10-16
- Manual charging costs per session, per-currency statistics, default currency based on location.

## v0.3.0 – v0.3.2 — 2026-10-16
- Home screen: car status, battery, range, odometer, software version, last drive and charge, monthly and total statistics; fast loading with cached data.
- Charging curve (power and state of charge).

## v0.1.0 – v0.2.0 — 2026-10-15
- First version: charging sessions, drives and route maps (MapLibre + OpenFreeMap), light / dark theme, map label language, custom place names.
