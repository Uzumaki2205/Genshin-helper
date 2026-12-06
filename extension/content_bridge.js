(function () {
  'use strict';

  function isSupportedMapPage(loc) {
    if (!loc) return false;
    const host = String(loc.hostname || '').toLowerCase();
    const path = String(loc.pathname || '');
    if (host === 'hoyolab.com' || host.endsWith('.hoyolab.com')) return path.includes('/interactive-map/');
    if (host === 'v3.yuanshen.site' || host === 'yuanshen.site') return true;
    if (host === 'genshin-impact-map.appsample.com') return true;
    return false;
  }

  if (!isSupportedMapPage(window.location)) {
    return;
  }

  const currentRuntimeId = (typeof chrome !== 'undefined' && chrome.runtime && chrome.runtime.id)
    ? chrome.runtime.id
    : null;
  if (window.__gh_bridge_loaded && window.__gh_bridge_runtime_id === currentRuntimeId && window.__gh_bridge_alive) {
    if (typeof window.__gh_bridge_reconnect_now === 'function') {
      window.__gh_bridge_reconnect_now();
    }
    return;
  }
  window.__gh_bridge_loaded = true;
  window.__gh_bridge_runtime_id = currentRuntimeId;
  window.__gh_bridge_alive = true;

  let port = null;
  let keepaliveTimer = null;
  let reconnectTimer = null;
  let stableTimer = null;
  let reconnectAttempt = 0;

  function clearPortTimers() {
    if (keepaliveTimer) {
      clearInterval(keepaliveTimer);
      keepaliveTimer = null;
    }
    if (stableTimer) {
      clearTimeout(stableTimer);
      stableTimer = null;
    }
  }

  function scheduleReconnect() {
    if (reconnectTimer) return;
    if (typeof chrome === 'undefined' || !chrome.runtime || !chrome.runtime.id) {
      window.__gh_bridge_alive = false;
      return;
    }
    const delay = Math.min(5000, Math.round(400 * Math.pow(1.6, reconnectAttempt)));
    reconnectAttempt = Math.min(reconnectAttempt + 1, 8);
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null;
      connectPort();
    }, delay);
  }

  function connectPort() {
    if (port) return;
    if (typeof chrome === 'undefined' || !chrome.runtime || !chrome.runtime.id) {
      return;
    }

    try {
      const nextPort = chrome.runtime.connect({ name: 'gh-map-tab' });
      port = nextPort;

      stableTimer = setTimeout(() => {
        reconnectAttempt = 0;
      }, 3000);

      nextPort.onMessage.addListener((msg) => {
        if (!msg || typeof msg !== 'object') return;
        reconnectAttempt = 0;
        if (msg.kind === 'SERVER_EVENT' || msg.kind === 'CONNECTION_STATUS') {
          window.postMessage(
            {
              __gh_ext: true,
              dir: 'to-page',
              ...msg
            },
            window.location.origin
          );
        }
      });

      nextPort.onDisconnect.addListener(() => {
        void chrome.runtime.lastError;
        clearPortTimers();
        if (port === nextPort) {
          port = null;
        }
        if (typeof chrome === 'undefined' || !chrome.runtime || !chrome.runtime.id) {
          window.__gh_bridge_alive = false;
          return;
        }
        scheduleReconnect();
      });

      keepaliveTimer = setInterval(() => {
        if (!port) return;
        try {
          port.postMessage({ type: 'PING' });
        } catch (err) {
          clearPortTimers();
          port = null;
          scheduleReconnect();
        }
      }, 20000);
    } catch (err) {
      clearPortTimers();
      port = null;
      scheduleReconnect();
    }
  }

  function reconnectNow() {
    if (typeof chrome === 'undefined' || !chrome.runtime || !chrome.runtime.id) {
      window.__gh_bridge_alive = false;
      return false;
    }
    if (reconnectTimer) {
      clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    reconnectAttempt = 0;
    if (!port) {
      connectPort();
    }
    return true;
  }
  window.__gh_bridge_reconnect_now = reconnectNow;

  const MAP_TAB_ALLOWED_ROUTES = Object.freeze({
    '/status': Object.freeze(['GET']),
    '/route': Object.freeze(['GET', 'POST']),
    '/action_feedback': Object.freeze(['POST']),
    '/tab_visibility': Object.freeze(['POST']),
    '/report_state': Object.freeze(['POST']),
    '/nearby_pins': Object.freeze(['POST']),
    '/lan_pins': Object.freeze(['POST']),
    '/nav_command': Object.freeze(['POST']),
    '/plan_tsp_route': Object.freeze(['POST']),
    '/cross_map_export': Object.freeze(['POST']),
    '/calibrate_provider': Object.freeze(['POST']),
    '/save_diagnostic_note': Object.freeze(['POST']),
    '/open_diagnostics': Object.freeze(['POST'])
  });

  const MAP_TAB_ALLOWED_ROUTE_ACTIONS = new Set([
    'load',
    'clear',
    'reset',
    'sync_marked',
    'export',
    'status',
    'section_prev',
    'section_next',
    'step_prev',
    'step_next',
    'set_section',
    'mark_stop',
    'unmark_stop',
    'parse_share_url'
  ]);

  function inferRouteActionFromPayload(body, normMethod) {
    if (normMethod === 'GET') return 'status';
    if (!body || typeof body !== 'object' || Array.isArray(body)) return 'status';
    const raw = typeof body.action === 'string' ? body.action.trim().toLowerCase() : '';
    if (raw) return raw;
    if (body.sections || body.data || body.format || body.raw || body.document) return 'load';
    return 'status';
  }

  function isAllowedMapTabApiRequest(path, method, body) {
    if (typeof path !== 'string' || !path.startsWith('/')) return false;
    if (/[?#\\\s]/.test(path) || path.includes('..')) return false;
    if (!Object.prototype.hasOwnProperty.call(MAP_TAB_ALLOWED_ROUTES, path)) return false;
    const normMethod = String(method || 'GET').toUpperCase();
    if (!MAP_TAB_ALLOWED_ROUTES[path].includes(normMethod)) return false;
    if (path === '/route' && normMethod === 'POST') {
      const action = inferRouteActionFromPayload(body, normMethod);
      if (!MAP_TAB_ALLOWED_ROUTE_ACTIONS.has(action)) return false;
    }
    return true;
  }

  window.addEventListener('message', (e) => {
    if (
      e.source !== window ||
      e.origin !== window.location.origin ||
      !e.data ||
      e.data.__gh_ext !== true ||
      e.data.dir !== 'to-bg'
    ) {
      return;
    }
    if (typeof chrome === 'undefined' || !chrome.runtime || !chrome.runtime.id) {
      window.__gh_bridge_alive = false;
      return;
    }

    const { reqId, kind, path, method, body } = e.data;
    if (kind !== 'API_REQUEST') {
      return;
    }
    const normMethod = String(method || 'GET').toUpperCase();
    if (!isAllowedMapTabApiRequest(path, normMethod, body)) {
      window.postMessage(
        {
          __gh_ext: true,
          dir: 'to-page',
          kind: 'API_RESPONSE',
          reqId,
          response: { ok: false, status: 403, data: null, error: 'Forbidden API route from web tab' }
        },
        window.location.origin
      );
      return;
    }

    try {
      chrome.runtime.sendMessage(
        {
          kind: 'API_REQUEST',
          path,
          method: normMethod,
          body
        },
        (response) => {
          const runtimeErr = chrome.runtime.lastError;
          const safeResponse = runtimeErr
            ? { ok: false, status: 0, data: null, error: runtimeErr.message }
            : (response || { ok: false, status: 0, data: null, error: 'Empty response' });

          window.postMessage(
            {
              __gh_ext: true,
              dir: 'to-page',
              kind: 'API_RESPONSE',
              reqId,
              response: safeResponse
            },
            window.location.origin
          );
        }
      );
    } catch (err) {
      window.postMessage(
        {
          __gh_ext: true,
          dir: 'to-page',
          kind: 'API_RESPONSE',
          reqId,
          response: {
            ok: false,
            status: 0,
            data: null,
            error: (err && err.message) ? err.message : 'sendMessage failed'
          }
        },
        window.location.origin
      );
    }
  });

  connectPort();

  window.postMessage(
    {
      __gh_ext: true,
      dir: 'to-page',
      kind: 'BRIDGE_READY'
    },
    window.location.origin
  );
})();
