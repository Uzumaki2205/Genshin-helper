// Offline real-browser DOM & runtime fixture tests for multi-provider map runtime (Node >= 22, zero npm deps).
//
// Serves deterministic local HTML/JS shells via CDP Fetch interception on real provider hostnames
// (https://genshin-impact-map.appsample.com/, https://v3.yuanshen.site/, and
// https://act.hoyolab.com/ys/app/interactive-map/index.html) so window.location.hostname and
// localStorage behave identically to live pages while making ZERO network requests.
//
// Loads extension/coord_transform.js and extension/provider_runtime.js UNMODIFIED.
//
// Usage:
//   node tests/provider_dom_fixtures.mjs
// Optional env:
//   GH_CHROME=<chrome.exe>              Chromium executable override (else Playwright Chromium)
//   GH_PROVIDER_RUNTIME_PATH=<path.js>  Override provider_runtime.js (for seeded-fault proofs)
//   GH_COORD_TRANSFORM_PATH=<path.js>   Override coord_transform.js (for seeded-fault proofs)
// Exit code: 0 iff fail === 0, 1 on fail/error, 2 if Chromium not found.
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const FIXTURES_DIR = join(ROOT, 'tests', 'fixtures', 'providers');
const VECTORS_PATH = join(ROOT, 'tests', 'fixtures', 'multimap', 'transform_vectors.json');
const I18N_PATH = process.env.GH_I18N_PATH
  ? resolve(process.env.GH_I18N_PATH)
  : join(ROOT, 'extension', 'i18n.js');
const COORD_TRANSFORM_PATH = process.env.GH_COORD_TRANSFORM_PATH
  ? resolve(process.env.GH_COORD_TRANSFORM_PATH)
  : join(ROOT, 'extension', 'coord_transform.js');
const PROVIDER_RUNTIME_PATH = process.env.GH_PROVIDER_RUNTIME_PATH
  ? resolve(process.env.GH_PROVIDER_RUNTIME_PATH)
  : join(ROOT, 'extension', 'provider_runtime.js');

const APPSAMPLE_URL = 'https://genshin-impact-map.appsample.com/';
const KONGYING_URL = 'https://v3.yuanshen.site/';
const HOYOLAB_URL = 'https://act.hoyolab.com/ys/app/interactive-map/index.html';

const CDP_CALL_TIMEOUT_MS = 15000;
const HTTP_TIMEOUT_MS = 10000;
const WATCHDOG_MS = Number(process.env.GH_FIXTURE_WATCHDOG_MS) || 120000;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function waitUntil(predicate, { timeoutMs = 2000, pollMs = 10, label = '' } = {}) {
  const deadline = Date.now() + timeoutMs;
  while (true) {
    const val = await predicate();
    if (val) return val;
    if (Date.now() >= deadline) {
      const what = label || String(predicate).slice(0, 120);
      throw new Error(`waitUntil timed out after ${timeoutMs} ms waiting for: ${what}`);
    }
    await sleep(pollMs);
  }
}
let abortRun = null;

function findChrome() {
  if (process.env.GH_CHROME && existsSync(process.env.GH_CHROME)) return process.env.GH_CHROME;
  const base = join(process.env.LOCALAPPDATA || '', 'ms-playwright');
  if (!existsSync(base)) return null;
  const dirs = readdirSync(base).filter((d) => /^chromium-\d+$/.test(d)).sort().reverse();
  for (const d of dirs) {
    for (const sub of ['chrome-win64', 'chrome-win']) {
      const exe = join(base, d, sub, 'chrome.exe');
      if (existsSync(exe)) return exe;
    }
  }
  return null;
}

class Cdp {
  constructor(wsUrl) {
    this.ws = new WebSocket(wsUrl);
    this.id = 0;
    this.pending = new Map();
    this.handlers = [];
    this.ws.onmessage = (ev) => {
      const m = JSON.parse(ev.data);
      if (m.id && this.pending.has(m.id)) {
        const p = this.pending.get(m.id);
        this.pending.delete(m.id);
        clearTimeout(p.timer);
        p.resolve(m);
      } else if (m.method) {
        for (const h of this.handlers) h(m);
      }
    };
    const failAll = (why) => {
      for (const [id, p] of this.pending) {
        clearTimeout(p.timer);
        p.reject(new Error(`CDP ${p.method} #${id}: ${why}`));
      }
      this.pending.clear();
    };
    this.ws.onclose = () => failAll('socket closed');
    this.ready = new Promise((r, j) => {
      const timer = setTimeout(() => j(new Error(`CDP socket open timeout (${CDP_CALL_TIMEOUT_MS} ms)`)), CDP_CALL_TIMEOUT_MS);
      this.ws.onopen = () => { clearTimeout(timer); r(); };
      this.ws.onerror = () => { clearTimeout(timer); j(new Error('CDP socket error')); };
    });
  }
  send(method, params = {}, timeoutMs = CDP_CALL_TIMEOUT_MS) {
    return new Promise((resolveSend, rejectSend) => {
      const id = ++this.id;
      const timer = setTimeout(() => {
        if (!this.pending.delete(id)) return;
        rejectSend(new Error(`CDP ${method} #${id} timed out after ${timeoutMs} ms`));
      }, timeoutMs);
      this.pending.set(id, { resolve: resolveSend, reject: rejectSend, timer, method });
      try {
        this.ws.send(JSON.stringify({ id, method, params }));
      } catch (e) {
        this.pending.delete(id);
        clearTimeout(timer);
        rejectSend(e);
      }
    });
  }
  async eval(expression) {
    const r = await this.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (r.result && r.result.exceptionDetails) {
      const desc = r.result.exceptionDetails.exception
        ? r.result.exceptionDetails.exception.description
        : r.result.exceptionDetails.text;
      throw new Error(desc || 'Runtime.evaluate exception');
    }
    return r.result && r.result.result ? r.result.result.value : undefined;
  }
  waitForEvent(method, timeoutMs = 15000) {
    return new Promise((resolveWait, rejectWait) => {
      const timer = setTimeout(() => {
        this.handlers = this.handlers.filter((h) => h !== listener);
        rejectWait(new Error(`Timeout waiting for CDP event ${method}`));
      }, timeoutMs);
      const listener = (m) => {
        if (m.method === method) {
          clearTimeout(timer);
          this.handlers = this.handlers.filter((h) => h !== listener);
          resolveWait(m);
        }
      };
      this.handlers.push(listener);
    });
  }
  close() {
    if (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING) {
      this.ws.close();
    }
  }
}

function buildMockBridgeAndMapScript() {
  return `
    window.__ghRequests = [];
    window.__ghSetViewCalls = [];
    window.__ghPanToCalls = [];
    window.__ghFitBoundsCalls = [];
    window.__ghDownloads = [];
    window.__ghMockRouteState = { ok: true, active: false };
    window.__ghMockRouteExportDoc = null;

    (function installBlobDownloadCapture() {
      const OrigBlob = window.Blob;
      const blobTexts = new WeakMap();
      const urlTexts = new Map();
      window.Blob = function (parts, opts) {
        const b = new OrigBlob(parts, opts);
        try {
          blobTexts.set(b, (parts || []).map((p) => String(p)).join(''));
        } catch (e) {}
        return b;
      };
      window.Blob.prototype = OrigBlob.prototype;
      const origCreateUrl = URL.createObjectURL.bind(URL);
      URL.createObjectURL = (blob) => {
        const u = origCreateUrl(blob);
        if (blob && blobTexts.has(blob)) urlTexts.set(u, blobTexts.get(blob));
        return u;
      };
      const origClick = HTMLAnchorElement.prototype.click;
      HTMLAnchorElement.prototype.click = function () {
        if (this.hasAttribute('download')) {
          const href = this.getAttribute('href') || '';
          window.__ghDownloads.push({
            filename: this.getAttribute('download') || '',
            href,
            content: urlTexts.has(href) ? urlTexts.get(href) : null
          });
          return;
        }
        return origClick.apply(this, arguments);
      };
    })();

    window.addEventListener('message', (e) => {
      if (e.source !== window || !e.data || e.data.__gh_ext !== true || e.data.dir !== 'to-bg') return;
      if (e.data.kind !== 'API_REQUEST') return;
      const rec = { path: e.data.path, method: e.data.method || 'GET', body: e.data.body };
      window.__ghRequests.push(rec);
      let data = { ok: true };
      if (rec.path === '/status') {
        data = { ok: true, language: 'en', engine_active: true, auto_sync: true, auto_sync_m: true, minimap_tracking: true, latest_seq: 0 };
      } else if (rec.path === '/nearby_pins' || rec.path === '/tab_visibility' || rec.path === '/report_state') {
        data = { ok: true, is_owner: true };
      } else if (rec.path === '/calibrate_provider') {
        data = { ok: true, transform: null };
      } else if (rec.path === '/route') {
        const act = rec.body && rec.body.action ? String(rec.body.action) : '';
        if (rec.method === 'GET' || act === 'status') {
          data = window.__ghMockRouteState || { ok: true, active: false };
        } else if (act === 'export') {
          data = window.__ghMockRouteExportDoc
            ? { ok: true, filename: window.__ghMockRouteExportDoc.filename || 'route.ghroute.json', doc: window.__ghMockRouteExportDoc.doc }
            : { ok: false, error: 'No active route' };
        } else if (act === 'load' && rec.body && rec.body.document) {
          const doc = rec.body.document;
          const marked = new Set(Array.isArray(rec.body.marked_ids) ? rec.body.marked_ids.map(String) : []);
          const secs = Array.isArray(doc.sections) ? doc.sections : [];
          const secIdx = Number.isFinite(Number(rec.body.section_index)) ? Number(rec.body.section_index) : 0;
          const sec = secs[secIdx] || secs[0] || { stops: [], edges: [] };
          const secDone = (sec.stops || []).filter((s) => s.kind === 'collectible' && marked.has(String(s.id))).length;
          const secTotal = (sec.stops || []).filter((s) => s.kind === 'collectible').length;
          window.__ghMockRouteDoc = { doc, marked: Array.from(marked) };
          window.__ghMockRouteState = {
            ok: true,
            active: true,
            title: doc.title || 'Route',
            map_id: doc.map_id || 2,
            provider: (doc.source && doc.source.provider) || 'manual',
            path_id: (doc.source && doc.source.path_id) || null,
            active_section: secIdx,
            section_count: secs.length || 1,
            section_color: '#fde047',
            section_done: secDone,
            section_total: secTotal,
            route_done: secDone,
            route_total: secTotal,
            active_edges: sec.edges || [],
            active_stops: (sec.stops || []).map((s, idx) => ({
              index: idx,
              id: s.id,
              kind: s.kind,
              lat: s.lat,
              lng: s.lng,
              collected: marked.has(String(s.id))
            }))
          };
          data = window.__ghMockRouteState;
        } else if (act === 'sync_marked' && window.__ghMockRouteState && window.__ghMockRouteState.active) {
          const marked = new Set(Array.isArray(rec.body.marked_ids) ? rec.body.marked_ids.map(String) : []);
          const stops = (window.__ghMockRouteState.active_stops || []).map((s) => ({
            ...s,
            collected: marked.has(String(s.id))
          }));
          const secDone = stops.filter((s) => s.kind === 'collectible' && s.collected).length;
          window.__ghMockRouteState = {
            ...window.__ghMockRouteState,
            section_done: secDone,
            route_done: secDone,
            active_stops: stops
          };
          data = window.__ghMockRouteState;
        } else if (act === 'clear') {
          window.__ghMockRouteState = { ok: true, active: false };
          data = window.__ghMockRouteState;
        } else if (act === 'reset' && window.__ghMockRouteState && window.__ghMockRouteState.active) {
          window.__ghMockRouteState = { ...window.__ghMockRouteState, active_section: 0, section_done: 0 };
          data = window.__ghMockRouteState;
        } else if (act === 'section' && window.__ghMockRouteState && window.__ghMockRouteState.active) {
          window.__ghMockRouteState = { ...window.__ghMockRouteState, active_section: Number(rec.body.section_index || 0) };
          data = window.__ghMockRouteState;
        }
      }
      window.postMessage({
        __gh_ext: true,
        dir: 'to-page',
        kind: 'API_RESPONSE',
        reqId: e.data.reqId,
        response: { ok: true, status: 200, data }
      }, window.location.origin);
    });

    function createMockLeafletMap(container, meta) {
      let center = { lat: Number(meta.center.lat), lng: Number(meta.center.lng) };
      let zoom = Number(meta.zoom);
      const minZoom = Number(meta.minZoom);
      const maxZoom = Number(meta.maxZoom);
      const panes = {};
      const listeners = {};
      const ensurePane = (name) => {
        if (!panes[name]) {
          const el = document.createElement('div');
          el.className = 'leaflet-pane leaflet-' + name;
          el.style.position = 'absolute';
          container.appendChild(el);
          panes[name] = el;
        }
        return panes[name];
      };
      ensurePane('overlayPane');
      ensurePane('markerPane');
      const map = {
        _container: container,
        _layers: {},
        getContainer: () => container,
        getCenter: () => ({ lat: center.lat, lng: center.lng }),
        getZoom: () => zoom,
        getMinZoom: () => minZoom,
        getMaxZoom: () => maxZoom,
        getPane: (name) => panes[name] || null,
        createPane: (name) => ensurePane(name),
        setView: (ll, z, opts) => {
          const lat = Array.isArray(ll) ? Number(ll[0]) : Number(ll.lat);
          const lng = Array.isArray(ll) ? Number(ll[1]) : Number(ll.lng);
          center = { lat, lng };
          if (Number.isFinite(z)) zoom = z;
          window.__ghSetViewCalls.push({ lat, lng, zoom, opts });
          return map;
        },
        panTo: (ll, opts) => {
          const lat = Array.isArray(ll) ? Number(ll[0]) : Number(ll.lat);
          const lng = Array.isArray(ll) ? Number(ll[1]) : Number(ll.lng);
          center = { lat, lng };
          window.__ghPanToCalls.push({ lat, lng, opts });
          return map;
        },
        fitBounds: (bounds, opts) => {
          window.__ghFitBoundsCalls.push({ bounds, opts });
          if (Array.isArray(bounds) && bounds.length === 2) {
            center = {
              lat: (Number(bounds[0][0]) + Number(bounds[1][0])) * 0.5,
              lng: (Number(bounds[0][1]) + Number(bounds[1][1])) * 0.5
            };
          }
          return map;
        },
        latLngToLayerPoint: (ll) => {
          const lat = Array.isArray(ll) ? Number(ll[0]) : Number(ll.lat);
          const lng = Array.isArray(ll) ? Number(ll[1]) : Number(ll.lng);
          return { x: 400 + (lng - center.lng) * 100, y: 300 - (lat - center.lat) * 100 };
        },
        latLngToContainerPoint: (ll) => {
          const lat = Array.isArray(ll) ? Number(ll[0]) : Number(ll.lat);
          const lng = Array.isArray(ll) ? Number(ll[1]) : Number(ll.lng);
          return { x: 400 + (lng - center.lng) * 100, y: 300 - (lat - center.lat) * 100 };
        },
        getBounds: () => ({ contains: () => true }),
        on: (evStr, fn) => {
          for (const ev of String(evStr).split(/\\s+/)) {
            if (!listeners[ev]) listeners[ev] = [];
            listeners[ev].push(fn);
          }
          return map;
        },
        off: (evStr, fn) => {
          for (const ev of String(evStr).split(/\\s+/)) {
            if (listeners[ev]) listeners[ev] = listeners[ev].filter((f) => f !== fn);
          }
          return map;
        },
        emit: (evStr) => {
          for (const ev of String(evStr).split(/\\s+/)) {
            for (const fn of (listeners[ev] || []).slice()) fn();
          }
        }
      };
      return map;
    }

    function sendServerEvent(data) {
      window.postMessage({
        __gh_ext: true,
        dir: 'to-page',
        kind: 'SERVER_EVENT',
        data
      }, window.location.origin);
    }
    window.__ghSendServerEvent = sendServerEvent;

    async function waitUntil(predicate, opts) {
      const o = typeof opts === 'string' ? { label: opts } : (opts || {});
      const timeoutMs = Number.isFinite(o.timeoutMs) ? o.timeoutMs : 2000;
      const pollMs = Number.isFinite(o.pollMs) ? o.pollMs : 5;
      const label = o.label || '';
      const deadline = Date.now() + timeoutMs;
      let attempt = 0;
      while (true) {
        const val = await predicate();
        if (val) return val;
        if (Date.now() >= deadline) {
          const what = label || String(predicate).slice(0, 120);
          throw new Error('waitUntil timed out after ' + timeoutMs + ' ms waiting for: ' + what);
        }
        // Yield immediately on first two ticks for postMessage / microtask chains, then poll at pollMs.
        await new Promise((r) => setTimeout(r, attempt < 2 ? 0 : pollMs));
        attempt += 1;
      }
    }
    window.__ghWaitUntil = waitUntil;
  `;
}

function buildAppSampleHtml(fixture) {
  return `<!DOCTYPE html>
<html lang="en">
<head><meta charset="utf-8"><title>AppSample Offline Shell</title></head>
<body>
  <div class="leaflet-container" style="position:relative;width:800px;height:600px;"></div>
  <script>
    localStorage.removeItem('gh_lang_cache');
    ${buildMockBridgeAndMapScript()}
    (function setupAppSampleFixture() {
      const fx = ${JSON.stringify(fixture)};
      const container = document.querySelector('.leaflet-container');
      const map = createMockLeafletMap(container, fx.map);

      // Minimal Leaflet L.marker + L.divIcon (matching live AppSample hasWindowL=true)
      window.L = {
        divIcon: (opts) => ({ options: opts }),
        marker: (latlng, opts = {}) => {
          let curLatLng = Array.isArray(latlng) ? { lat: Number(latlng[0]), lng: Number(latlng[1]) } : { lat: Number(latlng.lat), lng: Number(latlng.lng) };
          const el = document.createElement('div');
          el.className = (opts.icon && opts.icon.options && opts.icon.options.className) || 'leaflet-marker-icon';
          if (opts.icon && opts.icon.options && opts.icon.options.html) {
            el.innerHTML = opts.icon.options.html;
          }
          const markerObj = {
            options: opts,
            _latlng: curLatLng,
            addTo: (m) => {
              const pane = (opts.pane && m.getPane(opts.pane)) || m.getPane('markerPane') || container;
              pane.appendChild(el);
              window.__ghLastLeafletMarker = markerObj;
              return markerObj;
            },
            setLatLng: (next) => {
              curLatLng = Array.isArray(next) ? { lat: Number(next[0]), lng: Number(next[1]) } : { lat: Number(next.lat), lng: Number(next.lng) };
              markerObj._latlng = curLatLng;
              return markerObj;
            },
            getLatLng: () => curLatLng,
            getElement: () => el,
            remove: () => { if (el.parentNode) el.parentNode.removeChild(el); }
          };
          return markerObj;
        }
      };

      const MAP_SLUG_TO_ID = {
        teyvat: 2,
        enkanomiya: 7,
        chasm: 9,
        'sea-of-bygone-eras': 34,
        ancient_sacred_mountain: 36,
        temple_of_space: 37,
        frost_moon: 40
      };

      let state = {
        mapKey: fx.storeState.mapKey,
        types: [...fx.storeState.types],
        sid: fx.storeState.sid,
        user: fx.storeState.user,
        found: new Set(fx.storeState.found || []),
        overlay: { ...(fx.storeState.overlay || { mode: 'none' }) },
        selectedId: null,
        popupOpen: false,
        shownRouteId: null,
        community: [],
        mine: [],
        markersComplete: fx.storeState.markersComplete,
        markers: fx.markers
      };
      const subs = new Set();
      const notifySubs = () => { for (const fn of subs) fn(state); };
      const store = {
        getState: () => state,
        setState: (patch) => {
          const next = typeof patch === 'function' ? patch(state) : patch;
          state = { ...state, ...next };
          notifySubs();
        },
        subscribe: (fn) => { subs.add(fn); return () => subs.delete(fn); },
        __setTypes: (nextTypes) => {
          state = { ...state, types: [...nextTypes] };
          notifySubs();
        },
        __setMapKey: (nextKey) => {
          state = { ...state, mapKey: String(nextKey) };
          notifySubs();
        }
      };
      const indexMap = new Map(fx.markers.map((m) => [String(m.id), m]));
      const catalog = {
        allMarkers: fx.markers,
        officialMarkers: fx.markers,
        get all() { return this.allMarkers; },
        get: (id) => indexMap.get(String(id)) || null,
        markerIconUrl: (m) => fx.iconUrlTemplate.replace('{type}', String(m.type || '')),
        // Same rule as the live catalog.markerImageUrl: an image only when m.img and level >= imageMinLevel.
        markerImageUrl(m) {
          const { markerImageUrl: t, rules: r } = this.config;
          if (m.img && t && !(m.level < r.imageMinLevel)) return t.replace('{id}', m.id);
          return undefined;
        },
        config: {
          maps: { teyvat: { id: 2 } },
          markerImageUrl: fx.imageUrlTemplate,
          rules: { imageMinLevel: fx.imageMinLevel, commentMinLevel: fx.commentMinLevel },
          features: { comments: true }
        }
      };

      const overlays = [];
      const seenOv = new Set();
      for (const m of fx.markers) {
        if (m.layer && m.layer.floorId && m.layer.groupId) {
          const k = m.layer.groupId + ':' + m.layer.floorId;
          if (!seenOv.has(k)) {
            seenOv.add(k);
            overlays.push({
              id: Number(m.layer.floorId),
              groupId: Number(m.layer.groupId),
              name: 'B' + m.layer.floorId,
              url: 'https://game-cdn.appsample.com/gim/overlays/' + m.layer.floorId + '.png',
              bounds: {
                west: Number(m.position.x) - 0.02,
                south: Number(m.position.y) - 0.02,
                east: Number(m.position.x) + 0.02,
                north: Number(m.position.y) + 0.02
              }
            });
          }
        }
      }

      const overlayCalls = [];
      const adapter = {
        map,
        overlays: new Map(overlays.map((o) => [o.id, o])),
        activeOverlayIds: [],
        showOverlays: (ids) => {
          if (!Array.isArray(ids)) {
            throw new TypeError('AppSample adapter.showOverlays expects array of overlay IDs');
          }
          adapter.activeOverlayIds = ids.map(Number);
          overlayCalls.push([...adapter.activeOverlayIds]);
        }
      };

      const renderInfoWindow = (markerId) => {
        let infoWin = document.querySelector('[data-testid="info-window"]');
        if (!markerId) {
          if (infoWin) infoWin.remove();
          return;
        }
        if (!infoWin) {
          infoWin = document.createElement('div');
          infoWin.setAttribute('data-testid', 'info-window');
          const titleP = document.createElement('p');
          titleP.className = 'font-semibold';
          const footer = document.createElement('footer');
          infoWin.append(titleP, footer);
          document.body.appendChild(infoWin);
        }
        const m = indexMap.get(String(markerId));
        infoWin.setAttribute('data-marker-id', String(markerId));
        const titleP = infoWin.querySelector('p.font-semibold');
        if (titleP) titleP.textContent = (m && (m.title || (fx.messages && fx.messages.markers && fx.messages.markers[m.type]))) || String(markerId);
      };

      let applyRoutesCalls = 0;
      const mapSync = {
        adapter,
        deps: {
          currentMap: () => ({ id: MAP_SLUG_TO_ID[state.mapKey] || 2, overlays }),
          onMarkerClick: (id) => {
            const m = indexMap.get(String(id));
            if (!m) return;
            const nextOv = (m.layer && m.layer.floorId && m.layer.groupId)
              ? { mode: 'group', groupId: Number(m.layer.groupId), floorId: Number(m.layer.floorId) }
              : { mode: 'none' };
            state = { ...state, selectedId: String(id), popupOpen: true, overlay: nextOv };
            mapSync.applyOverlay();
            renderInfoWindow(String(id));
            notifySubs();
          }
        },
        applyOverlay: () => {
          const ov = state.overlay || { mode: 'none' };
          if (ov.mode === 'none') adapter.showOverlays([]);
          else if (ov.mode === 'group' && ov.floorId) adapter.showOverlays([Number(ov.floorId)]);
          else if (ov.mode === 'all') adapter.showOverlays(overlays.map((o) => o.id));
        },
        applyPopup: () => {
          renderInfoWindow(state.popupOpen ? state.selectedId : null);
        },
        applyRoutes: () => {
          applyRoutesCalls += 1;
        }
      };

      const progress = {
        toggleFound: async (id) => {
          if (state.found.has(id)) state.found.delete(id);
          else state.found.add(id);
        }
      };
      const userMarkers = {
        get: (id) => {
          const rid = String(id || '');
          const r = (state.community || []).find((x) => x && String(x.id) === rid) ||
            (state.mine || []).find((x) => x && String(x.id) === rid) || null;
          return r ? { marker: r, own: false } : null;
        }
      };
      const appCtx = {
        store,
        catalog,
        progress,
        userMarkers,
        data: { mapKey: fx.storeState.mapKey, messages: fx.messages },
        mapSync
      };
      container['__reactFiber$fixture'] = {
        memoizedProps: {},
        return: {
          memoizedProps: { value: appCtx },
          return: null
        }
      };
      window.__ghFixtureHandles = {
        map, store, catalog, progress, adapter, mapSync, overlayCalls, renderInfoWindow,
        getApplyRoutesCalls: () => applyRoutesCalls
      };
    })();
  </script>
  <script src="/__gh/i18n.js"></script>
  <script src="/__gh/coord_transform.js"></script>
  <script src="/__gh/provider_runtime.js"></script>
</body>
</html>`;
}

function buildKongyingHtml(fixture) {
  return `<!DOCTYPE html>
<html lang="zh-CN">
<head><meta charset="utf-8"><title>Kongying v3 Offline Shell</title></head>
<body>
  <div id="q-app">
    <div class="leaflet-container" style="position:relative;width:800px;height:600px;"></div>
  </div>
  <script>
    localStorage.removeItem('gh_lang_cache');
    ${buildMockBridgeAndMapScript()}
    (function setupKongyingFixture() {
      localStorage.removeItem('marked_layers');
      const fx = ${JSON.stringify(fixture)};
      const container = document.querySelector('.leaflet-container');
      const map = createMockLeafletMap(container, fx.map);

      const storeSubscribers = new Set();
      const notifyStore = (mutInfo = {}) => {
        for (const fn of Array.from(storeSubscribers)) {
          try { fn({ type: 'direct', ...mutInfo }, mainStore); } catch (e) {}
        }
      };
      const mainStore = {
        selected_area: fx.mainStore.selected_area,
        selected_child_area: { ...fx.mainStore.selected_child_area },
        area_list: fx.mainStore.area_list,
        selected_item_list: fx.mainStore.selected_item_list,
        $subscribe: (fn) => {
          if (typeof fn === 'function') storeSubscribers.add(fn);
          return () => storeSubscribers.delete(fn);
        }
      };
      let refreshCount = 0;
      const vm = {
        map_tiles: { _map: map },
        BXGroup: null,
        teleport_group: null,
        mainStore,
        underground_show: Boolean(fx.vm.underground_show),
        underground_opacity: Boolean(fx.vm.underground_opacity),
        popup_window_show: false,
        handle_layer: { target: null },
        refresh_layergroup: () => { refreshCount += 1; },
        underground_opacity_switch: () => { vm.underground_opacity = !vm.underground_opacity; },
        popup_callback: (ev) => {
          const target = (ev && ev.target) || ev;
          if (!target || !target.options || !target.options.data) return;
          vm.handle_layer = { target };
          vm.popup_window_show = true;
          let pop = document.getElementById('popup_window');
          if (!pop) {
            pop = document.createElement('div');
            pop.id = 'popup_window';
            const content = document.createElement('div');
            content.className = 'content';
            const toggleBtn = document.createElement('div');
            toggleBtn.className = 'toggle_btn';
            pop.append(content, toggleBtn);
            document.body.appendChild(pop);
          }
          pop.style.display = 'block';
          pop.setAttribute('data-marker-id', String(target.options.data.id));
        }
      };

      const tpLayers = [];
      const bxLayers = [];
      for (const m of fx.markers) {
        const layerObj = {
          options: {
            data: m.data,
            icon: { options: { ...(m.icon_options || {}) } }
          },
          getLatLng: () => ({ lat: m.latlng.lat, lng: m.latlng.lng }),
          fire: (evName, payload) => {
            if (evName === 'click') {
              vm.popup_callback(payload || { target: layerObj, latlng: layerObj.getLatLng() });
            }
          }
        };
        if (m.icon_options && m.icon_options.teleport) tpLayers.push(layerObj);
        else bxLayers.push(layerObj);
      }
      const makeGroup = (arr) => ({
        _map: map,
        getLayers: () => arr,
        eachLayer: (fn) => { for (const x of arr) fn(x); }
      });
      const teleportGroup = makeGroup(tpLayers);
      const bxGroup = makeGroup(bxLayers);
      vm.BXGroup = bxGroup;
      vm.teleport_group = teleportGroup;
      map._layers = {
        1: teleportGroup,
        2: bxGroup
      };

      const qapp = document.querySelector('#q-app');
      qapp.__vue_app__ = {
        config: {
          globalProperties: {
            $router: {
              currentRoute: {
                value: {
                  matched: [{ instances: { default: vm } }]
                }
              }
            }
          }
        }
      };
      window.__ghFixtureHandles = {
        map,
        vm,
        mainStore,
        bxLayers,
        tpLayers,
        notifyStore,
        getRefreshCount: () => refreshCount,
        setUndergroundShow: (flag) => { vm.underground_show = Boolean(flag); },
        setSelectedItems: (list) => {
          mainStore.selected_item_list = Array.isArray(list) ? list : [];
          notifyStore();
        },
        openPopupForMarker: (rawId) => {
          const hit = bxLayers.find((l) => String(l?.options?.data?.id) === String(rawId));
          if (hit) vm.popup_callback({ target: hit, latlng: hit.getLatLng() });
          return Boolean(hit);
        },
        setAreaCode: (code) => {
          const match = (mainStore.area_list || []).find((a) => a && a.code === code);
          if (match) {
            mainStore.selected_child_area = { ...match };
            notifyStore();
          }
        }
      };
    })();
  </script>
  <script src="/__gh/i18n.js"></script>
  <script src="/__gh/coord_transform.js"></script>
  <script src="/__gh/provider_runtime.js"></script>
</body>
</html>`;
}

function buildHoyolabHtml() {
  return `<!DOCTYPE html>
<html lang="en">
<head><meta charset="utf-8"><title>HoYoLAB Isolation Shell</title></head>
<body>
  <div class="leaflet-container" style="position:relative;width:800px;height:600px;"></div>
  <script>
    window.__gh_page_main_mock_sentinel = { intact: true, owner: 'page_main' };
    window.__gh_booted_build = 'mock-hoyolab-build';
  </script>
  <script src="/__gh/coord_transform.js"></script>
  <script src="/__gh/provider_runtime.js"></script>
</body>
</html>`;
}

async function main() {
  const chrome = findChrome();
  if (!chrome) {
    console.log('[SKIP] no Chromium found (set GH_CHROME or install Playwright Chromium)');
    return 2;
  }

  for (const p of [I18N_PATH, COORD_TRANSFORM_PATH, PROVIDER_RUNTIME_PATH, VECTORS_PATH]) {
    if (!existsSync(p)) throw new Error(`Required file not found: ${p}`);
  }
  const appsampleFixture = JSON.parse(readFileSync(join(FIXTURES_DIR, 'appsample_state.json'), 'utf8'));
  const kongyingFixture = JSON.parse(readFileSync(join(FIXTURES_DIR, 'kongying_state.json'), 'utf8'));
  const vectorsDoc = JSON.parse(readFileSync(VECTORS_PATH, 'utf8'));
  const i18nSrc = readFileSync(I18N_PATH, 'utf8');
  const coordTransformSrc = readFileSync(COORD_TRANSFORM_PATH, 'utf8');
  const providerRuntimeSrc = readFileSync(PROVIDER_RUNTIME_PATH, 'utf8');

  const routeMap = new Map([
    [APPSAMPLE_URL, { contentType: 'text/html; charset=utf-8', body: buildAppSampleHtml(appsampleFixture) }],
    [KONGYING_URL, { contentType: 'text/html; charset=utf-8', body: buildKongyingHtml(kongyingFixture) }],
    [HOYOLAB_URL, { contentType: 'text/html; charset=utf-8', body: buildHoyolabHtml() }],
    ['/__gh/i18n.js', { contentType: 'application/javascript; charset=utf-8', body: i18nSrc }],
    ['/__gh/coord_transform.js', { contentType: 'application/javascript; charset=utf-8', body: coordTransformSrc }],
    ['/__gh/provider_runtime.js', { contentType: 'application/javascript; charset=utf-8', body: providerRuntimeSrc }]
  ]);

  const profile = mkdtempSync(join(tmpdir(), 'gh_provider_fixtures_'));
  const proc = spawn(chrome, [
    '--headless=new',
    '--mute-audio',
    '--remote-debugging-port=0',
    `--user-data-dir=${profile}`,
    '--no-first-run',
    '--no-default-browser-check',
    '--window-size=1440,900',
    'about:blank',
  ], { stdio: 'ignore' });
  const procExited = new Promise((res) => proc.once('exit', res));
  const sessions = [];

  const killAndClean = async () => {
    const openSession = sessions.find((c) => c.ws.readyState === WebSocket.OPEN);
    if (openSession && proc.exitCode === null) {
      // Close Chromium gracefully via CDP first; cap wait so Windows AV/kernel teardown cannot stall the suite.
      openSession.send('Browser.close', {}, 600).catch((e) => console.warn('[WARN] Browser.close: ' + (e && e.message ? e.message : e)));
      await Promise.race([procExited, sleep(600)]);
    }
    for (const c of sessions) c.close();
    if (proc.exitCode === null) {
      if (process.platform === 'win32' && proc.pid) {
        spawnSync('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { stdio: 'ignore' });
      } else if (!proc.killed) {
        proc.kill();
      }
      await Promise.race([procExited, sleep(250)]);
    }
    if (existsSync(profile)) {
      try {
        rmSync(profile, { recursive: true, force: true, maxRetries: 4, retryDelay: 50 });
      } catch (e) {
        // On Windows, AV/kernel handle teardown can briefly hold profile SQLite/lockfile handles EBUSY;
        // stale unlocked gh_provider_fixtures_* dirs are swept below on subsequent runs.
        if (!e || (e.code !== 'EBUSY' && e.code !== 'EPERM' && e.code !== 'ENOTEMPTY')) {
          console.warn(`[WARN] could not remove temp profile ${profile}: ${e && e.code ? e.code : e}`);
        }
      }
    }
    // Best-effort sweep of stale unlocked temp profiles from earlier runs (> 15s old).
    try {
      const cutoff = Date.now() - 15000;
      for (const entry of readdirSync(tmpdir())) {
        if (!entry.startsWith('gh_provider_fixtures_')) continue;
        const full = join(tmpdir(), entry);
        if (full === profile) continue;
        try {
          if (statSync(full).mtimeMs < cutoff) {
            rmSync(full, { recursive: true, force: true });
          }
        } catch (e) {
          console.warn('[WARN] stale profile sweep: ' + (e && e.code ? e.code : e));
        }
      }
    } catch (e) {
      console.warn('[WARN] stale profile sweep: ' + (e && e.code ? e.code : e));
    }
  };

  abortRun = () => {
    for (const c of sessions) c.close();
    if (process.platform === 'win32' && proc.pid) {
      spawnSync('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { stdio: 'ignore' });
    } else if (!proc.killed && proc.exitCode === null) {
      proc.kill();
    }
    try {
      rmSync(profile, { recursive: true, force: true });
    } catch (e) {
      console.warn(`[WARN] abort cleanup failed for ${profile}: ${e && e.code ? e.code : e}`);
    }
  };

  const counts = { pass: 0, fail: 0, 'known-fail': 0, xpass: 0 };
  function record(id, ok, detail, knownBug = null) {
    const hasKnown = Boolean(knownBug);
    let status;
    if (ok && !hasKnown) status = 'pass';
    else if (!ok && !hasKnown) status = 'fail';
    else if (!ok && hasKnown) status = 'known-fail';
    else status = 'xpass';
    counts[status]++;
    const suffix = hasKnown ? ` [known_bug${ok ? ' resolved' : ''}: ${knownBug}]` : '';
    console.log(`  [${status}] ${id}: ${detail}${suffix}`);
  }

  try {
    const port = await waitUntil(() => {
      const f = join(profile, 'DevToolsActivePort');
      if (!existsSync(f)) return null;
      try {
        const first = readFileSync(f, 'utf8').split('\n')[0].trim();
        return first || null;
      } catch (e) {
        if (e && (e.code === 'ENOENT' || e.code === 'EBUSY')) return null;
        throw e;
      }
    }, { timeoutMs: 15000, pollMs: 10, label: 'Chromium DevToolsActivePort' });
    const http = (p, method = 'GET') => fetch(`http://127.0.0.1:${port}${p}`, { method, signal: AbortSignal.timeout(HTTP_TIMEOUT_MS) }).then((r) => r.json());

    const pageTarget = await http('/json/new?about:blank', 'PUT');
    const page = new Cdp(pageTarget.webSocketDebuggerUrl);
    sessions.push(page);
    await page.ready;
    await page.send('Runtime.enable');
    await page.send('Page.enable');

    // Intercept ALL http/https traffic so the entire test runs 100% offline.
    page.handlers.push((m) => {
      if (m.method !== 'Fetch.requestPaused') return;
      const reqUrl = m.params.request.url;
      let match = routeMap.get(reqUrl);
      if (!match && URL.canParse(reqUrl)) {
        match = routeMap.get(new URL(reqUrl).pathname);
      }
      const onInterceptErr = (err) => {
        if (page.ws.readyState === WebSocket.OPEN) {
          console.warn('[WARN] Fetch intercept reply failed:', err && err.message ? err.message : err);
        }
      };
      if (match) {
        page.send('Fetch.fulfillRequest', {
          requestId: m.params.requestId,
          responseCode: 200,
          responseHeaders: [
            { name: 'Content-Type', value: match.contentType },
            { name: 'Cache-Control', value: 'no-store' }
          ],
          body: Buffer.from(match.body, 'utf8').toString('base64')
        }).catch(onInterceptErr);
      } else {
        page.send('Fetch.failRequest', {
          requestId: m.params.requestId,
          errorReason: 'BlockedByClient'
        }).catch(onInterceptErr);
      }
    });
    await page.send('Fetch.enable', { patterns: [{ urlPattern: 'http://*' }, { urlPattern: 'https://*' }] });

    const navigateAndLoad = async (url, { waitBridge = false, settleMs = 0 } = {}) => {
      const loaded = page.waitForEvent('Page.loadEventFired', 15000);
      await page.send('Page.navigate', { url });
      await loaded;
      if (waitBridge) {
        await waitUntil(() => page.eval('Boolean(window.__GH_BRIDGE__)'), {
          timeoutMs: 5000,
          pollMs: 10,
          label: `__GH_BRIDGE__ on ${url}`
        });
      } else if (settleMs > 0) {
        await sleep(settleMs);
      }
    };

    // =========================================================================
    // 1. AppSample Offline Fixture Suite (a, b, c, e, f, g)
    // =========================================================================
    await navigateAndLoad(APPSAMPLE_URL, { waitBridge: true });

    // (a) Provider registration & SDK contract
    const regRes = await page.eval(`(() => {
      const fn = window.__GH_REGISTER_MAP_PROVIDER__;
      const map = window.__GH_MAP_PROVIDERS__;
      if (typeof fn !== 'function' || !(map instanceof Map)) {
        return { ok: false, reason: 'missing __GH_REGISTER_MAP_PROVIDER__ or __GH_MAP_PROVIDERS__' };
      }
      const hasBuiltins = map.has('kongying') && map.has('appsample');
      const hasCloseHook = typeof map.get('appsample')?.closeNativeRoute === 'function' &&
        typeof map.get('kongying')?.closeNativeRoute === 'function';
      const rejectNull = fn(null) === false;
      const rejectMissingId = fn({ matchesLocation: () => false }) === false;
      const rejectMissingMatch = fn({ id: 'bad_custom' }) === false;
      const acceptValid = fn({ id: 'CustomTest', matchesLocation: () => false, closeNativeRoute: () => true }) === true && map.has('customtest');
      map.delete('customtest');
      return {
        ok: hasBuiltins && hasCloseHook && rejectNull && rejectMissingId && rejectMissingMatch && acceptValid,
        hasBuiltins, hasCloseHook, rejectNull, rejectMissingId, rejectMissingMatch, acceptValid
      };
    })()`);
    record('provider_sdk_registration', regRes.ok, JSON.stringify(regRes));

    // (b) AppSample runtime boot, context, initial API posts, SYNC_POSITION_ONLY & LIVE_POSITION
    const asBootRes = await page.eval(`(async () => {
      const b = window.__GH_BRIDGE__;
      if (!b) return { ok: false, reason: 'missing __GH_BRIDGE__' };
      const ctx = b.getContext();
      const mapId = b.getCurrentMapId();
      await waitUntil(() => {
        const p = window.__ghRequests.map((r) => r.path);
        return p.includes('/calibrate_provider') && p.includes('/nearby_pins') && p.includes('/lan_pins');
      }, { label: 'AppSample initial /calibrate_provider, /nearby_pins, /lan_pins' });
      const reqPaths = window.__ghRequests.map((r) => r.path);
      const hasCal = reqPaths.includes('/calibrate_provider');
      const hasNearby = reqPaths.includes('/nearby_pins');
      const hasLan = reqPaths.includes('/lan_pins');
      const calReq = window.__ghRequests.find((r) => r.path === '/calibrate_provider');
      const calAnchorCount = calReq?.body?.anchors?.length || 0;
      const calSwap = calReq?.body?.swap_lat_lng;

      // Send SYNC_POSITION_ONLY (Mondstadt mainland vector: cx=1500, cy=-2000 -> lat=0.3711837162, lng=0.6514836004)
      const setViewBefore = window.__ghSetViewCalls.length;
      window.__ghSendServerEvent({
        type: 'SYNC_POSITION_ONLY',
        map_id: 2,
        lat: -2000,
        lng: 1500,
        heading: 90,
        camera_heading: 135,
        zoom_ratio_t: 0.5,
        has_world_coords: true
      });
      await waitUntil(
        () => window.__ghSetViewCalls.length > setViewBefore && Boolean(window.__ghLastLeafletMarker),
        { label: 'AppSample SYNC_POSITION_ONLY setView and player marker' }
      );
      const setView = window.__ghSetViewCalls[window.__ghSetViewCalls.length - 1] || null;
      const markerAfterSync = window.__ghLastLeafletMarker ? window.__ghLastLeafletMarker.getLatLng() : null;

      // Send LIVE_POSITION (slight step) -> triggers panTo & updates arrow/cone CSS vars
      const panToBefore = window.__ghPanToCalls.length;
      window.__ghSendServerEvent({
        type: 'LIVE_POSITION',
        map_id: 2,
        lat: -1990,
        lng: 1510,
        heading: 180,
        camera_heading: 225,
        is_underground: false
      });
      await waitUntil(
        () => window.__ghPanToCalls.length > panToBefore && Boolean(document.querySelector('.gh-player-marker-wrap')),
        { label: 'AppSample LIVE_POSITION panTo and player marker wrap' }
      );
      const panTo = window.__ghPanToCalls[window.__ghPanToCalls.length - 1] || null;
      const wrap = document.querySelector('.gh-player-marker-wrap');
      const cssDir = wrap ? wrap.style.getPropertyValue('--gh-dir').trim() : null;
      const cssRot = wrap ? wrap.style.getPropertyValue('--gh-rot').trim() : null;
      const hasFov = wrap ? wrap.classList.contains('gh-has-fov') : false;

      return {
        ok: b.providerId === 'appsample' && Boolean(ctx) && mapId === 2 &&
            hasCal && calAnchorCount === 8 && calSwap === false &&
            hasNearby && hasLan &&
            Boolean(setView) && Boolean(markerAfterSync) && Boolean(panTo) &&
            parseFloat(cssDir) === 180 && parseFloat(cssRot) === 225 && hasFov,
        providerId: b.providerId,
        mapId,
        hasCal,
        calAnchorCount,
        calSwap,
        hasNearby,
        hasLan,
        setView,
        markerAfterSync,
        panTo,
        cssDir,
        cssRot,
        hasFov
      };
    })()`);
    record('appsample_boot_sync_and_bridge', asBootRes.ok, `provider=${asBootRes.providerId} mapId=${asBootRes.mapId} anchors=${asBootRes.calAnchorCount} dir=${asBootRes.cssDir} rot=${asBootRes.cssRot}`);

    // (c) Coordinate transforms against tests/fixtures/multimap/transform_vectors.json (all providers & zones)
    const vecRes = await page.eval(`(() => {
      const doc = ${JSON.stringify(vectorsDoc)};
      const CT = window.GHCoordTransform;
      if (!CT) return { ok: false, errors: ['window.GHCoordTransform missing'] };
      const tolF = doc.tolerances.forward_abs;
      const tolL = doc.tolerances.leaflet_abs;
      const tolR = doc.tolerances.roundtrip_canonical_abs;
      const errors = [];
      let checked = 0;
      for (const v of doc.vectors) {
        const tf = CT.getTransform(v.provider, v.map_id);
        if (!tf) { errors.push(v.id + ': missing transform'); continue; }
        if (Boolean(tf.swap_lat_lng) !== Boolean(v.swap_lat_lng)) {
          errors.push(v.id + ': swap_lat_lng mismatch');
        }
        const fwd = CT.forward(tf, v.canonical.x, v.canonical.y);
        if (!fwd || Math.abs(fwd[0] - v.expected_provider.x) > tolF || Math.abs(fwd[1] - v.expected_provider.y) > tolF) {
          errors.push(v.id + ': forward mismatch got=' + JSON.stringify(fwd));
        }
        const ll = CT.canonicalToLeaflet(tf, v.canonical.y, v.canonical.x);
        if (!ll || Math.abs(ll[0] - v.expected_leaflet.lat) > tolL || Math.abs(ll[1] - v.expected_leaflet.lng) > tolL) {
          errors.push(v.id + ': leaflet mismatch got=' + JSON.stringify(ll));
        }
        const rt = CT.leafletToCanonical(tf, ll[0], ll[1]);
        if (!rt || Math.abs(rt.lng - v.canonical.x) > tolR || Math.abs(rt.lat - v.canonical.y) > tolR) {
          errors.push(v.id + ': roundtrip mismatch got=' + JSON.stringify(rt));
        }
        checked++;
      }
      return { ok: errors.length === 0 && checked === doc.vectors.length, checked, errors: errors.slice(0, 5) };
    })()`);
    record('coord_transform_vectors_parity', vecRes.ok, `checked=${vecRes.checked}/${vectorsDoc.vectors.length}${vecRes.errors.length ? ' errors=' + vecRes.errors.join('; ') : ''}`);

    // (c2 + f) AppSample visible pins: namespacing, landmark exclusion, inverse coordinates across Mainland + Inazuma + Easybreeze
    const asPinsRes = await page.eval(`(() => {
      // Enable o111 alongside default types to test Inazuma + Easybreeze + underground pins
      window.__ghFixtureHandles.store.__setTypes(['o3', 'o5', 'o6', 'o111']);
      const pins = window.__GH_BRIDGE__.queryNearbyUncollectedPins();
      const ids = pins.map((p) => p.id);
      const allNamespaced = pins.length > 0 && pins.every((p) => p.id.startsWith('appsample:'));
      const noLandmarks = !ids.includes('appsample:2608') && !ids.includes('appsample:2587');
      const hasMainland = pins.find((p) => p.id === 'appsample:301');
      const hasInazuma = pins.find((p) => p.id === 'appsample:16514');
      const hasEasybreeze = pins.find((p) => p.id === 'appsample:87284');
      // Verify inverse pin coordinates match GHCoordTransform.leafletToCanonical
      const tf = window.GHCoordTransform.getTransform('appsample', 2);
      const expIna = window.GHCoordTransform.leafletToCanonical(tf, -0.22243, 0.59061);
      const expEasy = window.GHCoordTransform.leafletToCanonical(tf, 0.054, -0.63953);
      const inaMatch = Boolean(hasInazuma && Math.abs(hasInazuma.lat - expIna.lat) < 1e-6 && Math.abs(hasInazuma.lng - expIna.lng) < 1e-6);
      const easyMatch = Boolean(hasEasybreeze && Math.abs(hasEasybreeze.lat - expEasy.lat) < 1e-6 && Math.abs(hasEasybreeze.lng - expEasy.lng) < 1e-6);
      // Also check honest surface vs underground classification
      const surfacePin301 = pins.find((p) => p.id === 'appsample:301');
      const ugPin20413 = pins.find((p) => p.id === 'appsample:20413');
      return {
        ok: allNamespaced && noLandmarks && Boolean(hasMainland) && inaMatch && easyMatch,
        count: pins.length,
        allNamespaced,
        noLandmarks,
        inaMatch,
        easyMatch,
        surfacePin301Ug: surfacePin301 ? { is_underground: surfacePin301.is_underground, floor_id: surfacePin301.floor_id } : null,
        ugPin20413Ug: ugPin20413 ? { is_underground: ugPin20413.is_underground, floor_id: ugPin20413.floor_id } : null
      };
    })()`);
    record('appsample_pin_namespacing_and_inverse_coords', asPinsRes.ok, `count=${asPinsRes.count} namespaced=${asPinsRes.allNamespaced} noLandmarks=${asPinsRes.noLandmarks} inazuma=${asPinsRes.inaMatch} easybreeze=${asPinsRes.easyMatch}`);

    // Honest live-schema check: surface AppSample pins have zoom level=6 and NO layer; underground pins have layer.{groupId,floorId}
    const asUgAccurate = Boolean(
      asPinsRes.surfacePin301Ug && asPinsRes.surfacePin301Ug.is_underground === false &&
      asPinsRes.ugPin20413Ug && asPinsRes.ugPin20413Ug.is_underground === true && asPinsRes.ugPin20413Ug.floor_id === '10'
    );
    record(
      'appsample_live_surface_vs_underground_classification',
      asUgAccurate,
      `surface301=${JSON.stringify(asPinsRes.surfacePin301Ug)} ug20413=${JSON.stringify(asPinsRes.ugPin20413Ug)} (expected floor_id="10")`
    );

    // Guide content: AppSample pins with a catalog image must carry it as image_url, so the app's
    // Guide card can show it (pins without one stay empty).
    const asGuideRes = await page.eval(`(() => {
      window.__ghFixtureHandles.store.__setTypes(['o3', 'o5', 'o6', 'o111', 'o185']);
      const pins = window.__GH_BRIDGE__.queryNearbyUncollectedPins();
      const withImg = pins.find((p) => p.id === 'appsample:15130');
      const noImg = pins.find((p) => p.id === 'appsample:301');
      window.__ghFixtureHandles.store.__setTypes(['o3', 'o5', 'o6', 'o111']);
      return {
        withImg: withImg ? withImg.image_url : null,
        noImg: noImg ? noImg.image_url : null
      };
    })()`);
    record(
      'appsample_guide_image_from_catalog',
      asGuideRes.withImg === 'https://game-cdn.appsample.com/gim/item-imgs/15130.jpg' && asGuideRes.noImg === '',
      `15130=${JSON.stringify(asGuideRes.withImg)} 301=${JSON.stringify(asGuideRes.noImg)}`
    );

    // Community guide key: the app fetches the comments thread (summary + player screenshots)
    // only for markers whose popup shows comments, keyed by marker type and id.
    const asCommunityRes = await page.eval(`(() => {
      const h = window.__ghFixtureHandles;
      h.store.__setTypes(['o3', 'o5', 'o6', 'o111', 'o185']);
      const pick = () => {
        const pins = window.__GH_BRIDGE__.queryNearbyUncollectedPins();
        const p6 = pins.find((p) => p.id === 'appsample:301');
        const p3 = pins.find((p) => p.id === 'appsample:15130');
        return { p6: p6 && [p6.type_code, p6.community_guide], p3: p3 && [p3.type_code, p3.community_guide] };
      };
      const on = pick();
      h.catalog.config.features.comments = false;
      const off = pick();
      h.catalog.config.features.comments = true;
      h.store.__setTypes(['o3', 'o5', 'o6', 'o111']);
      return { on, off };
    })()`);
    record(
      'appsample_community_guide_key_follows_comment_rules',
      JSON.stringify(asCommunityRes.on) === JSON.stringify({ p6: ['o5', true], p3: ['o185', false] }) &&
        JSON.stringify(asCommunityRes.off) === JSON.stringify({ p6: ['o5', false], p3: ['o185', false] }),
      JSON.stringify(asCommunityRes)
    );

    // /lan_pins canonical 10-element schema + >2000 distance/unmarked prioritization (shiinro bug fix)
    const asLanSchemaAndCapRes = await page.eval(`(async () => {
      const h = window.__ghFixtureHandles;
      const CT = window.GHCoordTransform;
      const tf = CT.getTransform('appsample', 2);

      // Part 1: verify canonical 11-element tuple columns + deduplicated icon_urls on existing /lan_pins snapshot
      const lanReqs0 = window.__ghRequests.filter((r) => r.path === '/lan_pins');
      const last0 = lanReqs0[lanReqs0.length - 1] && lanReqs0[lanReqs0.length - 1].body;
      const row301 = last0 && Array.isArray(last0.pins) ? last0.pins.find((r) => r[0] === 'appsample:301') : null;
      const row20413 = last0 && Array.isArray(last0.pins) ? last0.pins.find((r) => r[0] === 'appsample:20413') : null;
      const iconUrls0 = last0 && Array.isArray(last0.icon_urls) ? last0.icon_urls : [];
      const schemaOk = Boolean(
        last0 &&
        row301 && row301.length === 11 &&
        row301[3] === 5 && row301[4] === null && row301[5] === 0 &&
        last0.names[row301[6]] === 'Anemoculus' &&
        row301[7] === 0 && row301[8] === 0 && row301[9] === 0 &&
        typeof row301[10] === 'number' && row301[10] >= 0 &&
        String(iconUrls0[row301[10]] || '').startsWith('https://') &&
        row20413 && row20413.length === 11 &&
        row20413[3] === 111 && row20413[4] === '10' && row20413[5] === 0 &&
        last0.names[row20413[6]] === 'Book' &&
        row20413[7] === 1 && row20413[8] === 1 && row20413[9] === 0 &&
        typeof row20413[10] === 'number' && row20413[10] >= 0 &&
        String(iconUrls0[row20413[10]] || '').startsWith('https://')
      );

      // Part 2: reproduce shiinro's AppSample >2000 marker truncation (2200 Mondstadt o17 + 1900 marked Snezhnaya + 5 tail uncollected Snezhnaya)
      const origState = h.store.getState();
      const origMarkers = origState.markers;
      const origTypes = [...origState.types];
      const origFound = new Set(origState.found);
      const origAllMarkers = h.catalog.allMarkers;
      const origMsgMarkers = Object.assign({}, (h.appCtx && h.appCtx.data && h.appCtx.data.messages && h.appCtx.data.messages.markers) || {});

      let capOk = false;
      let jumpOk = false;
      let diag = {};
      let tryFailed = false;
      try {
        const mondFwd = CT.forward(tf, 1500, -2000);
        const snezFwd = CT.forward(tf, -4977, -7600);
        const bigMarkers = [];
        for (let i = 0; i < 2200; i++) {
          bigMarkers.push({
            id: String(800000 + i),
            type: 'o17',
            mapId: 2,
            level: 5,
            position: { x: mondFwd[0] + (i % 50) * 0.0001, y: mondFwd[1] + Math.floor(i / 50) * 0.0001 }
          });
        }
        const bigFound = new Set();
        for (let i = 0; i < 1900; i++) {
          const mid = String(850000 + i);
          bigFound.add(mid);
          bigMarkers.push({
            id: mid,
            type: 'o17',
            mapId: 2,
            level: 5,
            position: { x: snezFwd[0] + (i % 40) * 0.00002, y: snezFwd[1] + Math.floor(i / 40) * 0.00002 }
          });
        }
        const tailTargets = [
          { id: '990001', type: 'o44', title: 'Exquisite Chest', layer: null },
          { id: '990002', type: 'o45', title: 'Precious Chest', layer: null },
          { id: '990003', type: 'o269', title: 'Remarkable Chest', layer: { groupId: 235, floorId: 349 } },
          { id: '990004', type: 'o77', title: 'Mini Puzzle', layer: { groupId: 235, floorId: 349 } },
          { id: '990005', type: 'o836', title: 'Prime Ice Construct', layer: { groupId: 236, floorId: 351 } }
        ];
        for (let i = 0; i < tailTargets.length; i++) {
          const t = tailTargets[i];
          bigMarkers.push({
            id: t.id,
            type: t.type,
            mapId: 2,
            level: 5,
            title: t.title,
            position: { x: snezFwd[0] + (i + 1) * 0.0002, y: snezFwd[1] - (i + 1) * 0.0002 },
            ...(t.layer ? { layer: t.layer } : {})
          });
        }

        const reqBeforeBig = window.__ghRequests.filter((r) => r.path === '/lan_pins').length;
        h.catalog.allMarkers = bigMarkers;
        h.store.setState({ markers: bigMarkers, types: ['o17', 'o44', 'o45', 'o269', 'o77', 'o836'], found: bigFound });
        await waitUntil(
          () => window.__ghRequests.filter((r) => r.path === '/lan_pins').length > reqBeforeBig,
          { label: 'AppSample /lan_pins after bigMarkers setState' }
        );
        // Required throttle window: pushNearbyPins enforces minInterval = 300ms for LIVE_POSITION (moved > 15).
        await new Promise((r) => setTimeout(r, 340));

        const reqBeforeSnez = window.__ghRequests.filter((r) => r.path === '/lan_pins').length;
        window.__ghSendServerEvent({
          type: 'LIVE_POSITION',
          map_id: 2,
          lat: -7600,
          lng: -4977,
          heading: 90,
          camera_heading: 90
        });
        await waitUntil(
          () => window.__ghRequests.filter((r) => r.path === '/lan_pins').length > reqBeforeSnez,
          { label: 'AppSample /lan_pins after Snezhnaya LIVE_POSITION' }
        );

        const lanAfterSnez = window.__ghRequests.filter((r) => r.path === '/lan_pins');
        const snezReq = lanAfterSnez.length > reqBeforeSnez ? lanAfterSnez[lanAfterSnez.length - 1].body : null;
        const snezMap = new Map((snezReq && Array.isArray(snezReq.pins) ? snezReq.pins : []).map((r) => [r[0], r]));
        const r44 = snezMap.get('appsample:990001');
        const r45 = snezMap.get('appsample:990002');
        const r269 = snezMap.get('appsample:990003');
        const r77 = snezMap.get('appsample:990004');
        const r836 = snezMap.get('appsample:990005');
        capOk = Boolean(
          snezReq &&
          Array.isArray(snezReq.pins) && snezReq.pins.length === 2000 &&
          r44 && r44[3] === 44 && r44[4] === null && r44[7] === 0 &&
          r45 && r45[3] === 45 && r45[4] === null && r45[7] === 0 &&
          r269 && r269[3] === 269 && r269[4] === '349' && r269[7] === 1 && r269[8] === 1 && snezReq.names[r269[6]] === 'Remarkable Chest' &&
          r77 && r77[3] === 77 && r77[4] === '349' && r77[7] === 1 &&
          r836 && r836[3] === 836 && r836[4] === '351' && r836[7] === 1
        );

        // Teleport back to Mondstadt immediately (< 2500 ms) -> movedFar bypasses throttle and updates firstId
        // Required throttle window: pushNearbyPins enforces minInterval = 300ms for LIVE_POSITION (moved > 15);
        // stays well under the 2500ms LAN snapshot throttle so movedFar bypass is still exercised.
        await new Promise((r) => setTimeout(r, 340));
        const reqBeforeJump = lanAfterSnez.length;
        window.__ghSendServerEvent({
          type: 'LIVE_POSITION',
          map_id: 2,
          lat: -2000,
          lng: 1500,
          heading: 0,
          camera_heading: 0
        });
        await waitUntil(
          () => window.__ghRequests.filter((r) => r.path === '/lan_pins').length > reqBeforeJump,
          { label: 'AppSample /lan_pins after Mondstadt LIVE_POSITION' }
        );
        const lanAfterJump = window.__ghRequests.filter((r) => r.path === '/lan_pins');
        const jumpReq = lanAfterJump.length > reqBeforeJump ? lanAfterJump[lanAfterJump.length - 1].body : null;
        jumpOk = Boolean(
          jumpReq &&
          Array.isArray(jumpReq.pins) && jumpReq.pins.length === 2000 &&
          snezReq && snezReq.pins.length > 0 &&
          jumpReq.pins[0][0] !== snezReq.pins[0][0]
        );
        diag = {
          snezCount: snezReq ? snezReq.pins.length : 0,
          snezFirst: snezReq && snezReq.pins[0] ? snezReq.pins[0][0] : null,
          jumpFirst: jumpReq && jumpReq.pins[0] ? jumpReq.pins[0][0] : null,
          r269,
          hasAll5: Boolean(r44 && r45 && r269 && r77 && r836)
        };
      } catch (e) {
        tryFailed = true;
        throw e;
      } finally {
        const reqBeforeRestore = window.__ghRequests.filter((r) => r.path === '/lan_pins').length;
        h.catalog.allMarkers = origAllMarkers;
        h.store.setState({ markers: origMarkers, types: origTypes, found: origFound });
        if (!tryFailed) {
          await waitUntil(
            () => window.__ghRequests.filter((r) => r.path === '/lan_pins').length > reqBeforeRestore,
            { label: 'AppSample /lan_pins after restoring origMarkers' }
          );
        }
      }

      return { ok: schemaOk && capOk && jumpOk, schemaOk, capOk, jumpOk, diag };
    })()`);
    record('appsample_lan_pins_schema_and_distance_cap', asLanSchemaAndCapRes.ok, JSON.stringify(asLanSchemaAndCapRes));

    // AppSample popup getOpenPopupPin: uses m.layer.floorId instead of legacy m.sid
    const asPopupFloorRes = await page.eval(`(async () => {
      const h = window.__ghFixtureHandles;
      const beforeNav = window.__ghRequests.filter((r) => r.path === '/nav_command').length;
      h.renderInfoWindow('18596');
      await waitUntil(
        () => document.getElementById('gh-popup-navigate-btn')?.dataset.ghPinId === 'appsample:18596',
        { label: 'AppSample popup navigate button for appsample:18596' }
      );
      const navBtn = document.getElementById('gh-popup-navigate-btn');
      if (navBtn) navBtn.click();
      await waitUntil(
        () => window.__ghRequests.filter((r) => r.path === '/nav_command').slice(beforeNav).some((r) => r.body && r.body.action === 'lock_target'),
        { label: 'AppSample /nav_command lock_target request' }
      );

      const navReqs = window.__ghRequests.filter((r) => r.path === '/nav_command').slice(beforeNav);
      const lockReq = navReqs.find((r) => r.body && r.body.action === 'lock_target');
      const pin = lockReq && lockReq.body && lockReq.body.pin;
      const ok = Boolean(pin && pin.id === 'appsample:18596' && pin.is_underground === true && pin.floor_id === '5');

      // Cleanup lock & popup
      window.__ghSendServerEvent({ type: 'TARGET_LOCK_UPDATED', locked_target: null });
      h.renderInfoWindow(null);
      await waitUntil(
        () => !document.getElementById('gh-popup-navigate-btn') && !document.getElementById('gh-target-lock-pill')?.classList.contains('is-visible'),
        { label: 'AppSample popup and target lock cleanup' }
      );
      return { ok, pin };
    })()`);
    record('appsample_popup_underground_floor', asPopupFloorRes.ok, JSON.stringify(asPopupFloorRes));

    // (e) Target lock clearing on AppSample
    const asLockRes = await page.eval(`(async () => {
      window.__ghSendServerEvent({
        type: 'TARGET_LOCK_UPDATED',
        locked_target: { id: 'appsample:301', name: 'Anemoculus', map_id: 2, lat: -550, lng: -1050 }
      });
      await waitUntil(
        () => Boolean(document.getElementById('gh-target-lock-pill')?.classList.contains('is-visible')),
        { label: 'AppSample lock pill visible for appsample:301' }
      );
      const pill = document.getElementById('gh-target-lock-pill');
      const visibleOwn = Boolean(pill && pill.classList.contains('is-visible'));

      // Foreign provider pin (hoyolab:123) clears pill
      window.__ghSendServerEvent({
        type: 'TARGET_LOCK_UPDATED',
        locked_target: { id: 'hoyolab:123', name: 'HoYo Pin', map_id: 2, lat: 0, lng: 0 }
      });
      await waitUntil(
        () => Boolean(pill && !pill.classList.contains('is-visible')),
        { label: 'AppSample lock pill cleared on hoyolab:123' }
      );
      const clearedOnHoyolab = Boolean(pill && !pill.classList.contains('is-visible'));

      // Re-lock own pin, then foreign kongying:456 clears pill
      window.__ghSendServerEvent({
        type: 'TARGET_LOCK_UPDATED',
        locked_target: { id: 'appsample:301', name: 'Anemoculus', map_id: 2, lat: -550, lng: -1050 }
      });
      await waitUntil(
        () => Boolean(pill && pill.classList.contains('is-visible')),
        { label: 'AppSample lock pill re-visible for appsample:301' }
      );
      const relocked = Boolean(pill && pill.classList.contains('is-visible'));
      window.__ghSendServerEvent({
        type: 'TARGET_LOCK_UPDATED',
        locked_target: { id: 'kongying:456', name: 'KY Pin', map_id: 2, lat: 0, lng: 0 }
      });
      await waitUntil(
        () => Boolean(pill && !pill.classList.contains('is-visible')),
        { label: 'AppSample lock pill cleared on kongying:456' }
      );
      const clearedOnKongying = Boolean(pill && !pill.classList.contains('is-visible'));

      // Re-lock own pin, then null clears pill
      window.__ghSendServerEvent({
        type: 'TARGET_LOCK_UPDATED',
        locked_target: { id: 'appsample:301', name: 'Anemoculus', map_id: 2, lat: -550, lng: -1050 }
      });
      await waitUntil(
        () => Boolean(pill && pill.classList.contains('is-visible')),
        { label: 'AppSample lock pill re-visible before null clear' }
      );
      window.__ghSendServerEvent({
        type: 'TARGET_LOCK_UPDATED',
        locked_target: null
      });
      await waitUntil(
        () => Boolean(pill && !pill.classList.contains('is-visible')),
        { label: 'AppSample lock pill cleared on null' }
      );
      const clearedOnNull = Boolean(pill && !pill.classList.contains('is-visible'));

      return {
        ok: visibleOwn && clearedOnHoyolab && relocked && clearedOnKongying && clearedOnNull,
        visibleOwn, clearedOnHoyolab, relocked, clearedOnKongying, clearedOnNull
      };
    })()`);
    record('appsample_target_lock_clearing', asLockRes.ok, JSON.stringify(asLockRes));

    // (e2) AppSample 4-corner target reticle overlay (auto, locked, route, map mismatch, foreign clear, null)
    const asReticleRes = await page.eval(`(async () => {
      const h = window.__ghFixtureHandles;
      const CT = window.GHCoordTransform;
      const tf = CT.getTransform('appsample', 2);
      const canon301 = CT.leafletToCanonical(tf, 0.24676, 0.43245);

      // 1. Auto target via NAV_TARGET_UPDATED
      window.__ghSendServerEvent({
        type: 'NAV_TARGET_UPDATED',
        target_provider: 'appsample',
        target: { id: 'appsample:301', name: 'Anemoculus', map_id: 2, lat: canon301.lat, lng: canon301.lng, mode: 'auto', is_locked: false, is_route_stop: false }
      });
      await waitUntil(
        () => Boolean(h.map.getPane('ghTargetPane')?.querySelector('.gh-target-reticle-wrap.is-auto[data-target-id="appsample:301"]')),
        { label: 'AppSample auto target reticle for appsample:301' }
      );
      const pane = h.map.getPane('ghTargetPane');
      const wrap1 = pane ? pane.querySelector('.gh-target-reticle-wrap') : null;
      const autoOk = Boolean(
        pane &&
        pane.style.zIndex === '680' &&
        pane.style.pointerEvents === 'none' &&
        wrap1 &&
        wrap1.classList.contains('is-auto') &&
        wrap1.getAttribute('data-target-id') === 'appsample:301' &&
        wrap1.querySelectorAll('.gh-reticle-corner').length === 4 &&
        window.__GH_BRIDGE__.getActiveTarget()?.mode === 'auto'
      );

      // 2. Locked target via TARGET_LOCK_UPDATED
      window.__ghSendServerEvent({
        type: 'TARGET_LOCK_UPDATED',
        locked_target: { id: 'appsample:302', name: 'Locked Chest', map_id: 2, lat: canon301.lat, lng: canon301.lng }
      });
      await waitUntil(
        () => Boolean(pane?.querySelector('.gh-target-reticle-wrap.is-locked[data-target-id="appsample:302"]')),
        { label: 'AppSample locked target reticle for appsample:302' }
      );
      const wrap2 = pane ? pane.querySelector('.gh-target-reticle-wrap') : null;
      const lockOk = Boolean(
        wrap2 &&
        wrap2.classList.contains('is-locked') &&
        wrap2.getAttribute('data-target-id') === 'appsample:302' &&
        window.__GH_BRIDGE__.getActiveTarget()?.mode === 'locked'
      );

      // 3. Route stop via NAV_TARGET_UPDATED with section accent
      window.__ghSendServerEvent({ type: 'TARGET_LOCK_UPDATED', locked_target: null });
      window.__ghSendServerEvent({
        type: 'NAV_TARGET_UPDATED',
        target_provider: 'appsample',
        target: { id: 'appsample:301', name: 'Route Stop', map_id: 2, lat: canon301.lat, lng: canon301.lng, mode: 'route', is_locked: false, is_route_stop: true, accent: '#fde047' }
      });
      await waitUntil(
        () => Boolean(pane?.querySelector('.gh-target-reticle-wrap.is-route')),
        { label: 'AppSample route target reticle' }
      );
      const wrap3 = pane ? pane.querySelector('.gh-target-reticle-wrap') : null;
      const routeOk = Boolean(
        wrap3 &&
        wrap3.classList.contains('is-route') &&
        wrap3.style.getPropertyValue('--gh-reticle-accent').trim() === '#fde047'
      );

      // 4. Map mismatch hides reticle while preserving target; matching map restores
      window.__ghSendServerEvent({
        type: 'NAV_TARGET_UPDATED',
        target_provider: 'appsample',
        target: { id: 'appsample:301', name: 'Enka Pin', map_id: 7, lat: 10, lng: 20, mode: 'auto', is_locked: false, is_route_stop: false }
      });
      await waitUntil(
        () => Boolean(pane && !pane.querySelector('.gh-target-reticle-wrap') && window.__GH_BRIDGE__.getActiveTarget()?.map_id === 7),
        { label: 'AppSample reticle hidden on map_id=7 mismatch' }
      );
      const hiddenOnMismatch = Boolean(pane && !pane.querySelector('.gh-target-reticle-wrap') && window.__GH_BRIDGE__.getActiveTarget()?.map_id === 7);

      // 5. Foreign provider and null clear cleanly
      window.__ghSendServerEvent({
        type: 'NAV_TARGET_UPDATED',
        target_provider: 'appsample',
        target: { id: 'appsample:301', name: 'Back', map_id: 2, lat: canon301.lat, lng: canon301.lng, mode: 'auto', is_locked: false, is_route_stop: false }
      });
      await waitUntil(
        () => Boolean(pane?.querySelector('.gh-target-reticle-wrap[data-target-id="appsample:301"]')),
        { label: 'AppSample reticle restored on map_id=2 before foreign clear' }
      );
      window.__ghSendServerEvent({
        type: 'NAV_TARGET_UPDATED',
        target_provider: 'hoyolab',
        target: { id: 'hoyolab:123', name: 'HoYo', map_id: 2, lat: 0, lng: 0, mode: 'auto' }
      });
      await waitUntil(
        () => !document.querySelector('.gh-target-reticle-wrap') && window.__GH_BRIDGE__.getActiveTarget() === null,
        { label: 'AppSample reticle cleared on foreign hoyolab target' }
      );
      const clearedForeign = Boolean(!document.querySelector('.gh-target-reticle-wrap') && window.__GH_BRIDGE__.getActiveTarget() === null);

      window.__ghSendServerEvent({ type: 'NAV_TARGET_UPDATED', target: null });
      // negative settle: verify target=null keeps reticle absent and activeTarget null
      await new Promise((r) => setTimeout(r, 40));
      const clearedNull = Boolean(!document.querySelector('.gh-target-reticle-wrap') && window.__GH_BRIDGE__.getActiveTarget() === null);

      return {
        ok: autoOk && lockOk && routeOk && hiddenOnMismatch && clearedForeign && clearedNull,
        autoOk, lockOk, routeOk, hiddenOnMismatch, clearedForeign, clearedNull
      };
    })()`);
    record('appsample_target_reticle_overlay', asReticleRes.ok, JSON.stringify(asReticleRes));

    // (f + g) AppSample routing isolation + guest mark error & toast
    const asMarkRes = await page.eval(`(async () => {
      const beforeFeedback = window.__ghRequests.filter((r) => r.path === '/action_feedback').length;
      const beforeTotal = window.__ghRequests.length;
      // Ignored: pure-digit HoYoLAB id, foreign kongying id, mismatched target_provider, mismatched owner_tab_id, GH_CMD_EXPORT_PINS
      window.__ghSendServerEvent({ type: 'NAV_MARK_PIN', pin_id: '123456', action: 'mark', _seq: 10 });
      window.__ghSendServerEvent({ type: 'NAV_MARK_PIN', pin_id: 'kongying:1288', action: 'mark', _seq: 11 });
      window.__ghSendServerEvent({ type: 'NAV_MARK_PIN', pin_id: 'appsample:301', action: 'mark', target_provider: 'kongying', _seq: 12 });
      window.__ghSendServerEvent({ type: 'NAV_MARK_PIN', pin_id: 'appsample:301', action: 'mark', owner_tab_id: 'other_tab_xyz', _seq: 13 });
      window.__ghSendServerEvent({ type: 'GH_CMD_EXPORT_PINS', _seq: 14 });
      // negative settle: verify foreign/mismatched NAV_MARK_PIN and GH_CMD_EXPORT_PINS emit zero /action_feedback or export requests
      await new Promise((r) => setTimeout(r, 80));
      const afterIgnoredFeedback = window.__ghRequests.filter((r) => r.path === '/action_feedback').length;
      const afterIgnoredExport = window.__ghRequests.slice(beforeTotal).filter((r) => r.path.includes('export')).length;

      // Valid guest mark on AppSample -> expects status='error', sign-in detail, and visible #gh-mini-toast
      window.__ghSendServerEvent({
        type: 'NAV_MARK_PIN',
        pin_id: 'appsample:301',
        action: 'mark',
        target_provider: 'appsample',
        owner_tab_id: window.__GH_BRIDGE__.tabId,
        _seq: 15
      });
      await waitUntil(
        () => window.__ghRequests.some((r) => r.path === '/action_feedback' && r.body?.seq === 15) && Boolean(document.getElementById('gh-mini-toast')?.classList.contains('is-visible')),
        { label: 'AppSample guest NAV_MARK_PIN seq=15 feedback and mini toast' }
      );
      const feedbacks = window.__ghRequests.filter((r) => r.path === '/action_feedback');
      const lastFb = feedbacks[feedbacks.length - 1] || null;
      const toastEl = document.getElementById('gh-mini-toast');
      const toastVisible = Boolean(toastEl && toastEl.classList.contains('is-visible'));
      const toastText = toastEl ? toastEl.textContent : '';
      const ignoredAll = (afterIgnoredFeedback === beforeFeedback) && afterIgnoredExport === 0;
      const guestErrorOk = Boolean(
        lastFb && lastFb.body &&
        lastFb.body.status === 'error' &&
        lastFb.body.pin_id === 'appsample:301' &&
        String(lastFb.body.detail || '').includes('Sign in on AppSample to mark/unmark pins') &&
        toastVisible && toastText.includes('Sign in on AppSample to mark/unmark pins')
      );
      return {
        ok: ignoredAll && guestErrorOk,
        ignoredAll,
        guestErrorOk,
        feedbackDetail: lastFb?.body?.detail || null,
        toastVisible,
        toastText
      };
    })()`);
    record('appsample_routing_isolation_and_guest_mark_error', asMarkRes.ok, `ignoredAll=${asMarkRes.ignoredAll} detail="${asMarkRes.feedbackDetail}" toastVisible=${asMarkRes.toastVisible}`);

    // (h1) AppSample LAN_FOCUS_PIN: isolation, transformed camera focus, underground overlay & popup
    const asFocusRes = await page.eval(`(async () => {
      const h = window.__ghFixtureHandles;
      const CT = window.GHCoordTransform;
      const tf = CT.getTransform('appsample', 2);
      const canon = CT.leafletToCanonical(tf, -0.24196, 0.61993);
      const baseViews = window.__ghSetViewCalls.length;

      // Ignored: foreign provider, un-namespaced id, wrong target_provider, wrong owner_tab_id
      window.__ghSendServerEvent({ type: 'LAN_FOCUS_PIN', pin_id: 'kongying:1288', map_id: 2, lat: canon.lat, lng: canon.lng });
      window.__ghSendServerEvent({ type: 'LAN_FOCUS_PIN', pin_id: '18596', map_id: 2, lat: canon.lat, lng: canon.lng });
      window.__ghSendServerEvent({ type: 'LAN_FOCUS_PIN', pin_id: 'appsample:18596', map_id: 2, lat: canon.lat, lng: canon.lng, target_provider: 'kongying' });
      window.__ghSendServerEvent({ type: 'LAN_FOCUS_PIN', pin_id: 'appsample:18596', map_id: 2, lat: canon.lat, lng: canon.lng, owner_tab_id: 'wrong_tab' });
      // negative settle: verify ignored LAN_FOCUS_PIN events do not call setView or open popup (focusPin delay is 25-80ms)
      await new Promise((r) => setTimeout(r, 120));
      const ignoredOk = window.__ghSetViewCalls.length === baseViews && !document.querySelector('[data-testid="info-window"]');

      // Valid LAN_FOCUS_PIN for underground pin appsample:18596 (floorId=5, groupId=82)
      window.__ghSendServerEvent({
        type: 'LAN_FOCUS_PIN',
        pin_id: 'appsample:18596',
        map_id: 2,
        lat: canon.lat,
        lng: canon.lng,
        floor_id: '5',
        target_provider: 'appsample',
        owner_tab_id: window.__GH_BRIDGE__.tabId
      });
      await waitUntil(
        () => window.__ghSetViewCalls.length > baseViews && document.querySelector('[data-testid="info-window"]')?.getAttribute('data-marker-id') === '18596' && Boolean(document.getElementById('gh-recenter-btn')?.classList.contains('is-visible')),
        { label: 'AppSample LAN_FOCUS_PIN setView, info-window 18596, and recenter btn' }
      );

      const lastView = window.__ghSetViewCalls[window.__ghSetViewCalls.length - 1];
      const expLl = CT.canonicalToLeaflet(tf, canon.lat, canon.lng);
      const viewOk = Boolean(lastView && Math.abs(lastView.lat - expLl[0]) < 1e-5 && Math.abs(lastView.lng - expLl[1]) < 1e-5);
      const st = h.store.getState();
      const overlayOk = Boolean(st.overlay && st.overlay.mode === 'group' && st.overlay.groupId === 82 && st.overlay.floorId === 5 && h.adapter.activeOverlayIds.includes(5));
      const infoWin = document.querySelector('[data-testid="info-window"]');
      const popupOk = Boolean(infoWin && infoWin.getAttribute('data-marker-id') === '18596');
      const recenterVisible = Boolean(document.getElementById('gh-recenter-btn')?.classList.contains('is-visible'));

      // Reset state for subsequent tests
      h.renderInfoWindow(null);
      h.store.setState({ overlay: { mode: 'none' }, popupOpen: false, selectedId: null });
      h.mapSync.applyOverlay();
      window.__GH_BRIDGE__.recenter();

      return { ok: ignoredOk && viewOk && overlayOk && popupOk && recenterVisible, ignoredOk, viewOk, overlayOk, popupOk, recenterVisible, overlay: st.overlay };
    })()`);
    record('appsample_lan_focus_pin', asFocusRes.ok, JSON.stringify(asFocusRes));

    // (h2) AppSample LAN_SET_FLOOR: group/floor selection, surface reset, and provider routing guard
    const asFloorRes = await page.eval(`(async () => {
      const h = window.__ghFixtureHandles;
      window.__ghSendServerEvent({
        type: 'LAN_SET_FLOOR',
        floor_id: '10',
        target_provider: 'appsample',
        owner_tab_id: window.__GH_BRIDGE__.tabId
      });
      await waitUntil(
        () => h.store.getState().overlay?.floorId === 10 && h.adapter.activeOverlayIds.includes(10),
        { label: 'AppSample LAN_SET_FLOOR floor 10' }
      );
      const ugSt = h.store.getState().overlay;
      const ugIds = [...h.adapter.activeOverlayIds];
      const ugOk = Boolean(ugSt && ugSt.mode === 'group' && ugSt.groupId === 84 && ugSt.floorId === 10 && ugIds.length === 1 && ugIds[0] === 10);

      // Surface reset
      window.__ghSendServerEvent({
        type: 'LAN_SET_FLOOR',
        floor_id: '0',
        target_provider: 'appsample',
        owner_tab_id: window.__GH_BRIDGE__.tabId
      });
      await waitUntil(
        () => h.store.getState().overlay?.mode === 'none' && h.adapter.activeOverlayIds.length === 0,
        { label: 'AppSample LAN_SET_FLOOR surface reset' }
      );
      const surfSt = h.store.getState().overlay;
      const surfOk = Boolean(surfSt && surfSt.mode === 'none' && h.adapter.activeOverlayIds.length === 0);

      // Mismatched provider ignored
      window.__ghSendServerEvent({
        type: 'LAN_SET_FLOOR',
        floor_id: '5',
        target_provider: 'kongying'
      });
      // negative settle: verify mismatched target_provider LAN_SET_FLOOR is ignored
      await new Promise((r) => setTimeout(r, 50));
      const ignoredOk = h.store.getState().overlay.mode === 'none';

      return { ok: ugOk && surfOk && ignoredOk, ugOk, surfOk, ignoredOk, ugSt, surfSt };
    })()`);
    record('appsample_lan_set_floor', asFloorRes.ok, JSON.stringify(asFloorRes));

    // (h3) AppSample ROUTE_UPDATED: route bar + transformed SVG polyline & stops + map-switch clear/redraw
    const asRouteRes = await page.eval(`(async () => {
      const h = window.__ghFixtureHandles;
      const CT = window.GHCoordTransform;
      const tf = CT.getTransform('appsample', 2);
      const stop0 = { id: 'appsample:301', kind: 'collectible', lat: -2000, lng: 1500, collected: false };
      const stop1 = { id: 'appsample:16514', kind: 'collectible', lat: 5500, lng: 1500, collected: false };
      const exp0 = CT.canonicalToLeaflet(tf, stop0.lat, stop0.lng);
      const exp1 = CT.canonicalToLeaflet(tf, stop1.lat, stop1.lng);
      const baseLng1 = tf.base.ax * stop1.lng + tf.base.bx;

      window.__ghSendServerEvent({
        type: 'ROUTE_UPDATED',
        active: true,
        title: 'Inazuma Route',
        provider: 'hoyolab',
        map_id: 2,
        active_section: 0,
        section_count: 2,
        section_done: 0,
        section_total: 2,
        section_color: '#7EE8FF',
        active_edges: [[0, 1]],
        active_stops: [stop0, stop1]
      });
      await waitUntil(
        () => Boolean(document.getElementById('gh-route-bar') && document.getElementById('gh-tsp-route-svg')?.querySelector('.gh-route-leg')),
        { label: 'AppSample ROUTE_UPDATED route bar and SVG' }
      );

      const bar = document.getElementById('gh-route-bar');
      const svg = document.getElementById('gh-tsp-route-svg');
      const leg = svg ? svg.querySelector('.gh-route-leg') : null;
      const stops = svg ? svg.querySelectorAll('.gh-tsp-stop') : [];
      const fromParts = leg ? leg.getAttribute('data-leaflet-from').split(',').map(Number) : [];
      const toParts = leg ? leg.getAttribute('data-leaflet-to').split(',').map(Number) : [];
      const drawnCoordsOk = Boolean(
        bar && bar.textContent.includes('Inazuma Route') && bar.textContent.includes('S1/2') &&
        svg && leg && stops.length === 2 &&
        Math.abs(fromParts[0] - exp0[0]) < 1e-4 && Math.abs(fromParts[1] - exp0[1]) < 1e-4 &&
        Math.abs(toParts[0] - exp1[0]) < 1e-4 && Math.abs(toParts[1] - exp1[1]) < 1e-4 &&
        Math.abs(toParts[1] - baseLng1) > 0.15
      );

      // Switch to Enkanomiya (map 7) -> route SVG clears automatically
      h.store.__setMapKey('enkanomiya');
      await waitUntil(
        () => !document.getElementById('gh-tsp-route-svg'),
        { label: 'AppSample route SVG cleared on switch to Enkanomiya' }
      );
      const clearedOnSwitch = !document.getElementById('gh-tsp-route-svg');

      // Switch back to Teyvat (map 2) -> route SVG redraws
      h.store.__setMapKey('teyvat');
      await waitUntil(
        () => Boolean(document.getElementById('gh-tsp-route-svg')?.querySelector('.gh-route-leg')),
        { label: 'AppSample route SVG redrawn on return to Teyvat' }
      );
      const redrawnOnReturn = Boolean(document.getElementById('gh-tsp-route-svg')?.querySelector('.gh-route-leg'));

      // Route deactivation clears bar & SVG
      window.__ghSendServerEvent({ type: 'ROUTE_UPDATED', active: false });
      await waitUntil(
        () => !document.getElementById('gh-route-bar') && !document.getElementById('gh-tsp-route-svg') && !document.body.classList.contains('gh-has-route-bar'),
        { label: 'AppSample route bar and SVG cleared on inactive' }
      );
      const clearedOnInactive = !document.getElementById('gh-route-bar') && !document.getElementById('gh-tsp-route-svg') && !document.body.classList.contains('gh-has-route-bar');

      return { ok: drawnCoordsOk && clearedOnSwitch && redrawnOnReturn && clearedOnInactive, drawnCoordsOk, clearedOnSwitch, redrawnOnReturn, clearedOnInactive };
    })()`);
    record('appsample_route_updated_and_map_switch', asRouteRes.ok, JSON.stringify(asRouteRes));

    // (h4) AppSample GH_CMD_ROUTE_IMPORT / GH_CMD_ROUTE_EXPORT / GH_CMD_ROUTE_CLEAR
    const asRouteCmdRes = await page.eval(`(async () => {
      window.__ghMockRouteState = {
        ok: true,
        active: true,
        title: 'Popup Imported',
        map_id: 2,
        active_section: 0,
        section_count: 1,
        section_done: 0,
        section_total: 2,
        section_color: '#52C4A0',
        active_edges: [[0, 1]],
        active_stops: [
          { id: 'appsample:301', kind: 'collectible', lat: -2000, lng: 1500, collected: false },
          { id: 'appsample:302', kind: 'collectible', lat: -1950, lng: 1550, collected: false }
        ]
      };
      const expectedDoc = { schema: 1, title: 'Popup Imported', map_id: 2, sections: [{ name: 'Sec 1', stops: ['301', '302'] }] };
      window.__ghMockRouteExportDoc = { filename: 'popup_imported.ghroute.json', doc: expectedDoc };
      const dlStart = window.__ghDownloads.length;
      const fitStart = window.__ghFitBoundsCalls.length;

      window.__ghSendServerEvent({ type: 'GH_CMD_ROUTE_IMPORT', fit: true });
      await waitUntil(
        () => Boolean(document.getElementById('gh-route-bar')?.textContent.includes('Popup Imported') && document.getElementById('gh-tsp-route-svg')?.querySelector('.gh-route-leg') && window.__ghFitBoundsCalls.length > fitStart),
        { label: 'AppSample GH_CMD_ROUTE_IMPORT bar, SVG, and fitBounds' }
      );
      const importOk = Boolean(
        document.getElementById('gh-route-bar')?.textContent.includes('Popup Imported') &&
        document.getElementById('gh-tsp-route-svg')?.querySelector('.gh-route-leg') &&
        window.__ghFitBoundsCalls.length > fitStart
      );

      window.__ghSendServerEvent({ type: 'GH_CMD_ROUTE_EXPORT' });
      await waitUntil(
        () => window.__ghDownloads.length > dlStart,
        { label: 'AppSample GH_CMD_ROUTE_EXPORT download' }
      );
      const dl = window.__ghDownloads[window.__ghDownloads.length - 1] || null;
      const exportOk = Boolean(
        window.__ghDownloads.length > dlStart &&
        dl && dl.filename === 'popup_imported.ghroute.json' &&
        JSON.parse(dl.content || '{}').title === 'Popup Imported'
      );

      window.__ghSendServerEvent({ type: 'GH_CMD_ROUTE_CLEAR' });
      await waitUntil(
        () => !document.getElementById('gh-route-bar') && !document.getElementById('gh-tsp-route-svg'),
        { label: 'AppSample GH_CMD_ROUTE_CLEAR' }
      );
      const clearOk = !document.getElementById('gh-route-bar') && !document.getElementById('gh-tsp-route-svg');
      window.__ghMockRouteState = { ok: true, active: false };

      return { ok: importOk && exportOk && clearOk, importOk, exportOk, clearOk };
    })()`);
    record('appsample_route_commands_import_export_clear', asRouteCmdRes.ok, JSON.stringify(asRouteCmdRes));

    // (h4b) AppSample Route smart mark parity: guest route stop local_only, guest sync_marked skip, signed-in filter-OFF & foundPending wait
    const asRouteMarkRes = await page.eval(`(async () => {
      const h = window.__ghFixtureHandles;
      const tid = window.__GH_BRIDGE__.tabId;

      // 1. Guest route stop -> local_only (not_logged_in) + syncActiveRouteMarkedIds must NOT emit sync_marked: []
      window.__ghSendServerEvent({
        type: 'ROUTE_UPDATED',
        active: true,
        title: 'Guest Route',
        provider: 'appsample',
        map_id: 2,
        active_section: 0,
        section_count: 1,
        section_done: 0,
        section_total: 1,
        active_edges: [],
        active_stops: [{ id: 'appsample:301', kind: 'collectible', lat: -2000, lng: 1500, collected: false }]
      });
      await waitUntil(
        () => Boolean(document.getElementById('gh-route-bar')?.textContent.includes('Guest Route')),
        { label: 'AppSample Guest Route bar rendered' }
      );
      const syncRouteCallsBefore = window.__ghRequests.filter((r) => r.path === '/route' && r.body?.action === 'sync_marked').length;
      window.__ghSendServerEvent({
        type: 'NAV_MARK_PIN', pin_id: 'appsample:301', action: 'mark', is_route_stop: true,
        name: 'Guest Chest', target_provider: 'appsample', owner_tab_id: tid, _seq: 410
      });
      await waitUntil(
        () => window.__ghRequests.some((r) => r.path === '/action_feedback' && r.body?.seq === 410),
        { label: 'AppSample guest route NAV_MARK_PIN feedback seq=410' }
      );
      // negative settle: verify guest route mark does not emit /route sync_marked
      await new Promise((r) => setTimeout(r, 40));
      const fbGuestRoute = window.__ghRequests.filter((r) => r.path === '/action_feedback').find((r) => r.body?.seq === 410)?.body || null;
      const guestRouteSyncSkipped = window.__ghRequests.filter((r) => r.path === '/route' && r.body?.action === 'sync_marked').length === syncRouteCallsBefore;

      // 2. Signed-in with filter OFF (types: []) + in-flight foundPending -> waits for pending, updates state.found, returns status='ok'
      const st = h.store.getState();
      st.user = { uid: 'u1' };
      st.types = [];
      st.foundPending = 'other';
      setTimeout(() => { st.foundPending = null; }, 140);
      window.__ghSendServerEvent({
        type: 'NAV_MARK_PIN', pin_id: 'appsample:301', action: 'mark', is_route_stop: true,
        name: 'Signed Chest', target_provider: 'appsample', owner_tab_id: tid, _seq: 411
      });
      await waitUntil(
        () => window.__ghRequests.some((r) => r.path === '/action_feedback' && r.body?.seq === 411),
        { label: 'AppSample signed-in foundPending NAV_MARK_PIN feedback seq=411' }
      );
      const fbSignedOk = window.__ghRequests.filter((r) => r.path === '/action_feedback').find((r) => r.body?.seq === 411)?.body || null;
      const markedOk = st.found.has('301') && fbSignedOk?.status === 'ok';

      // 3. Signed-in silent cloud failure (toggleFound resolves without changing state.found)
      //    -> local_only for route stop vs error for normal pin.
      st.found.delete('301');
      const origToggle = h.progress.toggleFound;
      h.progress.toggleFound = async () => {};
      window.__ghSendServerEvent({
        type: 'NAV_MARK_PIN', pin_id: 'appsample:301', action: 'mark', is_route_stop: true,
        name: 'Silent Fail Route', target_provider: 'appsample', owner_tab_id: tid, _seq: 412
      });
      await waitUntil(
        () => window.__ghRequests.some((r) => r.path === '/action_feedback' && r.body?.seq === 412),
        { label: 'AppSample silent-fail route NAV_MARK_PIN feedback seq=412' }
      );
      const fbSilentRoute = window.__ghRequests.filter((r) => r.path === '/action_feedback').find((r) => r.body?.seq === 412)?.body || null;
      window.__ghSendServerEvent({
        type: 'NAV_MARK_PIN', pin_id: 'appsample:301', action: 'mark', is_route_stop: false,
        name: 'Silent Fail Normal', target_provider: 'appsample', owner_tab_id: tid, _seq: 413
      });
      await waitUntil(
        () => window.__ghRequests.some((r) => r.path === '/action_feedback' && r.body?.seq === 413),
        { label: 'AppSample silent-fail normal NAV_MARK_PIN feedback seq=413' }
      );
      const fbSilentNormal = window.__ghRequests.filter((r) => r.path === '/action_feedback').find((r) => r.body?.seq === 413)?.body || null;

      h.progress.toggleFound = origToggle;
      st.found.delete('301');
      st.user = null;
      st.types = ['o5', 'o17'];
      window.__ghSendServerEvent({ type: 'ROUTE_UPDATED', active: false });
      await waitUntil(
        () => !document.getElementById('gh-route-bar'),
        { label: 'AppSample route bar cleared in smart_mark cleanup' }
      );

      return {
        ok: fbGuestRoute?.status === 'local_only' && fbGuestRoute?.reason === 'not_logged_in' &&
          guestRouteSyncSkipped && markedOk &&
          fbSilentRoute?.status === 'local_only' && fbSilentRoute?.reason === 'web_sync_skipped' &&
          fbSilentNormal?.status === 'error',
        fbGuestRoute,
        guestRouteSyncSkipped,
        fbSignedOk,
        markedOk,
        fbSilentRoute,
        fbSilentNormal
      };
    })()`);
    record('appsample_route_smart_mark_and_filter_off', asRouteMarkRes.ok, JSON.stringify(asRouteMarkRes));

    // (h5) AppSample DIAGNOSTIC_CAPTURED modal: renders, tag appends, Save & Zip, Save Note
    const asDiagRes = await page.eval(`(async () => {
      const saveReqsBefore = window.__ghRequests.filter((r) => r.path === '/save_diagnostic_note').length;
      const openReqsBefore = window.__ghRequests.filter((r) => r.path === '/open_diagnostics').length;

      window.__ghSendServerEvent({
        type: 'DIAGNOSTIC_CAPTURED',
        folder_name: 'diag_as_001',
        zip_name: 'diag_as_001.zip',
        has_world_coords: true,
        summary: { app_version: '5.7.0', os_label: 'Windows 11' }
      });
      await waitUntil(
        () => document.getElementById('gh-diag-note-modal')?.getAttribute('data-folder') === 'diag_as_001',
        { label: 'AppSample diagnostic modal diag_as_001' }
      );

      const modal = document.getElementById('gh-diag-note-modal');
      const modalOk = Boolean(modal && modal.getAttribute('data-folder') === 'diag_as_001' && document.getElementById('gh-note-title')?.textContent.includes('Diagnostic Capture Saved'));
      const firstTag = document.querySelector('#gh-note-tags button');
      if (firstTag) firstTag.click();
      const input = document.getElementById('gh-diag-note-input');
      if (input) input.value += 'extra test note';
      const tagOk = Boolean(input && input.value.includes('[Wrong Position]') && input.value.includes('extra test note'));

      document.getElementById('gh-note-save')?.click();
      await waitUntil(
        () => window.__ghRequests.filter((r) => r.path === '/save_diagnostic_note').length > saveReqsBefore && window.__ghRequests.filter((r) => r.path === '/open_diagnostics').length > openReqsBefore,
        { label: 'AppSample /save_diagnostic_note and /open_diagnostics after Save & Zip' }
      );
      const zipSaveReq = window.__ghRequests.slice(saveReqsBefore).find((r) => r.path === '/save_diagnostic_note');
      const zipOpenReq = window.__ghRequests.slice(openReqsBefore).find((r) => r.path === '/open_diagnostics');
      const zipFlowOk = Boolean(
        zipSaveReq?.body?.create_zip === true &&
        zipSaveReq?.body?.folder_name === 'diag_as_001' &&
        zipOpenReq?.body?.ensure_zip === true
      );

      const saveBeforeOnly = window.__ghRequests.filter((r) => r.path === '/save_diagnostic_note').length;
      document.getElementById('gh-note-save-only')?.click();
      await waitUntil(
        () => window.__ghRequests.filter((r) => r.path === '/save_diagnostic_note').length > saveBeforeOnly && !document.getElementById('gh-diag-note-modal'),
        { label: 'AppSample /save_diagnostic_note and modal close after Save Note' }
      );
      const saveReqsAfter = window.__ghRequests.filter((r) => r.path === '/save_diagnostic_note');
      const noteOnlyReq = saveReqsAfter[saveReqsAfter.length - 1];
      const saveOnlyOk = Boolean(
        noteOnlyReq?.body?.create_zip === false &&
        String(noteOnlyReq?.body?.note || '').includes('[Wrong Position]') &&
        !document.getElementById('gh-diag-note-modal')
      );

      return { ok: modalOk && tagOk && zipFlowOk && saveOnlyOk, modalOk, tagOk, zipFlowOk, saveOnlyOk };
    })()`);
    record('appsample_diagnostic_captured_modal', asDiagRes.ok, JSON.stringify(asDiagRes));

    // (h6) AppSample LANGUAGE_UPDATED: live VI <-> EN re-render across all overlays
    const asLangRes = await page.eval(`(async () => {
      const h = window.__ghFixtureHandles;
      const CT = window.GHCoordTransform;
      const tf = CT.getTransform('appsample', 2);
      const canon = CT.leafletToCanonical(tf, 0.24676, 0.43245);

      // Show recenter btn (via unpinning LAN_FOCUS_PIN on surface pin 301), target lock pill, popup navigate btn, route bar, and diagnostic modal + toast
      window.__ghSendServerEvent({
        type: 'TARGET_LOCK_UPDATED',
        locked_target: { id: 'appsample:302', name: 'Anemoculus 302', map_id: 2, lat: canon.lat, lng: canon.lng }
      });
      window.__ghSendServerEvent({
        type: 'LAN_FOCUS_PIN',
        pin_id: 'appsample:301',
        map_id: 2,
        lat: canon.lat,
        lng: canon.lng,
        target_provider: 'appsample',
        owner_tab_id: window.__GH_BRIDGE__.tabId
      });
      window.__ghSendServerEvent({
        type: 'ROUTE_UPDATED',
        active: true,
        title: 'Lang Route',
        map_id: 2,
        active_section: 0,
        section_count: 1,
        section_done: 0,
        section_total: 1,
        active_edges: [],
        active_stops: [{ id: 'appsample:301', kind: 'collectible', lat: canon.lat, lng: canon.lng, collected: false }]
      });
      window.__ghSendServerEvent({
        type: 'DIAGNOSTIC_CAPTURED',
        folder_name: 'diag_lang_as',
        zip_name: 'diag_lang_as.zip',
        has_world_coords: true
      });
      await waitUntil(
        () => Boolean(document.getElementById('gh-recenter-btn') && document.querySelector('#gh-target-lock-pill button') && document.getElementById('gh-popup-navigate-btn') && document.getElementById('gh-route-bar') && document.getElementById('gh-diag-note-modal') && document.getElementById('gh-mini-toast')),
        { label: 'AppSample all overlays visible before language switch' }
      );

      // Switch EN -> VI
      window.__ghSendServerEvent({ type: 'LANGUAGE_UPDATED', language: 'vi' });
      await waitUntil(
        () => window.__GH_BRIDGE__.getLanguage() === 'vi',
        { label: 'AppSample language switched to vi' }
      );
      const viSnap = {
        lang: window.__GH_BRIDGE__.getLanguage(),
        recenter: document.getElementById('gh-recenter-btn')?.textContent || '',
        lockCancel: document.querySelector('#gh-target-lock-pill button')?.textContent || '',
        navBtn: document.getElementById('gh-popup-navigate-btn')?.textContent || '',
        routeBar: document.getElementById('gh-route-bar')?.textContent || '',
        modalTitle: document.getElementById('gh-note-title')?.textContent || '',
        modalSaveOnly: document.getElementById('gh-note-save-only')?.textContent || '',
        modalTag: document.querySelector('#gh-note-tags button')?.textContent || '',
        toast: document.getElementById('gh-mini-toast')?.textContent || ''
      };
      const viOk = (
        viSnap.lang === 'vi' &&
        viSnap.recenter.includes('Bám lại vị trí') &&
        viSnap.lockCancel === 'Hủy' &&
        viSnap.navBtn.includes('Dẫn đường') &&
        viSnap.routeBar.includes('Xem tuyến') &&
        viSnap.modalTitle.includes('Chụp Chẩn Đoán Thành Công') &&
        viSnap.modalSaveOnly === 'Lưu ghi chú' &&
        viSnap.modalTag === '[Sai vị trí]' &&
        viSnap.toast.includes('Đã chụp chẩn đoán')
      );

      // Switch VI -> EN
      window.__ghSendServerEvent({ type: 'LANGUAGE_UPDATED', language: 'en' });
      await waitUntil(
        () => window.__GH_BRIDGE__.getLanguage() === 'en',
        { label: 'AppSample language switched to en' }
      );
      const enSnap = {
        lang: window.__GH_BRIDGE__.getLanguage(),
        recenter: document.getElementById('gh-recenter-btn')?.textContent || '',
        lockCancel: document.querySelector('#gh-target-lock-pill button')?.textContent || '',
        navBtn: document.getElementById('gh-popup-navigate-btn')?.textContent || '',
        routeBar: document.getElementById('gh-route-bar')?.textContent || '',
        modalTitle: document.getElementById('gh-note-title')?.textContent || '',
        modalSaveOnly: document.getElementById('gh-note-save-only')?.textContent || '',
        modalTag: document.querySelector('#gh-note-tags button')?.textContent || '',
        toast: document.getElementById('gh-mini-toast')?.textContent || ''
      };
      const enOk = (
        enSnap.lang === 'en' &&
        enSnap.recenter.includes('Re-center') &&
        enSnap.lockCancel === 'Cancel' &&
        enSnap.navBtn.includes('Navigate') &&
        enSnap.routeBar.includes('View Route') &&
        enSnap.modalTitle.includes('Diagnostic Capture Saved') &&
        enSnap.modalSaveOnly === 'Save Note' &&
        enSnap.modalTag === '[Wrong Position]' &&
        enSnap.toast.includes('Diagnostic captured')
      );

      // Cleanup
      document.getElementById('gh-note-skip')?.click();
      window.__ghSendServerEvent({ type: 'ROUTE_UPDATED', active: false });
      window.__ghSendServerEvent({ type: 'TARGET_LOCK_UPDATED', locked_target: null });
      h.renderInfoWindow(null);
      window.__GH_BRIDGE__.recenter();
      await waitUntil(
        () => !document.getElementById('gh-diag-note-modal') && !document.getElementById('gh-route-bar') && !document.getElementById('gh-target-lock-pill')?.classList.contains('is-visible') && !document.getElementById('gh-popup-navigate-btn'),
        { label: 'AppSample language test overlay cleanup' }
      );

      return { ok: viOk && enOk, viOk, enOk, viSnap, enSnap };
    })()`);
    record('appsample_language_updated', asLangRes.ok, JSON.stringify({ viOk: asLangRes.viOk, enOk: asLangRes.enOk }));

    // (h7) AppSample native built-in farming route bridge: multi-section split, guide & marked sync, Stop suppression, and [Hide] clear
    const asNativeRouteRes = await page.eval(`(async () => {
      const h = window.__ghFixtureHandles;
      const st0 = h.store.getState();
      const catalogMarkers = h.catalog.allMarkers;
      const startTp = catalogMarkers.find((m) => m.type === 'o3' && Number(m.mapId) === 2);
      const cols = catalogMarkers.filter((m) => m.type !== 'o2' && m.type !== 'o3' && m.type !== 'o154' && Number(m.mapId) === 2).slice(0, 3);
      if (!startTp || cols.length < 2) {
        return { ok: false, reason: 'insufficient fixture markers for route test' };
      }

      const routeRec = {
        id: 100000076,
        mapId: 2,
        type: 'route',
        title: 'Aberrant Chimeric Monsters farming route',
        body: 'Test route note',
        ownerName: 'D.L.',
        position: { x: startTp.position.x, y: startTp.position.y },
        props: {
          points: [
            { x: cols[0].position.x, y: cols[0].position.y, markerId: String(cols[0].id), markerType: String(cols[0].type) },
            { x: (cols[0].position.x + cols[1].position.x) * 0.5, y: (cols[0].position.y + cols[1].position.y) * 0.5 },
            { x: startTp.position.x + 0.01, y: startTp.position.y + 0.01, markerId: 'tp_mid_2', markerType: 'o2' },
            { x: cols[1].position.x, y: cols[1].position.y, markerId: String(cols[1].id), markerType: String(cols[1].type) }
          ]
        }
      };

      // Ensure a stale Navigate button from a collectible popup is removed when switching to a route popup
      h.renderInfoWindow(String(cols[0].id));
      await waitUntil(
        () => Boolean(document.getElementById('gh-popup-navigate-btn')),
        { label: 'AppSample collectible popup navigate button' }
      );
      const hadCollectibleNavBtn = Boolean(document.getElementById('gh-popup-navigate-btn'));

      const reqStart = window.__ghRequests.length;
      h.store.setState({ community: [routeRec], shownRouteId: '100000076' });
      await waitUntil(
        () => window.__ghRequests.slice(reqStart).some((r) => r.path === '/route' && r.body && r.body.action === 'load') && Boolean(document.getElementById('gh-route-bar')?.textContent.includes('Aberrant Chimeric Monsters')),
        { label: 'AppSample native route /route load and route bar' }
      );

      const afterShowReqs = window.__ghRequests.slice(reqStart);
      const loadReq = afterShowReqs.find((r) => r.path === '/route' && r.body && r.body.action === 'load');
      const doc = loadReq && loadReq.body && loadReq.body.document;
      const bar = document.getElementById('gh-route-bar');
      const loadOk = Boolean(
        doc &&
        doc.format === 'genshin-helper-route' &&
        doc.source && doc.source.provider === 'appsample' &&
        doc.source.path_id === '100000076' &&
        Array.isArray(doc.sections) && doc.sections.length === 2 &&
        doc.sections[0].color === '#fde047' &&
        doc.sections[1].color === '#fb923c' &&
        doc.sections[0].stops[0].kind === 'teleport' &&
        doc.sections[0].stops[0].id === 'appsample:' + startTp.id &&
        doc.sections[0].stops[1].kind === 'collectible' &&
        doc.sections[0].stops[1].id === 'appsample:' + cols[0].id &&
        doc.sections[0].stops[2].kind === 'waypoint' &&
        doc.sections[1].stops[0].kind === 'teleport' &&
        doc.sections[1].stops[0].id === 'appsample:tp_mid_2' &&
        doc.sections[1].stops[1].kind === 'collectible' &&
        bar && bar.textContent.includes('Aberrant Chimeric Monsters') &&
        document.body.classList.contains('gh-appsample-native-route') &&
        !document.getElementById('gh-tsp-route-svg') &&
        window.__GH_BRIDGE__.isRouteInspecting() === true
      );

      // Route popup must never show the single-pin Navigate button, and toggling related markers preserves inspection
      h.renderInfoWindow('100000076');
      await waitUntil(
        () => !document.getElementById('gh-popup-navigate-btn'),
        { label: 'AppSample stale navigate button removed on route popup' }
      );
      const noRouteNavBtn = hadCollectibleNavBtn && !document.getElementById('gh-popup-navigate-btn');
      const prevTypes = Array.isArray(h.store.getState().types) ? h.store.getState().types : [];
      h.store.setState({ types: [...new Set([...prevTypes, String(cols[0].type)])] });
      // negative settle: verify toggling related markers preserves route inspection
      await new Promise((r) => setTimeout(r, 40));

      // Pressing M (SYNC_POSITION_ONLY) or minimap tick far from route keeps route view pinned (does not snap back to player)
      const setViewBeforeFar = window.__ghSetViewCalls.length;
      const panBeforeFar = window.__ghPanToCalls.length;
      window.__ghSendServerEvent({
        type: 'SYNC_POSITION_ONLY',
        map_id: 2,
        lat: -4500,
        lng: -4500,
        heading: 90,
        zoom_ratio_t: 0.5
      });
      // negative settle: verify far SYNC_POSITION_ONLY while inspecting route does not call setView/panTo
      await new Promise((r) => setTimeout(r, 40));
      const noSnapOnFarM = (
        window.__ghSetViewCalls.length === setViewBeforeFar &&
        window.__ghPanToCalls.length === panBeforeFar &&
        window.__GH_BRIDGE__.isRouteInspecting() === true
      );

      // Teleporting within <250u of route anchor triggers smart re-attach and resumes map pan
      const anchorStop = doc && doc.sections && doc.sections[0] && doc.sections[0].stops && doc.sections[0].stops[0];
      if (anchorStop) {
        window.__ghSendServerEvent({
          type: 'MINIMAP_POSITION',
          map_id: 2,
          lat: anchorStop.lat + 20,
          lng: anchorStop.lng + 20,
          heading: 0
        });
        await waitUntil(
          () => window.__GH_BRIDGE__.isRouteInspecting() === false && window.__ghPanToCalls.length > panBeforeFar,
          { label: 'AppSample smart re-attach on MINIMAP_POSITION near route anchor' }
        );
      }
      const reattachedOk = (
        window.__GH_BRIDGE__.isRouteInspecting() === false &&
        window.__ghPanToCalls.length > panBeforeFar
      );
      h.renderInfoWindow(null);

      // Marking first collectible in store syncs /route sync_marked with appsample:<id>
      const reqMarkStart = window.__ghRequests.length;
      const nextFound = new Set(h.store.getState().found);
      nextFound.add(String(cols[0].id));
      h.store.setState({ found: nextFound });
      await waitUntil(
        () => window.__ghRequests.slice(reqMarkStart).some((r) => r.path === '/route' && r.body && r.body.action === 'sync_marked'),
        { label: 'AppSample /route sync_marked after store found update' }
      );
      const syncMarkedReq = window.__ghRequests.slice(reqMarkStart).find((r) => r.path === '/route' && r.body && r.body.action === 'sync_marked');
      const markSyncOk = Boolean(
        syncMarkedReq &&
        Array.isArray(syncMarkedReq.body.marked_ids) &&
        syncMarkedReq.body.marked_ids.includes('appsample:' + cols[0].id)
      );

      // Clicking Stop on route bar clears desktop route AND closes AppSample's native route UI
      const reqStopStart = window.__ghRequests.length;
      const applyBeforeStop = h.getApplyRoutesCalls();
      bar?.querySelector('.is-stop')?.click();
      await waitUntil(
        () => window.__ghRequests.slice(reqStopStart).some((r) => r.path === '/route' && r.body && r.body.action === 'clear') && !document.getElementById('gh-route-bar') && h.store.getState().shownRouteId === null,
        { label: 'AppSample route Stop button /route clear and native route close' }
      );
      const stopClearReq = window.__ghRequests.slice(reqStopStart).find((r) => r.path === '/route' && r.body && r.body.action === 'clear');
      await window.__GH_BRIDGE__.syncNativeRoute?.();
      const reloadedAfterStop = window.__ghRequests.slice(reqStopStart).some((r) => r.path === '/route' && r.body && r.body.action === 'load');
      const stopOk = Boolean(
        stopClearReq &&
        !reloadedAfterStop &&
        !document.getElementById('gh-route-bar') &&
        h.store.getState().shownRouteId === null &&
        h.getApplyRoutesCalls() > applyBeforeStop &&
        !document.body.classList.contains('gh-appsample-native-route')
      );

      // Re-selecting reloads the route, and GH_CMD_ROUTE_CLEAR (Popup Stop) also closes the native AppSample route UI
      const reqHideStart = window.__ghRequests.length;
      h.store.setState({ shownRouteId: '100000076' });
      await waitUntil(
        () => window.__ghRequests.slice(reqHideStart).some((r) => r.path === '/route' && r.body && r.body.action === 'load') && Boolean(document.getElementById('gh-route-bar')),
        { label: 'AppSample native route re-selected /route load and bar' }
      );
      const reselectedLoad = window.__ghRequests.slice(reqHideStart).some((r) => r.path === '/route' && r.body && r.body.action === 'load');
      const applyBeforeCmdClear = h.getApplyRoutesCalls();
      window.postMessage({ __gh_ext: true, dir: 'to-page', kind: 'GH_CMD_ROUTE_CLEAR' }, window.location.origin);
      await waitUntil(
        () => h.store.getState().shownRouteId === null && h.getApplyRoutesCalls() > applyBeforeCmdClear && !document.getElementById('gh-route-bar') && !document.body.classList.contains('gh-appsample-native-route'),
        { label: 'AppSample GH_CMD_ROUTE_CLEAR closes native route and bar' }
      );
      const hideOk = Boolean(
        reselectedLoad &&
        h.store.getState().shownRouteId === null &&
        h.getApplyRoutesCalls() > applyBeforeCmdClear &&
        !document.getElementById('gh-route-bar') &&
        !document.body.classList.contains('gh-appsample-native-route')
      );

      return {
        ok: loadOk && noRouteNavBtn && noSnapOnFarM && reattachedOk && markSyncOk && stopOk && hideOk,
        loadOk,
        noRouteNavBtn,
        noSnapOnFarM,
        reattachedOk,
        markSyncOk,
        stopOk,
        hideOk
      };
    })()`);
    record('appsample_native_farming_route_sync', asNativeRouteRes.ok, JSON.stringify(asNativeRouteRes));

    // =========================================================================
    // 2. Kongying v3 Offline Fixture Suite (b, c, e, f, g)
    // =========================================================================
    await navigateAndLoad(KONGYING_URL, { waitBridge: true });

    const kyBootRes = await page.eval(`(async () => {
      const b = window.__GH_BRIDGE__;
      if (!b) return { ok: false, reason: 'missing __GH_BRIDGE__' };
      const ctx = b.getContext();
      const mapId = b.getCurrentMapId();
      await waitUntil(() => {
        const p = window.__ghRequests.map((r) => r.path);
        return p.includes('/calibrate_provider') && p.includes('/nearby_pins') && p.includes('/lan_pins');
      }, { label: 'Kongying initial /calibrate_provider, /nearby_pins, /lan_pins' });
      const reqPaths = window.__ghRequests.map((r) => r.path);
      const calReq = window.__ghRequests.find((r) => r.path === '/calibrate_provider');
      const calAnchorCount = calReq?.body?.anchors?.length || 0;
      const calSwap = calReq?.body?.swap_lat_lng;

      // SYNC_POSITION_ONLY at canonical (1000, -500) -> expected Leaflet [2863.049838, -4598.8319915] (swap_lat_lng=true)
      const setViewBefore = window.__ghSetViewCalls.length;
      window.__ghSendServerEvent({
        type: 'SYNC_POSITION_ONLY',
        map_id: 2,
        lat: -500,
        lng: 1000,
        heading: 45,
        camera_heading: 60,
        zoom_ratio_t: 0.5,
        has_world_coords: true
      });
      await waitUntil(
        () => window.__ghSetViewCalls.length > setViewBefore && Boolean(document.querySelector('#gh-player-marker-dom .gh-player-marker-wrap')),
        { label: 'Kongying SYNC_POSITION_ONLY setView and DOM player marker' }
      );
      const setView = window.__ghSetViewCalls[window.__ghSetViewCalls.length - 1] || null;
      const domMarker = document.getElementById('gh-player-marker-dom');
      const wrap = domMarker ? domMarker.querySelector('.gh-player-marker-wrap') : null;
      const cssDir = wrap ? wrap.style.getPropertyValue('--gh-dir').trim() : null;
      const cssRot = wrap ? wrap.style.getPropertyValue('--gh-rot').trim() : null;

      // LIVE_POSITION panTo
      const panToBefore = window.__ghPanToCalls.length;
      window.__ghSendServerEvent({
        type: 'LIVE_POSITION',
        map_id: 2,
        lat: -490,
        lng: 1010,
        heading: 120,
        camera_heading: 150
      });
      await waitUntil(
        () => window.__ghPanToCalls.length > panToBefore,
        { label: 'Kongying LIVE_POSITION panTo' }
      );
      const panTo = window.__ghPanToCalls[window.__ghPanToCalls.length - 1] || null;
      const cssDirLive = wrap ? wrap.style.getPropertyValue('--gh-dir').trim() : null;
      const cssRotLive = wrap ? wrap.style.getPropertyValue('--gh-rot').trim() : null;
      const setViewCoordsOk = Boolean(setView && Math.abs(setView.lat - 2863.049838) < 1e-4 && Math.abs(setView.lng - (-4598.8319915)) < 1e-4);

      return {
        ok: b.providerId === 'kongying' && Boolean(ctx) && mapId === 2 &&
            calAnchorCount === 6 && calSwap === true &&
            reqPaths.includes('/nearby_pins') && reqPaths.includes('/lan_pins') &&
            setViewCoordsOk && Boolean(domMarker) && Boolean(panTo) &&
            parseFloat(cssDir) === 45 && parseFloat(cssRot) === 60 &&
            parseFloat(cssDirLive) === 120 && parseFloat(cssRotLive) === 150,
        providerId: b.providerId,
        mapId,
        calAnchorCount,
        calSwap,
        setView,
        setViewCoordsOk,
        hasDomMarker: Boolean(domMarker),
        hasPanTo: Boolean(panTo),
        cssDir,
        cssRot,
        cssDirLive,
        cssRotLive
      };
    })()`);
    record('kongying_boot_sync_and_dom_marker', kyBootRes.ok, `provider=${kyBootRes.providerId} mapId=${kyBootRes.mapId} anchors=${kyBootRes.calAnchorCount} swap=${kyBootRes.calSwap} setViewOk=${kyBootRes.setViewCoordsOk}`);

    // Kongying visible pins: namespacing, landmark exclusion, inverse coords
    const kyPinsRes = await page.eval(`(() => {
      const pins = window.__GH_BRIDGE__.queryNearbyUncollectedPins();
      const ids = pins.map((p) => p.id);
      const allNamespaced = pins.length === 6 && pins.every((p) => p.id.startsWith('kongying:'));
      const noLandmarks = !ids.includes('kongying:6278') && !ids.includes('kongying:6283');
      const p1288 = pins.find((p) => p.id === 'kongying:1288');
      const tf = window.GHCoordTransform.getTransform('kongying', 2);
      const exp = window.GHCoordTransform.leafletToCanonical(tf, 1319.8804911037, -3606.7583012494);
      const invMatch = Boolean(p1288 && Math.abs(p1288.lat - exp.lat) < 1e-6 && Math.abs(p1288.lng - exp.lng) < 1e-6);
      return { ok: allNamespaced && noLandmarks && invMatch, count: pins.length, allNamespaced, noLandmarks, invMatch };
    })()`);
    record('kongying_pin_namespacing_and_inverse_coords', kyPinsRes.ok, JSON.stringify(kyPinsRes));

    // Kongying /lan_pins canonical 10-element tuple schema
    const kyLanSchemaRes = await page.eval(`(() => {
      const lanReqs = window.__ghRequests.filter((r) => r.path === '/lan_pins');
      const last = lanReqs[lanReqs.length - 1] && lanReqs[lanReqs.length - 1].body;
      const rows = (last && Array.isArray(last.pins)) ? last.pins : [];
      const row1288 = rows.find((r) => r[0] === 'kongying:1288');
      const ok = Boolean(
        last &&
        last.provider_id === 'kongying' &&
        last.map_id === 2 &&
        rows.length === 6 &&
        rows.every((r) =>
          Array.isArray(r) &&
          r.length === 11 &&
          typeof r[0] === 'string' && r[0].startsWith('kongying:') &&
          typeof r[1] === 'number' && typeof r[2] === 'number' &&
          typeof r[3] === 'number' &&
          (r[4] === null || typeof r[4] === 'string') &&
          (r[5] === 0 || r[5] === 1) &&
          typeof r[6] === 'number' && typeof last.names[r[6]] === 'string' && last.names[r[6]].length > 0 &&
          (r[7] === 0 || r[7] === 1) &&
          typeof r[8] === 'number' && typeof r[9] === 'number' &&
          typeof r[10] === 'number' &&
          Array.isArray(last.icon_urls)
        ) &&
        row1288 && row1288[4] === null && row1288[7] === 0 && row1288[8] === 0
      );
      return { ok, count: rows.length, row1288 };
    })()`);
    record('kongying_lan_pins_schema', kyLanSchemaRes.ok, JSON.stringify(kyLanSchemaRes));

    // Kongying target lock clearing + routing isolation + mark/unmark in localStorage
    const kyMarkAndLockRes = await page.eval(`(async () => {
      // Target lock clearing
      window.__ghSendServerEvent({
        type: 'TARGET_LOCK_UPDATED',
        locked_target: { id: 'kongying:1288', name: 'Chest', map_id: 2, lat: 243, lng: -155 }
      });
      await waitUntil(
        () => Boolean(document.getElementById('gh-target-lock-pill')?.classList.contains('is-visible')),
        { label: 'Kongying lock pill visible for kongying:1288' }
      );
      const pill = document.getElementById('gh-target-lock-pill');
      const lockedOwn = Boolean(pill && pill.classList.contains('is-visible'));
      window.__ghSendServerEvent({
        type: 'TARGET_LOCK_UPDATED',
        locked_target: { id: 'appsample:301', name: 'Foreign', map_id: 2, lat: 0, lng: 0 }
      });
      await waitUntil(
        () => Boolean(pill && !pill.classList.contains('is-visible')),
        { label: 'Kongying lock pill cleared on appsample:301' }
      );
      const clearedForeign = Boolean(pill && !pill.classList.contains('is-visible'));

      // Ignored foreign/mismatched events
      const beforeFb = window.__ghRequests.filter((r) => r.path === '/action_feedback').length;
      window.__ghSendServerEvent({ type: 'NAV_MARK_PIN', pin_id: '99999', action: 'mark', _seq: 20 });
      window.__ghSendServerEvent({ type: 'NAV_MARK_PIN', pin_id: 'appsample:301', action: 'mark', _seq: 21 });
      window.__ghSendServerEvent({ type: 'NAV_MARK_PIN', pin_id: 'kongying:1288', action: 'mark', target_provider: 'appsample', _seq: 22 });
      window.__ghSendServerEvent({ type: 'NAV_MARK_PIN', pin_id: 'kongying:1288', action: 'mark', owner_tab_id: 'wrong_tab', _seq: 23 });
      window.__ghSendServerEvent({ type: 'GH_CMD_EXPORT_PINS', _seq: 24 });
      // negative settle: verify foreign/mismatched NAV_MARK_PIN and GH_CMD_EXPORT_PINS emit zero /action_feedback and leave marked_layers null
      await new Promise((r) => setTimeout(r, 80));
      const ignoredOk = window.__ghRequests.filter((r) => r.path === '/action_feedback').length === beforeFb &&
        localStorage.getItem('marked_layers') === null;

      // Mark kongying:1288
      window.__ghSendServerEvent({
        type: 'NAV_MARK_PIN',
        pin_id: 'kongying:1288',
        action: 'mark',
        target_provider: 'kongying',
        owner_tab_id: window.__GH_BRIDGE__.tabId,
        _seq: 25
      });
      await waitUntil(
        () => window.__ghRequests.some((r) => r.path === '/action_feedback' && r.body?.seq === 25),
        { label: 'Kongying NAV_MARK_PIN mark seq=25 feedback' }
      );
      const afterMarkRaw = localStorage.getItem('marked_layers');
      const afterMarkList = JSON.parse(afterMarkRaw || '[]').map(String);
      const fbMark = window.__ghRequests.filter((r) => r.path === '/action_feedback').slice(-1)[0] || null;

      // Unmark kongying:1288
      window.__ghSendServerEvent({
        type: 'NAV_MARK_PIN',
        pin_id: 'kongying:1288',
        action: 'unmark',
        target_provider: 'kongying',
        owner_tab_id: window.__GH_BRIDGE__.tabId,
        _seq: 26
      });
      await waitUntil(
        () => window.__ghRequests.some((r) => r.path === '/action_feedback' && r.body?.seq === 26),
        { label: 'Kongying NAV_MARK_PIN unmark seq=26 feedback' }
      );
      const afterUnmarkRaw = localStorage.getItem('marked_layers');
      const afterUnmarkList = JSON.parse(afterUnmarkRaw || '[]').map(String);
      const fbUnmark = window.__ghRequests.filter((r) => r.path === '/action_feedback').slice(-1)[0] || null;
      const refreshCount = window.__ghFixtureHandles.getRefreshCount();

      const markOk = afterMarkList.includes('1288') && fbMark?.body?.status === 'ok' && fbMark?.body?.action === 'mark';
      const unmarkOk = !afterUnmarkList.includes('1288') && fbUnmark?.body?.status === 'ok' && fbUnmark?.body?.action === 'unmark';

      // Mark & unmark route stop with filter OFF (selected_item_list empty)
      const h = window.__ghFixtureHandles;
      const prevItems = h.mainStore.selected_item_list;
      h.mainStore.selected_item_list = [];
      window.__ghSendServerEvent({
        type: 'NAV_MARK_PIN',
        pin_id: 'kongying:1288',
        action: 'mark',
        is_route_stop: true,
        target_provider: 'kongying',
        owner_tab_id: window.__GH_BRIDGE__.tabId,
        _seq: 27
      });
      await waitUntil(
        () => window.__ghRequests.some((r) => r.path === '/action_feedback' && r.body?.seq === 27),
        { label: 'Kongying filter-off route NAV_MARK_PIN mark seq=27 feedback' }
      );
      const filterOffMarkOk = JSON.parse(localStorage.getItem('marked_layers') || '[]').map(String).includes('1288') &&
        window.__ghRequests.filter((r) => r.path === '/action_feedback').slice(-1)[0]?.body?.status === 'ok';
      window.__ghSendServerEvent({
        type: 'NAV_MARK_PIN',
        pin_id: 'kongying:1288',
        action: 'unmark',
        is_route_stop: true,
        target_provider: 'kongying',
        owner_tab_id: window.__GH_BRIDGE__.tabId,
        _seq: 28
      });
      await waitUntil(
        () => window.__ghRequests.some((r) => r.path === '/action_feedback' && r.body?.seq === 28),
        { label: 'Kongying filter-off route NAV_MARK_PIN unmark seq=28 feedback' }
      );
      const filterOffUnmarkOk = !JSON.parse(localStorage.getItem('marked_layers') || '[]').map(String).includes('1288') &&
        window.__ghRequests.filter((r) => r.path === '/action_feedback').slice(-1)[0]?.body?.status === 'ok';
      h.mainStore.selected_item_list = prevItems;
      const refreshCountAfter = h.getRefreshCount();

      return {
        ok: lockedOwn && clearedForeign && ignoredOk && markOk && unmarkOk && filterOffMarkOk && filterOffUnmarkOk && refreshCountAfter >= 4,
        lockedOwn, clearedForeign, ignoredOk, markOk, unmarkOk, filterOffMarkOk, filterOffUnmarkOk, refreshCount: refreshCountAfter,
        afterMarkList, afterUnmarkList
      };
    })()`);
    record('kongying_target_lock_isolation_and_mark_unmark', kyMarkAndLockRes.ok, `locked=${kyMarkAndLockRes.lockedOwn} cleared=${kyMarkAndLockRes.clearedForeign} ignored=${kyMarkAndLockRes.ignoredOk} mark=${kyMarkAndLockRes.markOk} unmark=${kyMarkAndLockRes.unmarkOk} fOffMark=${kyMarkAndLockRes.filterOffMarkOk} fOffUnmark=${kyMarkAndLockRes.filterOffUnmarkOk} refresh=${kyMarkAndLockRes.refreshCount}`);

    // (k0b) Kongying 4-corner target reticle overlay (bundled-Leaflet DOM fallback + move reposition)
    const kyReticleRes = await page.eval(`(async () => {
      const h = window.__ghFixtureHandles;
      const CT = window.GHCoordTransform;
      const tf = CT.getTransform('kongying', 2);
      const canon = CT.leafletToCanonical(tf, 1319.8804911037, -3606.7583012494);

      window.__ghSendServerEvent({
        type: 'NAV_TARGET_UPDATED',
        target_provider: 'kongying',
        target: { id: 'kongying:1288', name: 'Chest', map_id: 2, lat: canon.lat, lng: canon.lng, mode: 'auto', is_locked: false, is_route_stop: false }
      });
      await waitUntil(
        () => Boolean(document.querySelector('#gh-target-reticle-dom .gh-target-reticle-wrap.is-auto')),
        { label: 'Kongying auto target reticle DOM element' }
      );
      const pane = h.map.getPane('ghTargetPane');
      const domEl = document.getElementById('gh-target-reticle-dom');
      const wrap = domEl ? domEl.querySelector('.gh-target-reticle-wrap') : null;
      const tfBefore = domEl ? domEl.style.transform : '';
      const autoOk = Boolean(
        pane &&
        pane.style.zIndex === '680' &&
        pane.style.pointerEvents === 'none' &&
        domEl && domEl.parentNode === pane &&
        wrap &&
        wrap.classList.contains('is-auto') &&
        wrap.getAttribute('data-target-id') === 'kongying:1288' &&
        wrap.querySelectorAll('.gh-reticle-corner').length === 4
      );

      // Map pan repositions DOM reticle via 'move' listener
      h.map.panTo([1321.0, -3604.0], { animate: false });
      h.map.emit('move');
      await waitUntil(
        () => Boolean(domEl && domEl.style.transform && domEl.style.transform !== tfBefore),
        { label: 'Kongying DOM target reticle repositioned on map move' }
      );
      const tfAfter = domEl ? domEl.style.transform : '';
      const movedOk = Boolean(tfBefore && tfAfter && tfBefore !== tfAfter);

      // Locked & route states
      window.__ghSendServerEvent({
        type: 'TARGET_LOCK_UPDATED',
        locked_target: { id: 'kongying:1288', name: 'Chest', map_id: 2, lat: canon.lat, lng: canon.lng }
      });
      await waitUntil(
        () => Boolean(document.querySelector('#gh-target-reticle-dom .gh-target-reticle-wrap.is-locked')),
        { label: 'Kongying locked target reticle' }
      );
      const wrapLock = document.querySelector('#gh-target-reticle-dom .gh-target-reticle-wrap');
      const lockOk = Boolean(wrapLock && wrapLock.classList.contains('is-locked'));

      window.__ghSendServerEvent({ type: 'TARGET_LOCK_UPDATED', locked_target: null });
      window.__ghSendServerEvent({
        type: 'NAV_TARGET_UPDATED',
        target_provider: 'kongying',
        target: { id: 'kongying:1288', name: 'Route Stop', map_id: 2, lat: canon.lat, lng: canon.lng, mode: 'route', is_locked: false, is_route_stop: true, accent: '#38bdf8' }
      });
      await waitUntil(
        () => Boolean(document.querySelector('#gh-target-reticle-dom .gh-target-reticle-wrap.is-route')),
        { label: 'Kongying route target reticle' }
      );
      const wrapRoute = document.querySelector('#gh-target-reticle-dom .gh-target-reticle-wrap');
      const routeOk = Boolean(
        wrapRoute &&
        wrapRoute.classList.contains('is-route') &&
        wrapRoute.style.getPropertyValue('--gh-reticle-accent').trim() === '#38bdf8'
      );

      // Foreign clear + null clear
      window.__ghSendServerEvent({
        type: 'NAV_TARGET_UPDATED',
        target_provider: 'appsample',
        target: { id: 'appsample:301', name: 'Foreign', map_id: 2, lat: 0, lng: 0, mode: 'auto' }
      });
      await waitUntil(
        () => !document.getElementById('gh-target-reticle-dom') && window.__GH_BRIDGE__.getActiveTarget() === null,
        { label: 'Kongying target reticle cleared on foreign appsample target' }
      );
      const clearedForeign = Boolean(!document.getElementById('gh-target-reticle-dom') && window.__GH_BRIDGE__.getActiveTarget() === null);

      return {
        ok: autoOk && movedOk && lockOk && routeOk && clearedForeign,
        autoOk, movedOk, lockOk, routeOk, clearedForeign
      };
    })()`);
    record('kongying_target_reticle_overlay', kyReticleRes.ok, JSON.stringify(kyReticleRes));

    // (k1) Kongying LAN_FOCUS_PIN & LAN_SET_FLOOR
    const kyFocusFloorRes = await page.eval(`(async () => {
      const h = window.__ghFixtureHandles;
      const CT = window.GHCoordTransform;
      const tf = CT.getTransform('kongying', 2);
      const canon = CT.leafletToCanonical(tf, 1319.8804911037, -3606.7583012494);
      const baseViews = window.__ghSetViewCalls.length;

      // Foreign/mismatched ignored
      window.__ghSendServerEvent({ type: 'LAN_FOCUS_PIN', pin_id: 'appsample:301', map_id: 2, lat: canon.lat, lng: canon.lng });
      window.__ghSendServerEvent({ type: 'LAN_FOCUS_PIN', pin_id: 'kongying:1288', map_id: 2, lat: canon.lat, lng: canon.lng, target_provider: 'appsample' });
      // negative settle: verify foreign/mismatched LAN_FOCUS_PIN does not call setView or open popup (focusPin delay is 25ms)
      await new Promise((r) => setTimeout(r, 80));
      const ignoredOk = window.__ghSetViewCalls.length === baseViews && !h.vm.popup_window_show;

      // Valid LAN_FOCUS_PIN for kongying:1288 -> swapped Leaflet setView + popup opened
      window.__ghSendServerEvent({
        type: 'LAN_FOCUS_PIN',
        pin_id: 'kongying:1288',
        map_id: 2,
        lat: canon.lat,
        lng: canon.lng,
        target_provider: 'kongying',
        owner_tab_id: window.__GH_BRIDGE__.tabId
      });
      await waitUntil(
        () => window.__ghSetViewCalls.length > baseViews && h.vm.popup_window_show && document.getElementById('popup_window')?.getAttribute('data-marker-id') === '1288',
        { label: 'Kongying LAN_FOCUS_PIN setView and popup_window 1288' }
      );
      const lastView = window.__ghSetViewCalls[window.__ghSetViewCalls.length - 1];
      const expLl = CT.canonicalToLeaflet(tf, canon.lat, canon.lng);
      const viewOk = Boolean(lastView && Math.abs(lastView.lat - expLl[0]) < 1e-3 && Math.abs(lastView.lng - expLl[1]) < 1e-3);
      const pop = document.getElementById('popup_window');
      const popupOk = Boolean(h.vm.popup_window_show && pop && pop.getAttribute('data-marker-id') === '1288');

      // LAN_SET_FLOOR: documented no-op when underground_show=false; binary toggle when underground_show=true
      h.setUndergroundShow(false);
      window.__ghSendServerEvent({ type: 'LAN_SET_FLOOR', floor_id: '10', target_provider: 'kongying', owner_tab_id: window.__GH_BRIDGE__.tabId });
      // negative settle: verify LAN_SET_FLOOR is a no-op when underground_show is false
      await new Promise((r) => setTimeout(r, 40));
      const noopWhenHidden = h.vm.underground_opacity === false;

      h.setUndergroundShow(true);
      window.__ghSendServerEvent({ type: 'LAN_SET_FLOOR', floor_id: '10', target_provider: 'kongying', owner_tab_id: window.__GH_BRIDGE__.tabId });
      await waitUntil(
        () => h.vm.underground_opacity === true,
        { label: 'Kongying LAN_SET_FLOOR enables underground_opacity' }
      );
      const ugOn = h.vm.underground_opacity === true;

      window.__ghSendServerEvent({ type: 'LAN_SET_FLOOR', floor_id: '0', target_provider: 'kongying', owner_tab_id: window.__GH_BRIDGE__.tabId });
      await waitUntil(
        () => h.vm.underground_opacity === false,
        { label: 'Kongying LAN_SET_FLOOR resets underground_opacity to surface' }
      );
      const surfBack = h.vm.underground_opacity === false;

      return {
        ok: ignoredOk && viewOk && popupOk && noopWhenHidden && ugOn && surfBack,
        ignoredOk, viewOk, popupOk, noopWhenHidden, ugOn, surfBack
      };
    })()`);
    record('kongying_lan_focus_pin_and_set_floor', kyFocusFloorRes.ok, JSON.stringify(kyFocusFloorRes));

    // (k2) Kongying ROUTE_UPDATED (swapped axes + area switch), GH_CMD_ROUTE_*, LANGUAGE_UPDATED, DIAGNOSTIC_CAPTURED
    const kyParityRes = await page.eval(`(async () => {
      const h = window.__ghFixtureHandles;
      const CT = window.GHCoordTransform;
      const tf = CT.getTransform('kongying', 2);
      const exp0 = CT.canonicalToLeaflet(tf, -500, 1000);
      const exp1 = CT.canonicalToLeaflet(tf, -450, 1050);

      // ROUTE_UPDATED on Kongying map 2
      window.__ghSendServerEvent({
        type: 'ROUTE_UPDATED',
        active: true,
        title: 'KY Route',
        map_id: 2,
        active_section: 0,
        section_count: 2,
        section_done: 0,
        section_total: 2,
        active_edges: [[0, 1]],
        active_stops: [
          { id: 'kongying:1288', kind: 'collectible', lat: -500, lng: 1000, collected: false },
          { id: 'kongying:1193', kind: 'collectible', lat: -450, lng: 1050, collected: false }
        ]
      });
      await waitUntil(
        () => Boolean(document.getElementById('gh-route-bar') && document.querySelector('#gh-tsp-route-svg .gh-route-leg')),
        { label: 'Kongying ROUTE_UPDATED route bar and SVG' }
      );
      const leg = document.querySelector('#gh-tsp-route-svg .gh-route-leg');
      const fromParts = leg ? leg.getAttribute('data-leaflet-from').split(',').map(Number) : [];
      const toParts = leg ? leg.getAttribute('data-leaflet-to').split(',').map(Number) : [];
      const routeSwapOk = Boolean(
        document.getElementById('gh-route-bar')?.textContent.includes('KY Route') &&
        leg &&
        Math.abs(fromParts[0] - exp0[0]) < 1e-3 && Math.abs(fromParts[1] - exp0[1]) < 1e-3 &&
        Math.abs(toParts[0] - exp1[0]) < 1e-3 && Math.abs(toParts[1] - exp1[1]) < 1e-3
      );

      // Area switch to Chasm UG (map 9) clears SVG; switching back to Mondstadt (map 2) redraws
      h.setAreaCode('A:LY:CENGYAN_UG');
      window.__GH_BRIDGE__.syncRouteOverlay();
      await waitUntil(
        () => !document.getElementById('gh-tsp-route-svg'),
        { label: 'Kongying route SVG cleared on Chasm UG area switch' }
      );
      const clearedOnAreaSwitch = !document.getElementById('gh-tsp-route-svg');
      h.setAreaCode('A:MD:MENGDE');
      window.__GH_BRIDGE__.syncRouteOverlay();
      await waitUntil(
        () => Boolean(document.querySelector('#gh-tsp-route-svg .gh-route-leg')),
        { label: 'Kongying route SVG redrawn on Mondstadt area return' }
      );
      const redrawnOnAreaReturn = Boolean(document.querySelector('#gh-tsp-route-svg .gh-route-leg'));

      // LANGUAGE_UPDATED VI <-> EN while route bar, lock pill & recenter btn are visible
      window.__ghSendServerEvent({ type: 'TARGET_LOCK_UPDATED', locked_target: { id: 'kongying:1288', name: 'Chest', map_id: 2, lat: -500, lng: 1000 } });
      window.__ghSendServerEvent({ type: 'LANGUAGE_UPDATED', language: 'vi' });
      await waitUntil(
        () => window.__GH_BRIDGE__.getLanguage() === 'vi' && Boolean(document.querySelector('#gh-target-lock-pill button')),
        { label: 'Kongying lock pill and language switched to vi' }
      );
      const langViOk = Boolean(
        document.getElementById('gh-route-bar')?.textContent.includes('Xem tuyến') &&
        document.getElementById('gh-recenter-btn')?.textContent.includes('Bám lại vị trí') &&
        document.querySelector('#gh-target-lock-pill button')?.textContent === 'Hủy'
      );
      window.__ghSendServerEvent({ type: 'LANGUAGE_UPDATED', language: 'en' });
      await waitUntil(
        () => window.__GH_BRIDGE__.getLanguage() === 'en',
        { label: 'Kongying language switched to en' }
      );
      const langEnOk = Boolean(
        document.getElementById('gh-route-bar')?.textContent.includes('View Route') &&
        document.getElementById('gh-recenter-btn')?.textContent.includes('Re-center') &&
        document.querySelector('#gh-target-lock-pill button')?.textContent === 'Cancel'
      );

      // GH_CMD_ROUTE_EXPORT / GH_CMD_ROUTE_CLEAR / GH_CMD_ROUTE_IMPORT
      window.__ghMockRouteExportDoc = { filename: 'ky_route.ghroute.json', doc: { schema: 1, title: 'KY Route' } };
      const dlStart = window.__ghDownloads.length;
      window.__ghSendServerEvent({ type: 'GH_CMD_ROUTE_EXPORT' });
      await waitUntil(
        () => window.__ghDownloads.length > dlStart,
        { label: 'Kongying GH_CMD_ROUTE_EXPORT download' }
      );
      const exportOk = window.__ghDownloads.length > dlStart && window.__ghDownloads[window.__ghDownloads.length - 1].filename === 'ky_route.ghroute.json';

      window.__ghSendServerEvent({ type: 'GH_CMD_ROUTE_CLEAR' });
      await waitUntil(
        () => !document.getElementById('gh-route-bar') && !document.getElementById('gh-tsp-route-svg'),
        { label: 'Kongying GH_CMD_ROUTE_CLEAR' }
      );
      const clearOk = !document.getElementById('gh-route-bar') && !document.getElementById('gh-tsp-route-svg');

      window.__ghMockRouteState = {
        ok: true,
        active: true,
        title: 'KY Reimported',
        map_id: 2,
        active_section: 0,
        section_count: 1,
        section_done: 0,
        section_total: 1,
        active_edges: [],
        active_stops: [{ id: 'kongying:1288', kind: 'collectible', lat: -500, lng: 1000, collected: false }]
      };
      window.__ghSendServerEvent({ type: 'GH_CMD_ROUTE_IMPORT', fit: true });
      await waitUntil(
        () => Boolean(document.getElementById('gh-route-bar')?.textContent.includes('KY Reimported')),
        { label: 'Kongying GH_CMD_ROUTE_IMPORT route bar KY Reimported' }
      );
      const importOk = Boolean(document.getElementById('gh-route-bar')?.textContent.includes('KY Reimported'));
      window.__ghSendServerEvent({ type: 'GH_CMD_ROUTE_CLEAR' });
      await waitUntil(
        () => !document.getElementById('gh-route-bar'),
        { label: 'Kongying route bar cleared after reimport cleanup' }
      );
      window.__ghMockRouteState = { ok: true, active: false };

      // DIAGNOSTIC_CAPTURED modal + Escape close
      window.__ghSendServerEvent({ type: 'DIAGNOSTIC_CAPTURED', folder_name: 'diag_ky_001', has_world_coords: false, reason: 'Low landmarks' });
      await waitUntil(
        () => document.getElementById('gh-diag-note-modal')?.getAttribute('data-folder') === 'diag_ky_001',
        { label: 'Kongying diagnostic modal diag_ky_001' }
      );
      const diagShown = Boolean(document.getElementById('gh-diag-note-modal')?.getAttribute('data-folder') === 'diag_ky_001');
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await waitUntil(
        () => !document.getElementById('gh-diag-note-modal'),
        { label: 'Kongying diagnostic modal closed on Escape' }
      );
      const diagEscClosed = !document.getElementById('gh-diag-note-modal');

      return {
        ok: routeSwapOk && clearedOnAreaSwitch && redrawnOnAreaReturn && langViOk && langEnOk && exportOk && clearOk && importOk && diagShown && diagEscClosed,
        routeSwapOk, clearedOnAreaSwitch, redrawnOnAreaReturn, langViOk, langEnOk, exportOk, clearOk, importOk, diagShown, diagEscClosed
      };
    })()`);
    record('kongying_language_route_commands_and_diagnostic', kyParityRes.ok, JSON.stringify(kyParityRes));

    // (k3) Kongying parity with AppSample fixes: Pinia $subscribe, distinct LAN categories, route sync_marked, underground popup, >2000 cap
    const kyAdvParityRes = await page.eval(`(async () => {
      const h = window.__ghFixtureHandles;

      // 1. Distinct LAN categories when label_id === 0
      const lan0 = window.__ghRequests.filter((r) => r.path === '/lan_pins').slice(-1)[0]?.body;
      const cats0 = Array.isArray(lan0?.categories) ? lan0.categories.map((c) => c.name) : [];
      const catOk = cats0.includes('击败魔物') && cats0.includes('挖掘出现') && cats0.includes('元素方碑') && cats0.length >= 3;

      // 2. Pinia $subscribe triggers immediate /nearby_pins (filter_changed: true) on selected_item_list change
      const nbStart = window.__ghRequests.length;
      const origItems = h.mainStore.selected_item_list;
      h.setSelectedItems([{ id: 16, name: '华丽的宝箱' }]);
      await waitUntil(
        () => window.__ghRequests.slice(nbStart).some((r) => r.path === '/nearby_pins'),
        { label: 'Kongying Pinia $subscribe /nearby_pins request' }
      );
      const subNbReq = window.__ghRequests.slice(nbStart).find((r) => r.path === '/nearby_pins');
      const subscribeOk = Boolean(subNbReq && subNbReq.body && subNbReq.body.filter_changed === true);
      const nbRestoreStart = window.__ghRequests.length;
      h.setSelectedItems(origItems);
      await waitUntil(
        () => window.__ghRequests.slice(nbRestoreStart).some((r) => r.path === '/nearby_pins'),
        { label: 'Kongying /nearby_pins after restoring origItems' }
      );

      // 3. Active route sync_marked on localStorage marked_layers change + storage event
      window.__ghSendServerEvent({
        type: 'ROUTE_UPDATED',
        active: true,
        title: 'KY Sync Marked Route',
        provider: 'kongying',
        map_id: 2,
        active_section: 0,
        section_count: 1,
        section_done: 0,
        section_total: 2,
        active_edges: [[0, 1]],
        active_stops: [
          { id: 'kongying:1288', kind: 'collectible', lat: -500, lng: 1000, collected: false },
          { id: 'kongying:1193', kind: 'collectible', lat: -450, lng: 1050, collected: false }
        ]
      });
      await waitUntil(
        () => Boolean(document.getElementById('gh-route-bar')?.textContent.includes('KY Sync Marked Route')),
        { label: 'Kongying KY Sync Marked Route bar rendered' }
      );
      const rtStart = window.__ghRequests.length;
      localStorage.setItem('marked_layers', JSON.stringify([1288]));
      window.dispatchEvent(new StorageEvent('storage', { key: 'marked_layers', newValue: '[1288]' }));
      await waitUntil(
        () => window.__ghRequests.slice(rtStart).some((r) => r.path === '/route' && r.body && r.body.action === 'sync_marked'),
        { label: 'Kongying /route sync_marked after marked_layers storage event' }
      );
      const syncMarkedReq = window.__ghRequests.slice(rtStart).find((r) => r.path === '/route' && r.body && r.body.action === 'sync_marked');
      const syncMarkedOk = Boolean(
        syncMarkedReq &&
        Array.isArray(syncMarkedReq.body.marked_ids) &&
        syncMarkedReq.body.marked_ids.includes('kongying:1288') &&
        !syncMarkedReq.body.marked_ids.includes('kongying:1193')
      );
      localStorage.removeItem('marked_layers');
      window.__ghSendServerEvent({ type: 'ROUTE_UPDATED', active: false });
      await waitUntil(
        () => !document.getElementById('gh-route-bar'),
        { label: 'Kongying route bar cleared after sync_marked test' }
      );

      // 4. getOpenPopupPin reads extra.underground.is_underground (hiddenFlag === 0)
      const extraUgLayer = {
        options: {
          data: {
            id: 99551,
            markerTitle: '隐藏宝箱',
            position: '1319.88,-3606.75',
            content: '在此处挖掘',
            picture: 'https://oss.yuanshen.site/kyjg/ug.png',
            hiddenFlag: 0,
            extra: JSON.stringify({ underground: { is_underground: true } })
          },
          icon: { options: { teleport: false } }
        },
        getLatLng: () => ({ lat: 1319.88, lng: -3606.75 })
      };
      h.bxLayers.push(extraUgLayer);
      h.openPopupForMarker('99551');
      await waitUntil(
        () => document.getElementById('gh-popup-navigate-btn')?._ghPin?.id === 'kongying:99551',
        { label: 'Kongying popup navigate button for underground pin 99551' }
      );
      const navBtn = document.getElementById('gh-popup-navigate-btn');
      const ugPopupPin = navBtn && navBtn._ghPin ? navBtn._ghPin : null;
      const ugPopupOk = Boolean(
        ugPopupPin &&
        ugPopupPin.id === 'kongying:99551' &&
        ugPopupPin.is_underground === true &&
        ugPopupPin.floor_name === 'B1'
      );
      if (h.vm.popup_window_show) {
        h.vm.popup_window_show = false;
        const pop = document.getElementById('popup_window');
        if (pop) pop.style.display = 'none';
      }
      h.bxLayers.pop();

      // 5. Kongying >2000 pins prioritize nearby unmarked pins over distant marked pins
      const savedBx = h.bxLayers.splice(0, h.bxLayers.length);
      let capOk = false;
      try {
        const CT = window.GHCoordTransform;
        const tf = CT.getTransform('kongying', 2);
        const llNear = CT.canonicalToLeaflet(tf, -490, 1010);
        const llFar = CT.canonicalToLeaflet(tf, -2500, -1500);
        for (let i = 0; i < 2100; i++) {
          h.bxLayers.push({
            options: {
              data: { id: 700000 + i, markerTitle: 'Far Chest', position: llFar[0] + ',' + llFar[1], hiddenFlag: 0 },
              icon: { options: {} }
            },
            getLatLng: () => ({ lat: llFar[0] + (i % 20) * 0.01, lng: llFar[1] + Math.floor(i / 20) * 0.01 })
          });
        }
        h.bxLayers.push({
          options: {
            data: { id: 799999, markerTitle: 'Near Chest', position: llNear[0] + ',' + llNear[1], hiddenFlag: 0 },
            icon: { options: {} }
          },
          getLatLng: () => ({ lat: llNear[0], lng: llNear[1] })
        });
        const lanBefore = window.__ghRequests.length;
        window.__ghSendServerEvent({ type: 'SYNC_POSITION_ONLY', map_id: 2, lat: -490, lng: 1010, heading: 0, zoom_ratio_t: 0.5 });
        await waitUntil(
          () => window.__ghRequests.slice(lanBefore).some((r) => r.path === '/lan_pins'),
          { label: 'Kongying /lan_pins after SYNC_POSITION_ONLY with >2000 markers' }
        );
        const lanAfter = window.__ghRequests.slice(lanBefore).filter((r) => r.path === '/lan_pins').slice(-1)[0]?.body;
        const pinIds = Array.isArray(lanAfter?.pins) ? lanAfter.pins.map((p) => p[0]) : [];
        capOk = Boolean(lanAfter && pinIds.length === 2000 && pinIds.includes('kongying:799999'));
      } finally {
        h.bxLayers.splice(0, h.bxLayers.length, ...savedBx);
      }

      // 6. Kongying iconUrl extraction packs icon_urls + row[10] in /lan_pins
      let kyIconUrlOk = false;
      h.bxLayers.push({
        options: {
          data: { id: 888001, markerTitle: 'Ky Icon Chest', position: '1320,-3605', hiddenFlag: 0 },
          icon: { options: { iconUrl: 'https://assets.yuanshen.site/icons/26.png' } }
        },
        getLatLng: () => ({ lat: 1320, lng: -3605 })
      });
      try {
        const lanIconStart = window.__ghRequests.length;
        window.postMessage({ __gh_ext: true, dir: 'to-page', kind: 'GH_CMD_REFRESH_PINS' }, window.location.origin);
        await waitUntil(
          () => window.__ghRequests.slice(lanIconStart).some((r) => r.path === '/lan_pins'),
          { label: 'Kongying /lan_pins after GH_CMD_REFRESH_PINS' }
        );
        const lanIconReq = window.__ghRequests.slice(lanIconStart).filter((r) => r.path === '/lan_pins').slice(-1)[0]?.body;
        const iconUrls = Array.isArray(lanIconReq?.icon_urls) ? lanIconReq.icon_urls : [];
        const kyRow = Array.isArray(lanIconReq?.pins) ? lanIconReq.pins.find((r) => r[0] === 'kongying:888001') : null;
        kyIconUrlOk = Boolean(
          kyRow &&
          typeof kyRow[10] === 'number' && kyRow[10] >= 0 &&
          iconUrls[kyRow[10]] === 'https://assets.yuanshen.site/icons/26.png'
        );
      } finally {
        h.bxLayers.pop();
      }

      return {
        ok: catOk && subscribeOk && syncMarkedOk && ugPopupOk && capOk && kyIconUrlOk,
        catOk, subscribeOk, syncMarkedOk, ugPopupOk, capOk, kyIconUrlOk,
        cats0
      };
    })()`);
    record('kongying_parity_subscribe_routes_ug_and_lan_cap', kyAdvParityRes.ok, JSON.stringify(kyAdvParityRes));

    // =========================================================================
    // 3. HoYoLAB Isolation Suite (d)
    // =========================================================================
    // negative settle: verify HoYoLAB early-exit does not inject bridge/styles asynchronously
    await navigateAndLoad(HOYOLAB_URL, { settleMs: 50 });

    const hlRes = await page.eval(`(() => {
      return {
        ok: typeof window.__GH_REGISTER_MAP_PROVIDER__ === 'undefined' &&
            typeof window.__GH_BRIDGE__ === 'undefined' &&
            document.getElementById('gh-provider-styles') === null &&
            Boolean(window.__gh_page_main_mock_sentinel && window.__gh_page_main_mock_sentinel.intact === true) &&
            window.__gh_booted_build === 'mock-hoyolab-build',
        hasRegister: typeof window.__GH_REGISTER_MAP_PROVIDER__,
        hasBridge: typeof window.__GH_BRIDGE__,
        hasStyles: Boolean(document.getElementById('gh-provider-styles')),
        sentinelIntact: Boolean(window.__gh_page_main_mock_sentinel && window.__gh_page_main_mock_sentinel.intact === true),
        bootedBuild: window.__gh_booted_build
      };
    })()`);
    record('hoyolab_isolation_early_exit', hlRes.ok, JSON.stringify(hlRes));
  } finally {
    await killAndClean();
  }

  console.log(`Provider fixtures: pass ${counts.pass} | fail ${counts.fail} | known-fail ${counts['known-fail']} | xpass ${counts.xpass}`);
  return counts.fail === 0 ? 0 : 1;
}

const watchdog = setTimeout(() => {
  console.error(`[ERROR] provider DOM fixtures exceeded ${WATCHDOG_MS} ms watchdog; aborting`);
  if (abortRun) abortRun();
  process.exit(1);
}, WATCHDOG_MS);
void watchdog;

main().then((code) => process.exit(code), (err) => {
  console.error('[ERROR]', err && err.stack ? err.stack : err);
  process.exit(1);
});
