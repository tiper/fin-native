# Official Store Launch Checkpoints (`tv.plyn.webos`)

This document tracks the **external, non-code owner checkpoints** required before shipping `tv.plyn.webos` (`STORE=1`, `PLAYBACK_BACKENDS=feed`, `RELEASE=1`) to the LG Content Store. Automated host tests, local mocks, and code merges **never** clear these items on their own.

---

## 1. LG Seller Lounge `STORE=1` Native `.ipk` & `11.2.0` (`webOS 26+`) `requiredACG` Device Gate

- **What firmware & dev-TV probes already established:**
  - `STORE_ACG` (`ci/mkipk.py`, graded by `ci/check-ls2-acg.py`) emits only the 7 `"public"` ACG groups with live code or platform-library callers (`application.launcher`, `database.operation`, `deviceinfo.query`, `displaypanel.query`, `securitykey.operation`, `settings.query`, and `systemconfig.query`); `audio.query` and `network.query` were stripped as unused, and `"videooutput.operation"` remains omitted because it is absent from webOS 26 `allowed_groups.json`.
  - `com.webos.notification/createToast` is granted by webOS 26 `default.permission.api.json` (with an in-app toast fallback on refusal); `com.webos.applicationManager/getForegroundAppInfo` is compiled out of RELEASE/Store builds (`devtriggers`-only, enforced by `ci/check-package.py` and `ci/check-ls2-acg.py`), `org.webosbrew.hbchannel.service/exec` is compiled out under `hosted-entry`, and `com.webos.media/*` is absent from `STORE=1` (`PLAYBACK_BACKENDS=feed` only).
  - Physical dev TV probes (`Rockhopper 4.10.2-31` / webOS 4.5, `libcurl/7.53.1 OpenSSL/1.0.2p`) verified `luna://com.webos.service.sm/deviceid/getIDs` (`{"idType":["LGUDID"]}`) under `LSRegister(NULL)` / app / storage-service caller identities, and verified `pkg/plyn-roots.pem` TLS 1.2 certificate validation against Cloudflare GTS (`WE1`) and Let's Encrypt (`YR1` / `ISRG Root X1/X2`).
- **External checkpoints still required:**
  1. **On-device `11.2.0` (`webOS 26+`) Re:New gate:** Verify on physical `webOS 26+` hardware (or LG Cloud Test Lab / Seller Lounge validator) whether `requiredACG`-only in both `appinfo.json` and `packageinfo.json` is accepted cleanly, or whether `requiredACG` + `requiredPermissions` is required by `appinstalld` / Seller Lounge for native packages, and verify DB8 `tv.plyn.webos.storage:1` `_id: "plyn.ent"` + `keymanager3` `"plyn.store.v1"` persistence across `ClearTenure` on `11.2.0`.
  2. **LG Seller Lounge intake:** Confirm Seller Lounge accepts the 100% native `STORE=1` `.ipk` (`"type": "native"` under webOS 26+ Re:New) without requesting a minimal Flutter packaging/runner wrapper.

---

## 2. LG Seller Lounge `3rd Party Billing` / Stripe-via-QR vs Paymentwall Clearance

- **Current implementation:** TV displays a static QR + pairing code (`plyn.tv/go`) where the phone browser completes checkout via `BillingProvider` (`StripeProvider` in `plyn-tv/plyn-pay`).
- **External checkpoint still required:**
  - Obtain explicit LG Seller Lounge `3rd Party Billing` / out-of-app QR purchase clearance for Stripe Checkout via `plyn.tv/go`.
  - If Seller Lounge policy requires Paymentwall or another LG-approved gateway, swap the server-side `BillingProvider` implementation in `plyn-tv/plyn-pay` (zero TV client binary changes required).

---

## 3. Shared-Stripe Configuration, `pay.plyn.tv` Deploy, Cloudflare Rules & GPLv3 Source Upload

1. **Shared Stripe account & `Developer` `rk_*` permissions:**
   - Verify whether the shared Stripe `Developer` restricted key (`rk_test_*` / `rk_live_*`) permits `npm run stripe:bootstrap` (Product/Price catalog creation and dedicated `bpc_*` Billing Portal configuration creation), or execute `stripe:bootstrap` once with an Admin key and record the resulting IDs.
   - Verify `Subscriptions: Write` is enabled on the runtime `rk_*` key so `checkout.session.completed` can auto-cancel existing active `Monthly` / `Annual` subscriptions via `metadata.license_id` / `existing_subscription_id` on upgrade to `Lifetime` / `Supporter`.
2. **Shortened descriptor & VAT / Stripe Tax:**
   - Verify the Stripe account has a configured shortened statement descriptor prefix so `statement_descriptor_suffix: "PLYN"` is accepted on Checkout Sessions / PaymentIntents.
   - Configure VAT / Stripe Tax settings (`automatic_tax` and merchant legal entity notice on `plyn.tv/go`) before enabling live `rk_live_*` payments.
3. **`pay.plyn.tv` Cloudflare DNS, Worker deploy & Bot Fight Mode exemption:**
   - Provision Cloudflare DNS for `pay.plyn.tv` (note: pre-Wave-2 probe confirmed `pay.plyn.tv` did not resolve yet), apply D1 migrations (`migrations/0001_init.sql`), deploy the Worker (`wrangler deploy`), and verify the `plyn.tv` sender domain in Resend.
   - Configure Cloudflare Turnstile keys for phone-web endpoints (`plyn.tv/go` / `pay.plyn.tv` web mutations).
   - **Critical:** Configure a Cloudflare WAF / **Bot Fight Mode exemption** for all native JS-less TV API endpoints (`/v1/trial/claim`, `/v1/pair/start`, `/v1/pair/poll`, `/v1/lease/refresh`, `/v1/device/deactivate`), which authenticate via Ed25519 request signatures rather than Turnstile or browser challenges.
4. **GPL-3.0-or-later source archive submission:**
   - Run `.github/workflows/store-package.yml` against the release tag `store-vX.Y.Z` (with `STORE_SUBMODULE_TOKEN` configured) and upload/publish the resulting `plyn-store-vX.Y.Z-source.tar.gz` (and `.release.json`) alongside the Seller Lounge submission (plus the corresponding LGPL-2.1 FFmpeg source tarball + `ci/build-ffmpeg.sh` if applicable).
