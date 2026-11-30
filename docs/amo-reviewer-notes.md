# Mozilla Add-ons (AMO) Reviewer Notes — Genshin Helper

Copy the section below into the **Notes for Reviewers** field when submitting an Unlisted (`On your own`) or Listed version of **Genshin Helper — HoYoLAB Auto-Sync** (`genshin-helper@tuanminh26596.github.io`).

---

## Paste-Ready Reviewer Notes

```text
Genshin Helper is an open-source (MIT) Windows desktop companion app + browser extension that mirrors the player's real-time position and direction onto interactive Teyvat map websites (https://github.com/tuanminh26596/Genshin-helper).

1. No build step / zero obfuscation:
   All JavaScript files inside the uploaded archive are plain, unminified ES6 source files matching the `extension/` folder in the GitHub repository (`scripts/build_firefox_xpi.py` only strips Chromium-only `key` and `background.service_worker` fields from `manifest.json`).

2. Why `nativeMessaging` + `http://127.0.0.1:8765/*` are required:
   - `http://127.0.0.1:8765/*` & `http://localhost:8765/*`: Long-polling / HTTP JSON bridge to the locally running Windows desktop app (`GenshinHelper.exe`, pure Rust) that reads the player's minimap on screen via computer vision and sends player coordinates (`lat`/`lng`/`heading`) and hotkey commands locally on loopback only. No external servers are contacted by the extension.
   - `nativeMessaging` (`com.genshinhelper.host`): Connects ONLY to the locally installed companion host (`GenshinHelperHost.exe`, installed by `GenshinHelper-Setup-v*.exe` under `HKLM/HKCU\Software\Mozilla\NativeMessagingHosts\com.genshinhelper.host`) so clicking the extension popup's Power button can wake or shut down the local desktop companion when not yet listening on `127.0.0.1:8765`.
   - `data_collection_permissions`: `required: ["none"]` — the extension does not collect, track, or transmit telemetry, analytics, credentials, or personal data to any remote server.

3. Why `"world": "MAIN"` content scripts are required (`route_hook.js`, `i18n.js`, `coord_transform.js`, `provider_runtime.js`, `page_main.js`):
   - Supported interactive map SPAs (`act.hoyolab.com`, `v3.yuanshen.site`, `genshin-impact-map.appsample.com`) hold their Leaflet `map` instance, custom map tile projections, Vue/Redux filter state, and route-planning state inside page JS objects that are inaccessible from an isolated content script world.
   - Injecting `world: "MAIN"` scripts strictly on those 3 interactive map hosts lets the extension pan/center the page's Leaflet map, read active filter categories, and trigger native in-page marker state toggles on hotkey commands while communicating with the extension background script via `window.postMessage` proxied through `content_bridge.js`.

4. Why `activeTab`, `tabs`, `scripting`, `alarms`, and `storage` are required:
   - `storage`: Persists user popup UI preferences (selected map provider, UI language, toggle states).
   - `tabs` & `scripting`: Detects open interactive map tabs across the 3 allowed map domains so hotkeys route to the active map tab, and re-injects `content_bridge.js` on reconnect/extension reload.
   - `alarms`: Keeps MV3 background polling alive while a game/map session is active.
   - `activeTab`: Optional captureVisibleTab screenshot helper when the user triggers a diagnostic bug-report capture (`Alt+F12`) or cross-map tab read (`importer.js` requests optional host permissions at runtime only after user click).
```
