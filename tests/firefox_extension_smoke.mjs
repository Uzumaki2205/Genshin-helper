// Headless Firefox MV3 extension smoke test (no npm dependencies; Node >= 22).
//
// Installs extension/ temporarily via Firefox Marionette in a throwaway headless profile,
// resolves its internal moz-extension://<uuid>/ URL, then verifies:
//   * Manifest gecko metadata & background scripts load without errors
//   * popup.html Tab 1: #btn-open-map .btn-label updates on #select-map-provider change (VI & EN),
//     zero horizontal overflow in .session-main / .popup-shell, and clean #select-map-provider width
//   * popup.html Tab 2: .crossmap-card places #btn-open-importer ("Mở Đồng bộ đa chiều" /
//     "Open Multi-Way Sync") ABOVE #select-export-format inside the 520x580 zero-scroll shell
//   * importer.html: 6-direction Source -> Target selector, swap button, source panel toggling,
//     and live VI/EN switching
//
// Browser: GH_FIREFOX=<firefox.exe>, else Playwright's Firefox under %LOCALAPPDATA%\ms-playwright.
// Exit code 0 = pass, 1 = fail, 2 = skipped.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, Socket } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const EXT_DIR = join(ROOT, 'extension');
const EXPECTED_GECKO_ID = 'genshin-helper@tuanminh26596.github.io';
const CMD_TIMEOUT_MS = 15000;
const WATCHDOG_MS = 120000;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function findFirefox() {
  if (process.env.GH_FIREFOX && existsSync(process.env.GH_FIREFOX)) return process.env.GH_FIREFOX;
  const base = join(process.env.LOCALAPPDATA || '', 'ms-playwright');
  if (!existsSync(base)) return null;
  const dirs = readdirSync(base).filter((d) => /^firefox-\d+$/.test(d)).sort().reverse();
  for (const d of dirs) {
    const exe = join(base, d, 'firefox', 'firefox.exe');
    if (existsSync(exe)) return exe;
  }
  return null;
}

function getFreePort() {
  return new Promise((res, rej) => {
    const srv = createServer();
    srv.unref();
    srv.on('error', rej);
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address();
      const port = addr && typeof addr === 'object' ? addr.port : 0;
      srv.close(() => res(port));
    });
  });
}

class MarionetteClient {
  constructor() {
    this.sock = new Socket();
    this.buf = Buffer.alloc(0);
    this.nextId = 1;
    this.pending = new Map();
    this.handshakeDone = false;
    this.handshakePromise = null;
    this.handshakeResolve = null;
    this.handshakeReject = null;
    this.sock.on('data', (chunk) => this.#onData(chunk));
    this.sock.on('error', (err) => this.#failAll(err));
    this.sock.on('close', () => this.#failAll(new Error('Marionette socket closed')));
  }

  async connect(port, deadlineMs = 30000) {
    const endAt = Date.now() + deadlineMs;
    let lastErr = new Error('Marionette connect timeout');
    while (Date.now() < endAt) {
      try {
        const sock = new Socket();
        const hs = await new Promise((res, rej) => {
          let buf = Buffer.alloc(0);
          let settled = false;
          const finishErr = (err) => {
            if (settled) return;
            settled = true;
            try { sock.destroy(); } catch {}
            rej(err);
          };
          sock.once('error', finishErr);
          sock.once('close', () => finishErr(new Error('Marionette closed during handshake')));
          sock.on('data', (chunk) => {
            buf = Buffer.concat([buf, chunk]);
            const colonIdx = buf.indexOf(0x3a);
            if (colonIdx <= 0) return;
            const byteLen = Number(buf.slice(0, colonIdx).toString('ascii'));
            if (!Number.isInteger(byteLen) || buf.length < colonIdx + 1 + byteLen) return;
            const jsonStr = buf.slice(colonIdx + 1, colonIdx + 1 + byteLen).toString('utf8');
            const rest = buf.slice(colonIdx + 1 + byteLen);
            settled = true;
            sock.removeAllListeners('data');
            sock.removeAllListeners('error');
            sock.removeAllListeners('close');
            res({ sock, hs: JSON.parse(jsonStr), rest });
          });
          sock.connect(port, '127.0.0.1');
        });
        this.sock = hs.sock;
        this.handshakeDone = true;
        this.sock.on('data', (chunk) => this.#onData(chunk));
        this.sock.on('error', (err) => this.#failAll(err));
        this.sock.on('close', () => this.#failAll(new Error('Marionette socket closed')));
        if (hs.rest.length > 0) this.#onData(hs.rest);
        return hs.hs;
      } catch (err) {
        lastErr = err;
        await sleep(200);
      }
    }
    throw lastErr;
  }

  #failAll(err) {
    if (this.handshakeReject && !this.handshakeDone) {
      this.handshakeReject(err);
    }
    for (const { reject, timer } of this.pending.values()) {
      clearTimeout(timer);
      reject(err);
    }
    this.pending.clear();
  }

  #onData(chunk) {
    this.buf = Buffer.concat([this.buf, chunk]);
    while (true) {
      const colonIdx = this.buf.indexOf(0x3a); // ':'
      if (colonIdx <= 0) break;
      const lenStr = this.buf.slice(0, colonIdx).toString('ascii');
      const byteLen = Number(lenStr);
      if (!Number.isInteger(byteLen) || byteLen <= 0) {
        this.#failAll(new Error(`Invalid Marionette frame length: ${lenStr}`));
        break;
      }
      const frameEnd = colonIdx + 1 + byteLen;
      if (this.buf.length < frameEnd) break;
      const jsonStr = this.buf.slice(colonIdx + 1, frameEnd).toString('utf8');
      this.buf = this.buf.slice(frameEnd);
      const msg = JSON.parse(jsonStr);

      if (!this.handshakeDone) {
        this.handshakeDone = true;
        this.handshakeResolve(msg);
        continue;
      }
      if (Array.isArray(msg) && msg[0] === 1) {
        const [, id, error, result] = msg;
        const entry = this.pending.get(id);
        if (!entry) continue;
        this.pending.delete(id);
        clearTimeout(entry.timer);
        if (error) {
          entry.reject(new Error(`Marionette ${error.error || 'error'}: ${error.message || JSON.stringify(error)}`));
        } else {
          entry.resolve(result);
        }
      }
    }
  }

  send(command, params = {}, timeoutMs = CMD_TIMEOUT_MS) {
    const id = this.nextId++;
    const payload = JSON.stringify([0, id, command, params]);
    const frame = Buffer.from(`${Buffer.byteLength(payload, 'utf8')}:${payload}`, 'utf8');
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`Marionette timeout after ${timeoutMs}ms on ${command}`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer });
      this.sock.write(frame);
    });
  }

  async exec(script, args = []) {
    const res = await this.send('WebDriver:ExecuteScript', { script, args });
    return res && Object.prototype.hasOwnProperty.call(res, 'value') ? res.value : res;
  }

  close() {
    try {
      this.sock.destroy();
    } catch {}
  }
}

async function run() {
  const firefoxExe = findFirefox();
  if (!firefoxExe) {
    console.log('[SKIP] Firefox executable not found (set GH_FIREFOX or run playwright install firefox)');
    process.exit(2);
  }

  const port = await getFreePort();
  const profileDir = mkdtempSync(join(tmpdir(), 'gh-ff-smoke-'));
  writeFileSync(
    join(profileDir, 'user.js'),
    [
      `user_pref("marionette.port", ${port});`,
      'user_pref("xpinstall.signatures.required", false);',
      'user_pref("intl.accept_languages", "vi-VN, vi, en-US, en");',
      'user_pref("media.volume_scale", "0.0");',
      'user_pref("browser.shell.checkDefaultBrowser", false);',
      'user_pref("toolkit.telemetry.reportingpolicy.firstRun", false);'
    ].join('\n'),
    'utf8'
  );

  const proc = spawn(
    firefoxExe,
    ['--headless', '--marionette', '-remote-allow-system-access', '--no-remote', '-profile', profileDir],
    {
      stdio: ['ignore', 'ignore', 'ignore']
    }
  );

  const watchdog = setTimeout(() => {
    console.error(`[FAIL] Firefox smoke watchdog triggered after ${WATCHDOG_MS}ms`);
    try { proc.kill('SIGKILL'); } catch {}
    process.exit(1);
  }, WATCHDOG_MS);
  watchdog.unref();

  const client = new MarionetteClient();
  try {
    const hs = await client.connect(port);
    assert.strictEqual(hs.applicationType, 'gecko', 'Expected gecko Marionette handshake');

    await client.send('WebDriver:NewSession', { capabilities: {} });
    const installedRes = await client.send('Addon:Install', { path: EXT_DIR, temporary: true });
    const installedId = (installedRes && typeof installedRes === 'object')
      ? (installedRes.value ?? installedRes.id)
      : installedRes;
    assert.strictEqual(installedId, EXPECTED_GECKO_ID, `Unexpected installed addon id: ${JSON.stringify(installedRes)}`);
    console.log(`  [OK] Firefox temporarily installed addon (${installedId})`);

    await client.send('Marionette:SetContext', { value: 'chrome' });
    const uuidsRaw = await client.exec(`
      const prefs = typeof Services !== 'undefined'
        ? Services.prefs
        : Components.classes['@mozilla.org/preferences-service;1'].getService(Components.interfaces.nsIPrefService).getBranch('');
      return prefs.getStringPref('extensions.webextensions.uuids', '{}');
    `);
    await client.send('Marionette:SetContext', { value: 'content' });

    const uuids = JSON.parse(uuidsRaw || '{}');
    const uuid = uuids[EXPECTED_GECKO_ID];
    assert.ok(uuid && uuid.length > 8, `Missing moz-extension UUID in ${uuidsRaw}`);
    const baseExtUrl = `moz-extension://${uuid}`;
    console.log(`  [OK] Resolved moz-extension base URL (${baseExtUrl})`);

    await client.send('WebDriver:SetWindowRect', { width: 640, height: 760 });

    // 1. Inspect popup.html (Tab 1 + Tab 2 Cross-Map Sync Card)
    await client.send('WebDriver:Navigate', { url: `${baseExtUrl}/popup.html` });
    await sleep(600);

    const popCheck = await client.exec(`
      const errors = [];
      window.addEventListener('error', (e) => errors.push(String(e.message || e.type)));
      window.addEventListener('unhandledrejection', (e) => errors.push(String(e.reason || 'rejection')));

      const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
      const langBtn = document.getElementById('btn-lang-toggle');
      const sel = document.getElementById('select-map-provider');
      const btnOpen = document.getElementById('btn-open-map');
      const openLabel = () => btnOpen.querySelector('.btn-label').textContent.trim();

      const measureTab1 = () => {
        const sm = document.querySelector('.session-main');
        const shell = document.querySelector('.popup-shell');
        const br = btnOpen.getBoundingClientRect();
        const sr = sel.getBoundingClientRect();
        return {
          lang: langBtn.dataset.lang,
          label: openLabel(),
          btnH: Math.round(br.height),
          selW: Math.round(sr.width),
          sessionOverflow: sm.scrollWidth - sm.clientWidth,
          shellScrollW: shell.scrollWidth,
          shellScrollH: shell.scrollHeight
        };
      };

      const setLang = async (want) => {
        if (langBtn.dataset.lang !== want) {
          langBtn.click();
          await sleep(180);
        }
      };

      return (async () => {
        await setLang('vi');
        sel.value = 'hoyolab'; sel.dispatchEvent(new Event('change'));
        const viHoyo = measureTab1();
        sel.value = 'appsample'; sel.dispatchEvent(new Event('change'));
        const viApp = measureTab1();
        sel.value = 'kongying'; sel.dispatchEvent(new Event('change'));
        const viKy = measureTab1();

        await setLang('en');
        sel.value = 'appsample'; sel.dispatchEvent(new Event('change'));
        const enApp = measureTab1();
        sel.value = 'hoyolab'; sel.dispatchEvent(new Event('change'));
        const enHoyo = measureTab1();

        // Tab 2: Tools card UX & 0-scroll bounds
        document.getElementById('tab-btn-tools').click();
        await sleep(150);
        const measureTab2 = () => {
          const card = document.querySelector('.crossmap-card');
          const impBtn = document.getElementById('btn-open-importer');
          const fmtSel = document.getElementById('select-export-format');
          const expBtn = document.getElementById('btn-export-pins');
          const shell = document.querySelector('.popup-shell');
          return {
            hasCrossmapCard: Boolean(card),
            impLabel: impBtn.querySelector('.btn-label').textContent.trim(),
            expLabel: expBtn.querySelector('.btn-label').textContent.trim(),
            impAboveSelect: impBtn.getBoundingClientRect().bottom <= fmtSel.getBoundingClientRect().top + 1,
            shellScrollW: shell.scrollWidth,
            shellScrollH: shell.scrollHeight
          };
        };
        const tab2En = measureTab2();
        await setLang('vi');
        const tab2Vi = measureTab2();

        return {
          errors,
          hasI18n: Boolean(window.GHI18n),
          viHoyo, viApp, viKy, enApp, enHoyo,
          tab2En, tab2Vi
        };
      })();
    `);

    assert.deepStrictEqual(popCheck.errors, [], `Uncaught popup.html errors: ${popCheck.errors.join('; ')}`);
    assert.ok(popCheck.hasI18n, 'window.GHI18n missing in Firefox popup.html');
    assert.strictEqual(popCheck.viHoyo.label, 'Mở HoYoLAB Map');
    assert.strictEqual(popCheck.viApp.label, 'Mở AppSample Map');
    assert.strictEqual(popCheck.viKy.label, 'Mở Kongying Map');
    assert.strictEqual(popCheck.enApp.label, 'Open AppSample Map');
    assert.strictEqual(popCheck.enHoyo.label, 'Open HoYoLAB Map');
    for (const [k, m] of Object.entries({
      viHoyo: popCheck.viHoyo,
      viApp: popCheck.viApp,
      viKy: popCheck.viKy,
      enApp: popCheck.enApp,
      enHoyo: popCheck.enHoyo
    })) {
      assert.ok(m.sessionOverflow <= 0, `Firefox Tab1 .session-main overflow on ${k}: ${JSON.stringify(m)}`);
      assert.ok(m.shellScrollW <= 520 && m.shellScrollH <= 580, `Firefox Tab1 shell overflow on ${k}: ${JSON.stringify(m)}`);
      assert.ok(m.selW >= 108, `Firefox .provider-select too narrow on ${k}: ${JSON.stringify(m)}`);
      assert.ok(m.btnH <= 30, `Firefox #btn-open-map wrapped on ${k}: ${JSON.stringify(m)}`);
    }

    assert.ok(popCheck.tab2Vi.hasCrossmapCard && popCheck.tab2Vi.impAboveSelect, `Firefox Tab2 UX layout mismatch: ${JSON.stringify(popCheck.tab2Vi)}`);
    assert.strictEqual(popCheck.tab2Vi.impLabel, 'Mở Đồng bộ đa chiều');
    assert.strictEqual(popCheck.tab2En.impLabel, 'Open Multi-Way Sync');
    assert.strictEqual(popCheck.tab2Vi.expLabel, 'Xuất JSON');
    assert.strictEqual(popCheck.tab2En.expLabel, 'Export JSON');
    assert.ok(popCheck.tab2Vi.shellScrollW <= 520 && popCheck.tab2Vi.shellScrollH <= 580, `Firefox Tab2 shell overflow VI: ${JSON.stringify(popCheck.tab2Vi)}`);
    assert.ok(popCheck.tab2En.shellScrollW <= 520 && popCheck.tab2En.shellScrollH <= 580, `Firefox Tab2 shell overflow EN: ${JSON.stringify(popCheck.tab2En)}`);
    console.log('  [OK] Firefox popup.html Tab 1 & Tab 2 UX, labels, and 0-scroll geometry passed');

    // 2. Inspect importer.html (6-direction UI + swap + live i18n)
    await client.send('WebDriver:Navigate', { url: `${baseExtUrl}/importer.html` });
    await sleep(600);

    const impCheck = await client.exec(`
      const errors = [];
      window.addEventListener('error', (e) => errors.push(String(e.message || e.type)));
      window.addEventListener('unhandledrejection', (e) => errors.push(String(e.reason || 'rejection')));
      const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
      return (async () => {
        const langBtn = document.getElementById('btn-lang-toggle');
        if (langBtn.dataset.lang !== 'vi') {
          langBtn.click();
          await sleep(160);
        }
        const pillsNoClip = Array.from(document.querySelectorAll('.dir-pill')).every(
          (el) => el.scrollWidth <= el.clientWidth + 1
        );
        document.getElementById('src-tab-hoyolab').click();
        await sleep(80);
        const h2a = {
          pillsNoClip,
          srcHiddenApp: document.getElementById('panel-appsample').hidden,
          srcShownHoyo: !document.getElementById('panel-hoyolab').hidden,
          srcLabel: document.getElementById('label-source').textContent.trim(),
          tgtLabel: document.getElementById('label-target').textContent.trim(),
          title: document.getElementById('step2-title').textContent.trim(),
          openSrcBtn: document.querySelector('#btn-open-source .btn-label').textContent.trim(),
          openTgtBtn: document.querySelector('#btn-open-hoyolab .btn-label').textContent.trim()
        };
        document.getElementById('tgt-tab-kongying').click();
        await sleep(80);
        const h2k = {
          tgtLabel: document.getElementById('label-target').textContent.trim(),
          openSrcBtn: document.querySelector('#btn-open-source .btn-label').textContent.trim(),
          openTgtBtn: document.querySelector('#btn-open-hoyolab .btn-label').textContent.trim()
        };
        document.getElementById('btn-swap-direction').click();
        await sleep(80);
        const afterSwap = {
          srcActiveKy: document.getElementById('src-tab-kongying').classList.contains('is-active'),
          tgtActiveHoyo: document.getElementById('tgt-tab-hoyolab').classList.contains('is-active'),
          srcShownKy: !document.getElementById('panel-kongying').hidden,
          openSrcBtn: document.querySelector('#btn-open-source .btn-label').textContent.trim(),
          openTgtBtn: document.querySelector('#btn-open-hoyolab .btn-label').textContent.trim()
        };
        document.getElementById('tgt-tab-kongying').click(); // auto-swap check -> HoYoLAB -> Kongying
        await sleep(80);
        const autoSwapped = {
          srcActiveHoyo: document.getElementById('src-tab-hoyolab').classList.contains('is-active'),
          tgtActiveKy: document.getElementById('tgt-tab-kongying').classList.contains('is-active')
        };
        langBtn.click();
        await sleep(160);
        const enState = {
          title: document.getElementById('step2-title').textContent.trim(),
          srcLabel: document.getElementById('label-source').textContent.trim(),
          tgtLabel: document.getElementById('label-target').textContent.trim(),
          openSrcBtn: document.querySelector('#btn-open-source .btn-label').textContent.trim(),
          openTgtBtn: document.querySelector('#btn-open-hoyolab .btn-label').textContent.trim()
        };
        return { errors, hasI18n: Boolean(window.GHI18n), h2a, h2k, afterSwap, autoSwapped, enState };
      })();
    `);

    assert.deepStrictEqual(impCheck.errors, [], `Uncaught importer.html errors: ${impCheck.errors.join('; ')}`);
    assert.ok(impCheck.hasI18n, 'window.GHI18n missing in Firefox importer.html');
    assert.ok(impCheck.h2a.pillsNoClip, 'Some .dir-pill button text clipped in Firefox');
    assert.ok(impCheck.h2a.srcShownHoyo && impCheck.h2a.srcHiddenApp, `HoYoLAB source panel failed: ${JSON.stringify(impCheck.h2a)}`);
    assert.strictEqual(impCheck.h2a.openSrcBtn, 'Mở HoYoLAB');
    assert.strictEqual(impCheck.h2a.openTgtBtn, 'Mở Appsample');
    assert.strictEqual(impCheck.h2k.openTgtBtn, 'Mở Kongying');
    assert.ok(impCheck.afterSwap.srcActiveKy && impCheck.afterSwap.tgtActiveHoyo && impCheck.afterSwap.srcShownKy);
    assert.strictEqual(impCheck.afterSwap.openSrcBtn, 'Mở Kongying');
    assert.strictEqual(impCheck.afterSwap.openTgtBtn, 'Mở HoYoLAB');
    assert.ok(impCheck.autoSwapped.srcActiveHoyo && impCheck.autoSwapped.tgtActiveKy);
    assert.ok(impCheck.enState.title.includes('HoYoLAB → Kongying'), `Unexpected EN step2 title: ${impCheck.enState.title}`);
    assert.strictEqual(impCheck.enState.openSrcBtn, 'Open HoYoLAB');
    assert.strictEqual(impCheck.enState.openTgtBtn, 'Open Kongying');
    console.log('  [OK] Firefox importer.html 6-direction UI, swap logic & bilingual toggle passed');

    console.log('ALL FIREFOX EXTENSION SMOKE CHECKS PASSED!');
  } finally {
    clearTimeout(watchdog);
    client.close();
    try { proc.kill('SIGKILL'); } catch {}
    await sleep(300);
    try { rmSync(profileDir, { recursive: true, force: true }); } catch {}
  }
}

run().catch((err) => {
  console.error('[FAIL]', err && err.stack ? err.stack : err);
  process.exit(1);
});
