'use strict';
// Build hiai first. Node 22.13+, then node tests/ui/board.cjs.
// Optional HIAI_QA_BIN, HIAI_QA_CHROME and NODE_PATH for custom installations.
// A disposable home, loopback-only browser, two fake native identities and real
// CLI messages. Never run team up, connect a model, or use the user's library.
const assert = require('node:assert/strict');
const { spawn, execFileSync } = require('node:child_process');
const { randomUUID } = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const readline = require('node:readline');
const { DatabaseSync } = require('node:sqlite');
const root = path.resolve(__dirname, '../..');
const {states:deliveryStates} = require('./delivery-fixture.cjs');
const { chromium } = require(require.resolve('playwright-core', {
  paths: [__dirname, path.join(root, '.local/uiqa')]
}));
const binary = path.resolve(process.env.HIAI_QA_BIN ||
  path.join(root, 'target/debug', process.platform === 'win32' ? 'hiai.exe' : 'hiai'));
const chrome = [process.env.HIAI_QA_CHROME, 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
  'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe', '/usr/bin/chromium',
  '/usr/bin/google-chrome'].filter(Boolean).find(p => fs.existsSync(p));
const redactions = [];
const secret = () => randomUUID().replaceAll('-', '');
const forbidden = ['instructions', 'binding_token', 'address', 'revision', 'body', 'prompt',
  'path', 'title', 'project_name', 'team_name', 'harness', 'peer', 'config'];
const local = raw => {
  const url = new URL(raw);
  assert.ok(url.protocol === 'http:' && url.hostname === '127.0.0.1' && url.port &&
    url.pathname === '/' && !url.search && !url.username && !url.password && url.hash.length > 16,
    'expected local fragment-authenticated URL');
  const key = url.hash.slice(1);
  redactions.push(key);
  return { origin: url.origin, key, url: url.href };
};

function environment(home) {
  const env = {HOME: home, USERPROFILE: home, CODEX_HOME: path.join(home, '.codex'),
    APPDATA: path.join(home, 'AppData/Roaming'), LOCALAPPDATA: path.join(home, 'AppData/Local'),
    TMP: home, TEMP: home, TMPDIR: home};
  for (const p of [env.APPDATA, env.LOCALAPPDATA, env.CODEX_HOME]) fs.mkdirSync(p, {recursive:true});
  for (const k of ['SystemRoot', 'WINDIR', 'COMSPEC', 'SystemDrive', 'PATH', 'LANG',
    'ProgramFiles', 'ProgramFiles(x86)', 'ProgramData', 'OS', 'PROCESSOR_ARCHITECTURE'])
    if (process.env[k]) env[k] = process.env[k];
  return env;
}

async function service(env, args, children) {
  const child = spawn(binary, [...args, '--port', '0', '--no-open'], {
    env, cwd: env.HOME, stdio: ['ignore', 'pipe', 'ignore'], windowsHide: true
  });
  children.push(child);
  const lines = readline.createInterface({input: child.stdout});
  const closed = once(child, 'exit');
  try {
    const first = await Promise.race([
      once(lines, 'line', {signal: AbortSignal.timeout(12000)}),
      closed.then(() => { throw Error('local service closed before announcing its URL') })
    ]);
    return {...local(first[0].trim()), closed};
  } finally { lines.close() }
}

async function api(server, route, body, key = server.key) {
  const res = await fetch(server.origin + route, {
    method: body === undefined ? 'GET' : 'POST', redirect: 'error', signal: AbortSignal.timeout(7000),
    headers: {'Authorization': 'Bearer ' + key, 'Origin': server.origin, 'Content-Type': 'application/json'},
    body: body === undefined ? undefined : JSON.stringify(body)
  });
  return res;
}
async function ok(server, route, body) {
  const res = await api(server, route, body);
  assert.equal(res.status, 200, route);
  return res.json();
}

async function fixture(env, admin) {
  const name = 'board-' + secret().slice(0, 10);
  const parent = env.HOME, project = path.join(parent, name);
  const {id} = await ok(admin, '/api/project', {op:'create', parent, name, template:'development'});
  assert.ok(id && fs.existsSync(path.join(project, '.hiai/mail.sqlite3')));
  const peers = [randomUUID(), randomUUID()];
  const body = 'BODY-' + secret(), instructions = 'TASK-' + secret();
  const roles = ['lead', 'auditor'];
  const spec = {name, members: roles.map(role => ({role, title:role, harness:'codex', instructions}))};
  fs.writeFileSync(path.join(project, 'team.toml'), 'version = 1\n[team]\nname = "' + name + '"\n' +
    roles.map(role => '[[members]]\nrole = "' + role + '"\nharness = "codex"\ninstructions = "' +
      instructions + '"\n').join(''));
  function cli(index, ...args) {
    const raw = execFileSync(binary, ['--project', project, ...args], {
      cwd: parent, env: {...env, CODEX_THREAD_ID: peers[index]}, windowsHide:true,
      encoding:'utf8', timeout:12000, stdio:['ignore','pipe','pipe']
    });
    return JSON.parse(raw);
  }
  for (const i of [0, 1]) cli(i, 'whoami');
  for (const i of [0, 1]) cli(i, 'team', 'bind', '@' + roles[i]);
  // Same fixture-only activation as tests/workbench.rs. No model handshake.
  const db = new DatabaseSync(path.join(project, '.hiai/mail.sqlite3'));
  try {
    const activate = db.prepare("UPDATE hiai_team_runtime SET revision='private',spec=? WHERE singleton=1");
    assert.equal(activate.run(JSON.stringify(spec)).changes, 1);
  } finally { db.close() }
  const send = () => cli(0, 'send', '@auditor', body, '--no-push').id;
  const reply = id => cli(1, 'reply', id, body + '-back', '--no-push').id;
  const unread = id => assert.equal(cli(0, 'status', id).read_ms, null, 'viewer consumed a message');
  const history = send();
  assert.ok(history);
  return {send, reply, unread, privateValues: [admin.key, admin.origin, name, id, path.basename(parent),
    instructions, body, ...peers, history, 'auditor']};
}

function instrument(fallback) {
  const probe = window.__boardQA = {pulses:0, states:[], violations:0};
  if (fallback) {
    const original = HTMLCanvasElement.prototype.getContext;
    HTMLCanvasElement.prototype.getContext = function(type, ...rest) {
      return String(type).includes('webgl') ? null : original.call(this, type, ...rest);
    };
  }
  document.addEventListener('securitypolicyviolation', () => probe.violations++);
  new MutationObserver(records => {
    for (const {target,attributeName} of records) {
      if (attributeName === 'data-active-pulses' && target.id === 'boardCanvas')
        probe.pulses = Math.max(probe.pulses, Number(target.dataset.activePulses));
      if (attributeName === 'data-state' && target === document.body)
        probe.states.push(target.dataset.state);
    }
  }).observe(document, {subtree:true, attributes:true, attributeFilter:['data-active-pulses','data-state']});
}

const state = (page, expected) => page.waitForFunction(s => document.body?.dataset.state === s, expected,
  {timeout:15000});
async function surface(page, live = true) {
  if (live) {
    await state(page, 'live');
    await page.waitForFunction(() => Number(document.querySelector('#boardCanvas')?.dataset.teams) === 1);
  }
  const data = await page.evaluate(() => {
    const c = document.querySelector('#boardCanvas'), r = c.getBoundingClientRect();
    const controls = 'button,a,input,textarea,form,iframe,select,[contenteditable],[role=button],[tabindex]:not([tabindex="-1"])';
    return {
      isolated: window.opener === null && !document.referrer, noText: !document.body.innerText.trim(),
      inert: !document.querySelector(controls), renderer:c.dataset.renderer,
      fills: c.width > 0 && c.height > 0 && Math.abs(r.width-innerWidth) <= 1 && Math.abs(r.height-innerHeight) <= 1,
      violations: window.__boardQA.violations
    };
  });
  for (const check of ['isolated','noText','inert','fills']) assert.ok(data[check], check);
  assert.equal(data.violations, 0);
  return data.renderer;
}

async function pulse(page, send) {
  await page.evaluate(() => { window.__boardQA.pulses = 0 });
  const id = send();
  assert.ok(id);
  await page.waitForFunction(() => window.__boardQA.pulses > 0);
  await page.waitForFunction(() => document.querySelector('#boardCanvas').dataset.activePulses === '0');
  return id;
}

// Keep the workbench in its own page. Only the board's origin may be reached
// by a viewer. Inspect the real HTTP requests and JSON without logging keys.
async function viewer(browser, board, data, options = {}) {
  const {admin, fallback, reduced, dropFirst} = options;
  const context = await browser.newContext({
    viewport: reduced ? {width:320,height:640} : {width:1366,height:768},
    hasTouch: !!reduced, isMobile: !!reduced, locale:'zh-CN', serviceWorkers:'block',
    reducedMotion: reduced ? 'reduce' : 'no-preference'
  });
  const errors = [], checks = [];
  const stats = {streams:0, routes:[]};
  const privateData = text => data.privateValues.some(v => text.includes(v));
  await context.addInitScript(instrument, !!fallback);
  const manager = admin && await context.newPage();
  context.on('page', page => page.on('pageerror', () => errors.push('JavaScript error')));
  await context.route('**/*', async route => {
    const req = route.request(), {origin, pathname, search} = new URL(req.url());
    if (admin && origin === admin.origin && req.frame().page() === manager) return route.continue();
    if (origin !== board.origin) {
      errors.push('viewer attempted an external or management request');
      return route.abort();
    }
    const headers = req.headers();
    if (req.method() !== 'GET' || search || req.postData()) errors.push('unexpected non-read request');
    if (privateData(JSON.stringify([req.url(),headers]))) errors.push('private data in board request');
    if (pathname.startsWith('/api/') && headers.authorization !== 'Bearer ' + board.key)
      errors.push('board used the wrong credential');
    if (pathname === '/api/events' && ++stats.streams === 1 && dropFirst)
      return route.abort('internetdisconnected');
    return route.continue();
  });
  context.on('response', res => {
    const {origin, pathname} = new URL(res.url());
    if (origin !== board.origin || !['/api/board','/api/board/traffic'].includes(pathname)) return;
    checks.push((async () => {
      assert.equal(res.status(), 200);
      const raw = await res.text();
      assert.ok(!privateData(raw) && !raw.includes(board.key), 'private value in board response');
      const payload = JSON.parse(raw, (k,v) => {
        assert.ok(!forbidden.includes(k), 'private field ' + k);
        return v;
      });
      if (pathname === '/api/board') {
        assert.equal(payload.teams.length, 1);
        assert.equal(payload.teams[0].members, 2);
      } else {
        assert.equal(payload.members.length, 2);
        assert.deepEqual(payload.members.map(m => m.role), ['r0','r1']);
        for (const m of payload.messages) {
          assert.ok(['r0','r1'].includes(m.from) && ['r0','r1'].includes(m.to));
          if (!payload.reset) stats.routes.push(m.from + '>' + m.to);
        }
      }
    })().catch(e => errors.push(e.message)));
  });
  let page;
  if (manager) {
    // Check the copy target without touching the system clipboard.
    await manager.addInitScript(() => {
      Object.defineProperty(navigator, 'clipboard', {value:{
        async writeText(text) { window.__boardCopy = text }
      }});
      const exec = document.execCommand.bind(document);
      document.execCommand = (cmd, ...args) => /^copy$/i.test(cmd) ? false : exec(cmd, ...args);
    });
    await manager.goto(admin.url, {waitUntil:'domcontentloaded'});
    assert.equal(await manager.evaluate(() => typeof OpsDesk), 'object');
    assert.equal(await manager.locator('#opsDesk').count(), 1);
    // Use the embedded production script, independent of the fixture server.
    const codes = Object.keys(deliveryStates).filter(code => deliveryStates[code].notification);
    const labels = await manager.evaluate(keys => keys.map(key => Delivery.get(key).label), codes);
    assert.deepEqual(labels, codes.map(code => deliveryStates[code].label));
    const link = manager.locator('#openBoard');
    await manager.waitForFunction(() => !!document.querySelector('#openBoard[href^="http://127.0.0.1:"]'));
    assert.ok(await link.getAttribute('href') === board.url, 'wrong board destination');
    assert.equal(await link.getAttribute('target'), '_blank');
    const rel = (await link.getAttribute('rel')).split(/\s+/);
    assert.ok(rel.includes('noopener') && rel.includes('noreferrer'));
    await manager.locator('#copyBoard').click();
    assert.ok(await manager.evaluate(() => window.__boardCopy === document.querySelector('#openBoard').href),
      'copy action did not return the board link');
    [page] = await Promise.all([context.waitForEvent('page'), link.click()]);
  } else {
    page = await context.newPage();
    await page.goto(board.url, {waitUntil:'domcontentloaded'});
  }
  page.setDefaultTimeout(12000);
  const renderer = await surface(page);
  assert.ok(['webgl','canvas2d'].includes(renderer), 'no graphics backend');
  if (fallback) assert.equal(renderer, 'canvas2d');
  assert.ok(page.url() === board.origin + '/', 'fragment not removed');
  const contents = await page.evaluate(() =>
    JSON.stringify([document.documentElement.outerHTML, localStorage, sessionStorage, document.cookie]));
  assert.ok(!privateData(contents), 'private data in board page or browser storage');
  assert.equal(await page.evaluate(() => window.__boardQA.pulses), 0, 'replayed old traffic');
  if (dropFirst) {
    assert.ok(stats.streams >= 2, 'no reconnect after first stream failed');
    assert.ok(await page.evaluate(() => window.__boardQA.states.includes('offline')));
  }
  return {page, context, stats, renderer, async check() {
    await Promise.all(checks);
    assert.ok(checks.length >= 2 && stats.streams > 0, 'missing board API traffic');
    assert.deepEqual(errors, []);
  }};
}

async function exercise(browser, admin, board, data) {
  // Check privileges with the viewer's token only. Never send the admin
  // credential to the board, even from the test harness.
  assert.equal((await api(admin, '/api/projects', undefined, board.key)).status, 403);
  const linked = await viewer(browser, board, data, {admin});
  assert.equal(await linked.page.evaluate(() => typeof OpsDesk), 'undefined');
  assert.equal(await linked.page.locator('#opsDesk,script[src="/escalation.js"],link[href="/escalation.css"]').count(), 0);
  assert.equal(await linked.page.evaluate(() => typeof Delivery), 'undefined');
  assert.equal(await linked.page.locator('script[src="/delivery.js"]').count(), 0);
  const denied = await linked.page.evaluate(async key => {
    const res = await fetch('/api/projects', {headers:{Authorization:'Bearer ' + key}});
    return res.status;
  }, board.key);
  assert.ok([401,403,404].includes(denied), 'board exposed management routes');
  await linked.page.mouse.click(680,380);
  await linked.page.keyboard.press('Enter');
  assert.equal(linked.context.pages().length, 2);
  assert.equal(await surface(linked.page), linked.renderer);
  const id = await pulse(linked.page, data.send);
  data.unread(id);
  await pulse(linked.page, () => data.reply(id));
  await linked.check();
  assert.deepEqual(linked.stats.routes, ['r0>r1','r1>r0'], 'wrong forward or reverse route');
  console.log('PASS board link, isolated read-only popup, CLI send/reply', linked.renderer);
  await linked.context.close();

  const retry = await viewer(browser, board, data, {fallback:true, dropFirst:true});
  await pulse(retry.page, data.send);
  await retry.check();
  assert.deepEqual(retry.stats.routes, ['r0>r1']);
  console.log('PASS board reconnect and canvas2d fallback');
  await retry.context.close();

  const small = await viewer(browser, board, data, {reduced:true});
  const update = small.page.waitForResponse(async res =>
    new URL(res.url()).pathname === '/api/board/traffic' && !!(await res.json()).messages.length);
  data.send();
  await update;
  await small.page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))));
  assert.equal(await small.page.evaluate(() => window.__boardQA.pulses), 0, 'reduced motion pulses');
  await small.check();
  assert.deepEqual(small.stats.routes, ['r0>r1']);
  await ok(admin, '/api/stop', {});
  await state(small.page, 'offline');
  await surface(small.page, false);
  await small.context.close();
  console.log('PASS board 320x640, reduced motion and workbench shutdown');
}

async function main() {
  assert.ok(fs.existsSync(binary), 'Build hiai or set HIAI_QA_BIN to a local build');
  assert.ok(chrome, 'Set HIAI_QA_CHROME to a Chromium executable');
  const parent = fs.realpathSync(os.tmpdir());
  const home = fs.mkdtempSync(path.join(parent, 'hiai-board-test-'));
  const children = [];
  let browser;
  try {
    const env = environment(home);
    const admin = await service(env, ['ui','--all'], children);
    const data = await fixture(env, admin);
    const board = local((await ok(admin, '/api/board-link')).url);
    assert.ok(board.origin !== admin.origin && board.key !== admin.key, 'board must be isolated');
    browser = await chromium.launch({executablePath:chrome, headless:true, env, args:[
      '--disable-background-networking','--disable-sync','--no-first-run',
      '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1'
    ]});
    await exercise(browser, admin, board, data);
    const independent = await service(env, ['board'], children);
    const standalone = await viewer(browser, independent, data);
    assert.equal(await standalone.page.evaluate(() => typeof OpsDesk), 'undefined');
    assert.equal(await standalone.page.locator('#opsDesk').count(), 0);
    await pulse(standalone.page, data.send);
    await standalone.check();
    assert.deepEqual(standalone.stats.routes, ['r0>r1']);
    await standalone.context.close();
    console.log('PASS standalone hiai board with a fresh viewer');
  } finally {
    await browser?.close();
    for (const child of children) {
      if (child.exitCode !== null || child.signalCode || !child.pid) continue;
      const done = once(child, 'exit');
      child.kill();
      await done;
    }
    if (path.dirname(fs.realpathSync(home)) === parent && path.basename(home).startsWith('hiai-board-test-'))
      fs.rmSync(home, {recursive:true, force:true, maxRetries:3});
  }
}
main().catch(error => {
  let message = String(error.stack || error);
  for (const key of redactions) message = message.replaceAll(key, '[redacted]');
  console.error('FAIL board', message.slice(0, 1400));
  process.exitCode = 1;
});
