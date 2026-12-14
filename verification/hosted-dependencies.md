# Hosted-service dependencies at the pinned upstream revision

Revision: `0674580efe916bd6853dcaa52ec452f4b052f10b`. All `path:line` citations are at that commit, read with
`git show <rev>:<path>`. Scope: OSS `server/`, `electron/`, `companion/`, `packages/`, `shared/`, `src/` (web UI served by
the server), plus `connector/`. `enterprise/` exists at the revision and was **not** analyzed. `cloudflare/` (the vendor's
own Workers) is cited only where it names the far side of a contract.

Legend for disposition: **PRESERVE** = preserve-as-user-authorized; **REPLACE** = replace-with-standalone-equivalent;
**OFF** = disable-by-default; **CONFLICT** = open-product-conflict (needs an explicit decision per tasks/plan.md).

Upstream's own destination table is `apps/docs/content/docs/security/analytics.mdx:97-114`; the "still third party" list
is `apps/docs/content/docs/self-hosting/index.mdx:58-71`. Every entry below was checked against code, not only docs.

---

## A. Telemetry and analytics (vendor: PostHog project owned by the vendor)

### A1. Web UI page events (posthog-js)
- **Destination:** `https://us.i.posthog.com`, `src/lib/analytics.ts:88`; project key `src/lib/analytics.ts:7`.
- **Trigger:** any page of any server (desktop window, browser to self-hosted server) once `usageEventsMayStart()`
  (`src/lib/usage-data.ts:63`); `app_first_open`/`app_opened` on start (`src/lib/analytics.ts:117-119`), plus `track(...)` calls.
- **Mandatory/opt-in:** **opt-out, default ON.** `localUsageChoice()` is true unless opted out (`src/lib/usage-data.ts:21-30`);
  server side `privacy.usageData` absent = on (`shared/privacy.ts:28-33,63,69`). Off: Settings → Privacy, `config.json`
  `privacy.usageData:false`, `privacy.offTheGrid:true`, env `OMB_TELEMETRY=0`, `DO_NOT_TRACK=1`, `OMB_OFF_THE_GRID=1`
  (`shared/privacy.ts:44-58`).
- **Credential/data:** vendor public write key; events + PostHog device facts, random distinct id (analytics.mdx:126-139).
  Autocapture/pageview/flags disabled (`src/lib/analytics.ts:89-104`).
- **Callers:** `src/lib/analytics.ts:66-80` (`initAnalytics`), `followSwitch` `:48`.
- **Alternative in pinned code:** none for redirect (host hard-coded); only off switches.
- **Mobile constraint:** none (web UI only).
- **Disposition:** **OFF** — default-on vendor telemetry; standalone must not send without consent.
- **FLAG (no explicit authorization):** the first-run box is pre-ticked (analytics.mdx:62-66), and whenever the welcome
  is *not due* on that page (remote client, a member who cannot save, hosted member, legacy done) the gate passes
  (`src/components/onboarding/WelcomeGate.tsx:24-26` → `src/lib/usage-data.ts:85-89`) and events flow under the default
  ON with **no question shown**. `settleAnalyticsChoice()` also stores `true` when the welcome finishes without asking
  (`src/lib/usage-data.ts:93-97`, `src/components/onboarding/WelcomeFlow.tsx:82-83`).

### A2. Desktop launch stages
- **Destination:** `https://us.i.posthog.com/i/v0/e/`, `electron/launch-analytics.mjs:10-11`.
- **Trigger:** every packaged desktop launch (`electron/main.mjs:1188` `launchAnalytics.stage("server_ready")`, stages at
  `electron/launch-analytics.mjs:14-16`). Silenced for dev/CI (`electron/launch-analytics.mjs:38-40`).
- **Opt-in?** Follows usage data (default on); held in memory until first-run answer (analytics.mdx:62-66). Same env switches
  (`electron/desktop-privacy.mjs:8-14,25`).
- **Data:** stage, reason, version, OS, install analytics id (`electron/launch-analytics.mjs:1-4`).
- **Alternative:** none. **Mobile:** n/a. **Disposition:** **OFF**.

### A3. Daily check-in (`app_active`) — server and desktop
- **Destination:** `https://us.i.posthog.com/i/v0/e/`, `server/daily-checkin.ts:14-15`; desktop sends via
  `electron/desktop-active.mjs:33` → `sendDesktopEvent` in `electron/launch-analytics.mjs`.
- **Trigger:** server: first page open per local day (`server/daily-checkin.ts:56-75`, wired at
  `server/index.ts:12149` `opened: () => void dailyCheckin?.opened()`); constructed for every non-desktop, non-source,
  non-CI server (`server/index.ts:789`, `server/daily-checkin.ts:29-31`). Desktop: while a window is in view, once a day
  (`electron/desktop-active.mjs:22-37`).
- **Opt-in?** **opt-out, default ON, never asked.** `dailyCheckinChoice = config?.dailyCheckin !== false`
  (`shared/privacy.ts:63,71`; desktop `electron/desktop-privacy.mjs:26`). `DO_NOT_TRACK` does **not** disable it
  (`shared/privacy.ts:50-53`). Off: `OMB_DAILY_CHECKIN=0`, `privacy.dailyCheckin:false`, Off the grid.
- **Data:** random id, app version, OS, server kind (`docker|self-hosted|my-cloud|team-cloud|hosted`)
  (`server/daily-checkin.ts:71-74`); `$geoip_disable` set; PostHog still sees source IP.
- **Alternative:** none. **Mobile:** n/a.
- **Disposition:** **OFF**.
- **FLAG:** sent without any explicit user authorization (no first-run question; analytics.mdx:33 "Yes, in Settings only"),
  and ignores `DO_NOT_TRACK`.

### A4. @devs bug reports and status polling
- **Destination:** `https://cloud.openmausbot.com/api/bug-reports` and `/api/bug-reports/status`,
  `server/devs-report-send.ts:11-13,99`; redirect `OMB_BUG_REPORT_URL` (`server/devs-report-send.ts:24-36`); staging via
  `OMB_CLOUD_STAGING=1`.
- **Trigger:** a person's message tagging `@devs` (user action); then automatic status questions on timers
  (`server/host/devs-reports.ts:44-59`).
- **Opt-in?** Requires the user to tag @devs, but gated by usage data (default on) (analytics.mdx:40-43).
- **Data:** install id, person's message, bot summary, diagnostics (redacted), optional contact email
  (`server/devs-report.ts:1-3,19-28`).
- **Alternative:** `OMB_BUG_REPORT_URL` to an admin endpoint (pinned code honours https or loopback).
- **Mobile:** none. **Disposition:** **REPLACE** (default to off/none in standalone, keep `OMB_BUG_REPORT_URL`).

### A5. Remote website icons
- **Destination:** `https://logos.composio.dev/api/<slug>` (`shared/skill-burger/apps.ts:36`), Google favicons
  (analytics.mdx:44-47; call site UNCONFIRMED by line).
- **Trigger:** rendering an app tile without a shipped mark; gated by `remoteIconsAllowed()` (`src/lib/usage-data.ts:43`).
- Third-party (Composio/Google), but default-on via usage data. **Disposition:** **OFF** (leak of browsing context/IP by default).

---

## B. Accounts, relay, push and tunnel (vendor control plane `accounts.openmausbot.com`)

Common: `DEFAULT_COMPANION_CONTROL_PLANE_URL = "https://accounts.openmausbot.com"` (`electron/companion-account-service.mjs:53`);
`resolveCompanionControlPlaneURL` returns it for packaged/server use unless `OMB_CONTROL_PLANE_URL` is set
(`electron/companion-account-service.mjs:97-105`). Server always honours the env (`server/tunnel.ts:128`). API paths:
`electron/control-plane-client.mjs:279-500` (`/api/auth/email-otp/...`, `/v1/me`, `/v1/installations`,
`/v1/installations/self/endpoint`, `/v1/installations/self/relay-token`).

### B1. Hosted account email-OTP sign-in for a server's allow-listed users
- **Destination:** control plane `requestOTP`/`verifyOTP` (`server/account-signin.ts:62-88`;
  `electron/control-plane-client.mjs:306-330`).
- **Trigger:** a visitor signs in to a server with a non-empty sign-in allow-list (`server/account-signin.ts:33-35,72-77`).
- **Opt-in?** Only when an admin configures the allow-list. Redirect: `OMB_SIGNIN_SMTP_URL` sends codes from the admin's
  own mail server and contacts no vendor (`server/account-signin.ts:57-61`, `server/sign-in-mail.ts:1,42-44`).
- **Data:** the visitor's email address and OTP to the vendor.
- **Alternative:** yes, `OMB_SIGNIN_SMTP_URL` (+ `OMB_SIGNIN_SMTP_FROM`).
- **Mobile:** none. **Disposition:** **REPLACE** (make SMTP the only standalone path; vendor OTP is an implicit default).
- Inventory: `hosted-sign-in-and-cloud`, `email-integrations`.

### B2. MausBot Relay (phone reach via `relayN.openmausbot.com`)
- **Destination:** grant from control plane `/v1/installations/self/relay-token` (`electron/control-plane-client.mjs:440`);
  relay nodes must match `^relay[1-9][0-9]?\.openmausbot\.com$` (`electron/relay-token.mjs:12,38`,
  `companion/src/e2e/descriptor.ts:9`, `companion/src/e2e/config.ts:33`, `packages/phone-protocol/src/pairing-link.ts:21,28`).
- **Trigger:** `serve --relay` / `account login --relay` sets `OMB_PHONE_RELAY=1` (`server/cli.ts:10,165,714`); relay is
  null unless that env is `1` (`server/phone-relay.ts:173-175`). Desktop: when signed in to a MausBot account and
  pairing phones (`electron/relay-token.mjs:1-3`).
- **Opt-in?** Opt-in on servers. Token refreshed about hourly (`electron/relay-token.mjs:1-11`).
- **Credential/data:** installation credential `omb_install_…` from `openmausbot login` (`server/phone-relay.ts:226-233`);
  sends app version, device counts, kind (`server/phone-relay.ts:233`); relay splices Noise-encrypted bytes it cannot open
  (`server/phone-relay.ts:1-3`).
- **Alternative:** none for production. `OMB_PHONE_RELAY_URL` is documented "Test-only" and only changes where the server
  dials (`companion/src/e2e/config.ts:73-77`, `server/phone-relay.ts:216`); the grant and QR descriptor still require
  `relayN.openmausbot.com`.
- **Mobile constraint:** the pairing-link descriptor validator rejects any relay host outside `relayN.openmausbot.com`
  (`packages/phone-protocol/src/pairing-link.ts:21,28`). That the released app binary embeds the same rule is
  **UNCONFIRMED** from source (the app is not in this repo); the inventory row records it as observed.
- **Disposition:** **CONFLICT** — no administrator-controlled relay is accepted by the shipped phone; standalone must use
  direct HTTPS/Tailscale/LAN pairing instead or keep the vendor relay as an explicit user opt-in.

### B3. Phone push (APNs/FCM via vendor control plane)
- **Destination:** `<controlPlane>/v1/installations/self/push/{register,unregister,send}`
  (`packages/phone-protocol/src/phone-push.ts:24-28`); request built at `server/phone-push.ts:523-531`; default origin
  `server/index.ts:1468` (`defaultControlPlane: DEFAULT_COMPANION_CONTROL_PLANE_URL`).
- **Trigger:** a paired phone registers a device token (`PUT /api/push/device`, `packages/phone-protocol/src/phone-push.ts:13`),
  then each approval/question/sign-in/done alert for a phone without a live stream (`server/phone-push.ts:1-7,457-475`).
- **Opt-in?** **On by default** for every desktop, Cloud and server (`server/phone-push.ts:78-85`) but nothing leaves until a
  phone registers (`server/phone-push.ts:6-7`) **and** an installation credential exists (`server/phone-push.ts:557-600`).
  Off: `OMB_PHONE_PUSH=0` or `features.phonePush:false`. Redirect: `OMB_CONTROL_PLANE_URL` (`server/phone-push.ts:583-586`).
- **Credential/data:** `Bearer omb_install_…` (`server/phone-push.ts:527`); body = APNs/FCM device token, pairing tag,
  collapse id, notification kind + title built from bot/room names, opaque ids, and an optional free-text routine line
  "sent as written, a path or secret included" (`packages/phone-protocol/src/phone-push.ts:1-7`, `server/phone-push.ts:467-474`).
- **Alternative:** another control plane via `OMB_CONTROL_PLANE_URL` + `OMB_PUSH_CREDENTIAL`/`OMB_INSTALLATION_CREDENTIAL`
  (`server/phone-push.ts:43-45,557-591`).
- **Mobile constraint:** delivery to the published apps needs the APNs key for the published iOS topic and the Firebase
  project of `com.openmausbot.companion` (`docs/phone-push.md:81,442,505-530`); an admin cannot obtain those.
- **Disposition:** **CONFLICT** — background/locked-screen delivery to the released app is only possible through the vendor.

### B4. Public address tunnel (`c-<hex>.openmausbot.com` via Cloudflare)
- **Destination:** control plane `/v1/installations/self/endpoint` (`electron/control-plane-client.mjs:420,456,476`); host
  zones `openmausbot.com`, `mausbot.si` (`electron/desktop-companion-client.mjs:51-56`); cloudflared started with a
  connector token (`electron/managed-companion-tunnel.mjs:1,14-15`).
- **Trigger:** `serve --tunnel` / desktop "reach from anywhere" (`server/cli.ts:165,725`; `server/tunnel.ts:129-199`).
- **Opt-in:** yes. Credential: installation credential; data: machine name, platform, app version, kind
  (`server/tunnel.ts:154`); all tunnel traffic transits Cloudflare under the vendor's zone.
- **Alternative:** yes — `--domain HOST`, `--public-url`, `--tailscale` (`server/cli.ts:6,218`), custom domain route
  (`server/routes/custom-domain.ts:4-10`), LAN/Tailscale listeners (`standalone-network-exposure` sources).
- **Mobile:** released Android app pairs with a typed admin HTTPS address (inventory `mobile-standalone-pairing` evidence);
  iOS UNCONFIRMED. **Disposition:** **REPLACE** (admin-owned domain/Tailscale; vendor tunnel not offered in standalone).

### B5. Cloud-home clock check
- **Destination:** HEAD to `https://accounts.openmausbot.com`, `https://relay1.openmausbot.com` (`server/cloud-clock.ts:21,47-58`).
- **Trigger:** only a Cloud home after a suspend/resume (`server/cloud-clock.ts:1-16`, `server/cloud-power.ts:128`).
- Not reachable on a standalone server (Cloud home only). **Disposition:** **OFF** (dead code in standalone).

---

## C. MausBot Cloud / Admin (`cloud.openmausbot.com`, `admin.openmausbot.com`)

### C1. Desktop Cloud account, plans, checkout, Cloud sync/send
- **Destination:** `CLOUD_ORIGIN = "https://cloud.openmausbot.com"` (`electron/cloud-account.mjs:11`), staging
  `electron/cloud-account.mjs:13,16-20` (`OMB_CLOUD_STAGING=1`); API prefix `/api/cloud/desktop/` (`electron/cloud-account.mjs:151`);
  sign-in `/api/cloud/app/sign-in/{start,verify}` (`electron/cloud-signin.mjs:3-4`); checkout opens
  `checkout.dodopayments.com` (`electron/cloud-account.mjs:49`). Cloud homes are Admin-returned `*.fly.dev` origins.
- **Trigger:** user signs in to MausBot Cloud; after that, background refresh cadences (`electron/cloud-account.mjs:27-37`).
- **Opt-in:** yes (sign-in). Credential: `omc_…` account token (`electron/cloud-account.mjs:21`).
- **Alternative:** none (hosted product). **Mobile:** n/a.
- **Disposition:** **OFF** in standalone (hosted product; not part of OSS standalone behavior). Server-side counterparts
  (`server/routes/cloud-connections.ts`, `cloud-send.ts`, `cloud-sync.ts`) not line-audited here: **UNCONFIRMED** destinations
  beyond Admin-provided origins.

### C2. Anonymous plan-offer fetch (signed out)
- **Destination:** `GET https://cloud.openmausbot.com/api/public/config` (`electron/cloud-account.mjs:595-603`).
- **Trigger:** **automatic** when the desktop UI shows promotions/What's New/Cloud offer (`src/components/AppNotices.tsx:237-246`,
  `src/lib/use-cloud-offer.ts:11`, `src/components/CloudAddDialog.tsx:163`); no sign-in needed. Cached 10 min.
- **Data:** none beyond IP/UA. Switch: `promotions` gate (`src/components/AppNotices.tsx:237`); its config key is **UNCONFIRMED**.
- **Disposition:** **OFF** (vendor contact without user action).

### C3. Updates marketing consent
- **Destination:** `POST /api/updates-consent` on the Cloud origin (`electron/cloud-account.mjs:945,950`).
- **Trigger:** person answers the one-time "Get MausBot updates?" (`electron/updates-consent.mjs:1-8`); sends email + install id.
- **Disposition:** **OFF** (vendor marketing; remove the prompt in standalone). Explicit consent, so not flagged as covert.

### C4. MausBot Pages and community template publishing
- **Destination:** Admin `/api/cloud/pages/token` (`server/pages/access.ts:9`) then the pages Worker; community
  `/api/cloud/community/submissions` (`server/share-publish.ts:8`), Admin opens a PR from its own GitHub App (`server/share-publish.ts:1-4`).
- **Trigger:** bot `share` tool `action: "publish"` after the person asks (`server/routes/share.ts:353-360`).
- **Opt-in:** user action; needs desktop MausBot sign-in or Cloud home signature (`server/pages/access.ts:1-5,24-33`).
  Self-hosted: unavailable (`server/share-publish.ts:42-48`, `selfHosted` at `server/index.ts:11891`).
- **Data:** template folder files (skills, paused routines, app names; "no chats, memory, keys or connection addresses",
  `server/routes/share.ts:348`).
- **Alternative:** local export ("Save folder…", `server/routes/share.ts:342-351,359`); repository publishing through a
  user GitHub connection exists in `server/share-github-repo.ts:1-26` (via Composio GitHub toolkit, shapes "not yet checked
  against the live service", `:3-4`).
- **Disposition:** **CONFLICT** for community submission (vendor GitHub App); **REPLACE** pages with Netlify (D) or export.

### C5. Organization portal default
- **Destination:** `DEFAULT_ADMIN_ORIGIN = "https://admin.openmausbot.com"` (`src/lib/onboarding.ts:135`,
  `src/components/OrganizationSettings.tsx:9`), used on click (`src/components/onboarding/beats/OrganisationRow.tsx:102`).
  Hosted workspace env `OMB_ADMIN_URL/WORKSPACE/MEMBERSHIP` (`server/enterprise.ts:103-117`); hosted Slack is a deep link
  only (`server/routes/hosted-slack.ts:1`, `server/hosted-slack.ts`).
- Portal internals are in `enterprise/` (not analyzed). **Disposition:** **OFF** (hide default; operator env only).

---

## D. Vendor-controlled content feeds and updates (GitHub repo `milind-soni/OpenMausBot`)

| # | Destination (file:line) | Trigger | Default / switch | Disposition |
|---|---|---|---|---|
| D1 | Announcements `shared/announcements.ts:15`; images `:17` (loaded by the browser) | page ask at launch and ~hourly (`server/announcements/remote-file.ts:4-6,14`) | ON; `OMB_DISABLE_ANNOUNCEMENTS=1` (`server/announcements/remote-file.ts:13`) | **REPLACE** (bundled/admin feed; no auto fetch) |
| D2 | Release notes `shared/release-notes.ts:12` | same mechanism | ON; same switch | **REPLACE** (bundled) |
| D3 | Upgrade-prompt kill switch `shared/prompts-flag.ts:4` | page ask, hourly (`server/announcements/prompts.ts:1-5`) | ON; `OMB_UPGRADE_PROMPTS=off` | **OFF** (prompts sell vendor Cloud) |
| D4 | Thread-rows remote flag `server/thread-rows/flag.ts:19` | **server timer**: within 1 min of start then hourly, even with no page (`server/thread-rows/flag.ts:7-11`) | ON; `OMB_DISABLE_ANNOUNCEMENTS=1` or `OMB_THREAD_ROWS=off` | **OFF** — vendor can remotely change a storage code path of a running standalone server |
| D5 | Model manifest `server/model-manifest/manifest.ts:15` | hourly/on demand (`:17-19`) | ON; `OMB_DISABLE_MODEL_MANIFEST_FETCH=1` (`:16`) | **REPLACE** (bundled, admin-updatable) |
| D6 | Server update check `server/update-check.ts:5,7` (fetch `:143,152`) | page asks `/api/updates/check` (`src/components/ServerUpdateRow.tsx:50`, `src/components/SidebarProfileMenu.tsx:255`); cached 1 h (`:8`) | ON; channel `OMB_UPDATE_CHANNEL` (`:32-35`); no off switch found (**UNCONFIRMED** none) | **REPLACE** (point at the standalone project's releases or off) |
| D7 | Desktop auto-update `electron-builder.yml:16-19` (GitHub provider) | 15 s after start then hourly (`electron/updater.mjs:345-346`) | ON while `autoUpdates` ≠ false (`electron/updater.mjs:37-38`); packaged only (`:303`) | **REPLACE** (standalone release feed) |
| D8 | Team library `server/team-library.ts:8` | user opens library | user action | **PRESERVE**/REPLACE root |

None sends user data (anonymous GETs, `server/announcements/remote-file.ts:5-6`), but all reveal IP and install activity to GitHub on the vendor's schedule.

---

## E. Managed connected-apps broker (vendor Worker)

- **Destination:** `DEFAULT_MANAGED_COMPOSIO_BROKER_URL = "https://mcp.mausbot.com"` (`electron/managed-composio.mjs:4`), legacy
  `openmausbot-composio.milindsoni201.workers.dev` (`:6`); `/v1/me`, `/v1/installations` (`:86,101`), erase
  `server/composio-broker-access.ts:73`.
- **Trigger:** **every packaged desktop launch** (`electron/main.mjs:3018` → `checkInManagedComposio` `:1199-1201`) and when the
  user deletes their own Composio key (`electron/main.mjs:2725`), unless an own key is set (`electron/managed-composio.mjs:126`).
  Servers: only Cloud home / Team Cloud or explicit `OMB_COMPOSIO_BROKER_URL` (`server/cloud-connected-apps.ts:205-222`,
  `server/index.ts:1374`).
- **Opt-in?** Desktop: **automatic**, registers an installation with empty body `{}` (`electron/managed-composio.mjs:101-105`).
  Off: `OMB_COMPOSIO_BROKER=off` (`electron/managed-composio.mjs:17-20`); redirect: `OMB_COMPOSIO_BROKER_URL`.
- **Credential owner:** vendor's Composio project; broker token per installation; OAuth grants for user apps held by vendor's project.
- **Alternative:** user's own Composio project key (`COMPOSIO_API_KEY` / Settings; `electron/managed-composio.mjs:22-25`;
  `server/composio-project.ts:18`); MCP OAuth servers (`server/mcp-oauth.ts`).
- **Mobile:** none known. **Disposition:** **REPLACE** (own key/MCP); **FLAG**: automatic vendor registration at launch
  without user action (no personal data, but creates a vendor-side installation identity).

---

## F. Other vendor references (no outbound request found or not reachable standalone)
- `connector/install.sh:5-12` documents install from `cloud.openmausbot.com/install.sh` (Cloud connector). **OFF**.
- Included-service relays (Boat, voice, decider, AI credit, X, hosting) only when `OMB_CLOUD_*_URL/TOKEN` are set
  (`server/included-services.ts:1-45`); desktop X relay via parent port (`:6`). **OFF** (hosted plan only).
- `www.openmausbot.com/download` link (`packages/phone-protocol/src/computer-ask.ts:9`), docs links (`src/lib/app-links.ts:6-15`):
  links only, no request.
- Engines' own telemetry: Claude Code and Codex not covered by the switch (analytics.mdx:49-53,141-143); third-party.

---

## G. Third-party, user-authorized integrations (PRESERVE)
- AI providers (OpenAI, Anthropic, Groq, OpenRouter, Google, xAI, …) through user CLIs/keys.
- Composio with the user's own project key: `server/composio-project.ts:18`, sign-in page `server/composio-sign-in.ts:11` (`OMB_COMPOSIO_WEB`).
- GitHub via the user's `gh` CLI (`server/github/sign-in.ts`; `GH_TELEMETRY=false` per analytics.mdx:117); skill import
  from GitHub/skills.sh (`server/skill-fetch.ts:10,237-256`).
- Netlify publishing with user token: `server/host/netlify-sites.ts:16`, override `OMB_NETLIFY_API_URL` `:47`.
- Email via user SMTP/IMAP: `server/routes/email.ts:10-21`.
- Boat (`server/included-services.ts:12`), ElevenLabs (`:13`), Fish Audio — user keys.
- models.dev catalog `server/model-catalog/catalog.ts:43` — automatic, anonymous; off `OMB_DISABLE_MODEL_CATALOG_FETCH=1` (`:47,133-134`). Consider OFF-by-default.
- npm registry version checks (`server/cli-updates.ts:190`, `server/drivers/codex-release.ts:25`), Chrome for Testing
  (`server/browser/chrome/install.ts:45`), Antigravity CLI (`server/drivers/antigravity-cli-install.ts:43`) — on install/update.
- Tailscale, LAN — administrator-configured.

---

## H. Mapping to inventory rows

| Finding | Inventory row id | Disposition |
|---|---|---|
| A1 page events, A2 launch stages, A3 daily check-in | automatic-service-requests | OFF (A1, A3 flagged) |
| A4 @devs reports | automatic-service-requests | REPLACE |
| A5 remote icons | connected-apps | OFF |
| B1 hosted email OTP | hosted-sign-in-and-cloud, email-integrations | REPLACE (SMTP) |
| B2 MausBot Relay | mobile-hosted-delivery | CONFLICT |
| B3 phone push | mobile-hosted-delivery | CONFLICT |
| B4 vendor tunnel | standalone-network-exposure, mobile-standalone-pairing | REPLACE |
| B5 cloud clock | hosted-sign-in-and-cloud | OFF |
| C1 Cloud account/checkout, C2 offer fetch, C3 updates consent | hosted-sign-in-and-cloud (C3 also automatic-service-requests) | OFF |
| C4 pages + community submission | community-publishing, netlify-publishing | CONFLICT / REPLACE |
| C5 org portal / hosted Slack | hosted-sign-in-and-cloud | OFF |
| D1, D2, D3 feeds | announcements | REPLACE / OFF |
| D4 thread-rows remote flag | announcements (no dedicated row; **gap**) | OFF |
| D5 model manifest, models.dev | **no dedicated row (gap)** | REPLACE |
| D6, D7 update checks | automatic-service-requests | REPLACE |
| E managed Composio broker | connected-apps | REPLACE |
| G third-party integrations | connected-apps, netlify-publishing, email-integrations | PRESERVE |
