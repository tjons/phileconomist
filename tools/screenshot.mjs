#!/usr/bin/env node
/*
 * Screenshot the site with headless Firefox, after its charts have drawn.
 *
 * A plain `firefox --screenshot` fires as soon as the page loads, which is
 * before the charts have fetched their data. This drives Firefox over
 * WebDriver BiDi instead, waits for every chart to report that it is ready,
 * and also prints anything the page logged to the console.
 *
 * Needs Node 22 or newer (for the built-in WebSocket) and Firefox.
 *
 *   node tools/screenshot.mjs http://127.0.0.1:8080/ page.png
 *   node tools/screenshot.mjs http://127.0.0.1:8080/ dark.png --dark
 *   node tools/screenshot.mjs http://127.0.0.1:8080/ phone.png --width 390
 *   node tools/screenshot.mjs http://127.0.0.1:8080/ hover.png --hover fig-mbos-activity:0.8
 *   node tools/screenshot.mjs http://127.0.0.1:8080/ keys.png --keys fig-mbos-activity:ArrowLeft,ArrowLeft
 *   node tools/screenshot.mjs http://127.0.0.1:8080/ plain.png --no-js
 *   node tools/screenshot.mjs http://127.0.0.1:8080/ jobs.png --at jobs --height 1400
 *
 * --hover ID:FRACTION moves the pointer over that figure's plot, FRACTION of
 * the way across, and captures the viewport so the tooltip is in the shot.
 * --keys ID:KEY,KEY focuses that figure's chart and presses the keys.
 * --at ID scrolls the element with that id to the top and captures the
 * viewport, for a closer look at one part of a long page.
 * --viewport captures just the window at the top of the page instead of
 * the whole document.
 */
import { spawn } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

/* WebDriver's codes for keys that have no character of their own. */
const KEY_CODES = {
  ArrowLeft: '\uE012', ArrowUp: '\uE013', ArrowRight: '\uE014', ArrowDown: '\uE015',
  Home: '\uE011', End: '\uE010', PageUp: '\uE00E', PageDown: '\uE00F',
  Escape: '\uE00C', Tab: '\uE004',
};

function parseArgs(argv) {
  const opts = { width: 1280, height: 900, dark: false, js: true, hover: null, keys: null, at: null, positional: [] };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--dark') opts.dark = true;
    else if (arg === '--no-js') opts.js = false;
    else if (arg === '--width') opts.width = Number(argv[++i]);
    else if (arg === '--height') opts.height = Number(argv[++i]);
    else if (arg === '--hover') opts.hover = argv[++i];
    else if (arg === '--keys') opts.keys = argv[++i];
    else if (arg === '--at') opts.at = argv[++i];
    else if (arg === '--viewport') opts.viewport = true;
    else opts.positional.push(arg);
  }
  if (opts.positional.length !== 2) {
    console.error('usage: screenshot.mjs <url> <out.png> [--dark] [--no-js] [--width N] [--height N] [--hover ID:FRACTION] [--keys ID:KEY,KEY] [--at ID]');
    process.exit(2);
  }
  return opts;
}

/* A throwaway profile that stays quiet: no telemetry, no update checks. */
function makeProfile(opts) {
  const dir = mkdtempSync(join(tmpdir(), 'phillydata-shot-'));
  const prefs = {
    'layout.css.prefers-color-scheme.content-override': opts.dark ? 0 : 1,
    'javascript.enabled': opts.js,
    // Start on a blank page. Some distributions ship a home page that would
    // otherwise load from the network and fill the console with its own errors.
    'browser.startup.page': 0,
    'browser.startup.homepage': 'about:blank',
    'startup.homepage_welcome_url': '',
    'startup.homepage_welcome_url.additional': '',
    'browser.startup.homepage_override.mstone': 'ignore',
    'app.update.enabled': false,
    'browser.shell.checkDefaultBrowser': false,
    'datareporting.healthreport.uploadEnabled': false,
    'datareporting.policy.dataSubmissionEnabled': false,
    'toolkit.telemetry.enabled': false,
    'toolkit.telemetry.reporting.policy.firstRun': false,
    'network.captive-portal-service.enabled': false,
    'network.connectivity-service.enabled': false,
    'browser.safebrowsing.malware.enabled': false,
    'browser.safebrowsing.phishing.enabled': false,
    'extensions.update.enabled': false,
    'remote.active-protocols': 1,
  };
  const lines = Object.entries(prefs).map(([k, v]) => `user_pref(${JSON.stringify(k)}, ${JSON.stringify(v)});`);
  writeFileSync(join(dir, 'user.js'), lines.join('\n') + '\n');
  return dir;
}

function launch(profile) {
  const child = spawn('firefox', ['--headless', '--no-remote', '--profile', profile, '--remote-debugging-port', '0', 'about:blank'], {
    stdio: ['ignore', 'ignore', 'pipe'],
  });
  const ready = new Promise((resolve, reject) => {
    let buffer = '';
    const timer = setTimeout(() => reject(new Error('Firefox did not report a BiDi address within 30s')), 30000);
    child.stderr.on('data', (chunk) => {
      buffer += chunk;
      const match = /WebDriver BiDi listening on (ws:\/\/[^\s]+)/.exec(buffer);
      if (match) {
        clearTimeout(timer);
        resolve(match[1]);
      }
    });
    child.on('exit', (code) => reject(new Error(`Firefox exited early (${code})`)));
  });
  return { child, ready };
}

class Bidi {
  constructor(socket) {
    this.socket = socket;
    this.nextId = 1;
    this.pending = new Map();
    this.logs = [];
    socket.addEventListener('message', (event) => {
      const message = JSON.parse(event.data);
      if (message.method === 'log.entryAdded') {
        this.logs.push(`${message.params.level}: ${message.params.text}`);
        return;
      }
      const waiter = this.pending.get(message.id);
      if (!waiter) return;
      this.pending.delete(message.id);
      if (message.type === 'error') waiter.reject(new Error(`${message.error}: ${message.message}`));
      else waiter.resolve(message.result);
    });
  }

  /* Every command gets a deadline, so a browser that stops answering
     produces an error naming the step instead of a hang. */
  send(method, params = {}, timeoutMs = 30000) {
    const id = this.nextId++;
    this.socket.send(JSON.stringify({ id, method, params }));
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`${method} got no answer within ${timeoutMs / 1000}s`));
      }, timeoutMs);
      this.pending.set(id, {
        resolve: (value) => { clearTimeout(timer); resolve(value); },
        reject: (error) => { clearTimeout(timer); reject(error); },
      });
    });
  }

  async evaluate(context, expression) {
    const result = await this.send('script.evaluate', { expression, target: { context }, awaitPromise: true });
    if (result.type !== 'success') throw new Error(`page script failed: ${JSON.stringify(result.exceptionDetails?.text)}`);
    return result.result.value;
  }
}

function connect(address) {
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(`${address}/session`);
    socket.addEventListener('open', () => resolve(socket));
    socket.addEventListener('error', () => reject(new Error(`could not connect to ${address}`)));
  });
}

const WAIT_FOR_CHARTS = `(async () => {
  const figures = [...document.querySelectorAll('figure[data-chart]')];
  for (const figure of figures) {
    figure.scrollIntoView({ behavior: 'instant' });
    const started = Date.now();
    while (!figure.dataset.state && Date.now() - started < 10000) {
      await new Promise((r) => setTimeout(r, 50));
    }
  }
  window.scrollTo({ top: 0, behavior: 'instant' });
  await new Promise((r) => setTimeout(r, 200));
  return figures.map((f) => f.id + '=' + (f.dataset.state || 'timeout')).join(' ');
})()`;

const plotBox = (id) => `(() => {
  const canvas = document.querySelector('#' + ${JSON.stringify(id)} + ' canvas');
  canvas.scrollIntoView({ block: 'center', behavior: 'instant' });
  const r = canvas.getBoundingClientRect();
  return JSON.stringify({ x: r.x, y: r.y, width: r.width, height: r.height });
})()`;

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const [url, out] = opts.positional;
  const profile = makeProfile(opts);
  const { child, ready } = launch(profile);
  let status = 0;
  try {
    const bidi = new Bidi(await connect(await ready));
    await bidi.send('session.new', { capabilities: {} });
    await bidi.send('session.subscribe', { events: ['log.entryAdded'] });
    const tree = await bidi.send('browsingContext.getTree');
    const context = tree.contexts[0].context;
    await bidi.send('browsingContext.setViewport', { context, viewport: { width: opts.width, height: opts.height } });
    bidi.logs.length = 0; // only this page's console output is of interest
    await bidi.send('browsingContext.navigate', { context, url, wait: 'complete' });

    let origin = 'document';
    if (opts.js) {
      const states = await bidi.evaluate(context, WAIT_FOR_CHARTS);
      console.log(`charts: ${states || '(none)'}`);
      if (/=(failed|timeout)/.test(states)) status = 1;

      if (opts.hover) {
        const [id, fraction] = opts.hover.split(':');
        const box = JSON.parse(await bidi.evaluate(context, plotBox(id)));
        const x = Math.round(box.x + box.width * Number(fraction));
        const y = Math.round(box.y + box.height / 2);
        await bidi.send('input.performActions', {
          context,
          actions: [{ type: 'pointer', id: 'mouse', parameters: { pointerType: 'mouse' }, actions: [{ type: 'pointerMove', x, y }] }],
        });
        origin = 'viewport';
      }
      if (opts.keys) {
        const [id, list] = opts.keys.split(':');
        JSON.parse(await bidi.evaluate(context, plotBox(id)));
        await bidi.evaluate(context, `document.querySelector('#' + ${JSON.stringify(id)} + ' canvas').focus()`);
        const actions = [];
        for (const name of list.split(',')) {
          const value = KEY_CODES[name];
          if (!value) throw new Error(`unknown key ${name}`);
          actions.push({ type: 'keyDown', value }, { type: 'keyUp', value });
        }
        await bidi.send('input.performActions', { context, actions: [{ type: 'key', id: 'keyboard', actions }] });
        const live = await bidi.evaluate(context, `document.querySelector('#' + ${JSON.stringify(id)} + ' [aria-live]').textContent`);
        console.log(`announced: ${live}`);
        origin = 'viewport';
      }
      if (opts.viewport) origin = 'viewport';
      if (opts.at) {
        await bidi.evaluate(context, `document.getElementById(${JSON.stringify(opts.at)}).scrollIntoView({ block: 'start', behavior: 'instant' })`);
        origin = 'viewport';
      }
      if (origin === 'viewport') await new Promise((r) => setTimeout(r, 250));
    }

    const shot = await bidi.send('browsingContext.captureScreenshot', { context, origin });
    writeFileSync(out, Buffer.from(shot.data, 'base64'));
    console.log(`wrote ${out}`);
    if (bidi.logs.length) {
      console.log('console output from the page:');
      for (const line of bidi.logs) console.log(`  ${line}`);
      if (bidi.logs.some((l) => l.startsWith('error'))) status = 1;
    } else {
      console.log('console: clean');
    }
    await bidi.send('session.end').catch(() => {});
  } finally {
    child.kill();
    await new Promise((r) => setTimeout(r, 300));
    rmSync(profile, { recursive: true, force: true });
  }
  process.exit(status);
}

main().catch((error) => {
  console.error(error.message);
  process.exit(1);
});
