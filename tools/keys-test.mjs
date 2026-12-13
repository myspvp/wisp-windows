// Checks src/keys.js (the Mac's password filling) in a hidden Edge with a stand-in for the program.
// node tools/keys-test.mjs
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import assert from 'node:assert/strict';

const source = fs.readFileSync(new URL('../src/keys.js', import.meta.url), 'utf8');
const profile = fs.mkdtempSync(path.join(os.tmpdir(), 'wisp-keys-'));
const edge = spawn('C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${profile}`, 'about:blank'], { stdio: 'ignore' });
const wait = (ms) => new Promise((done) => setTimeout(done, ms));

let port;
for (let i = 0; i < 100 && !port; i++) {
  await wait(100);
  try { port = fs.readFileSync(path.join(profile, 'DevToolsActivePort'), 'utf8').split('\n')[0]; } catch {}
}
const page = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).find((t) => t.type === 'page');
const socket = new WebSocket(page.webSocketDebuggerUrl);
await new Promise((done) => (socket.onopen = done));
let id = 0;
const replies = new Map();
socket.onmessage = (e) => { const m = JSON.parse(e.data); replies.get(m.id)?.(m); };
const send = (method, params) => new Promise((done) => { replies.set(++id, done); socket.send(JSON.stringify({ id, method, params })); });
const run = async (expression) => {
  const { result } = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
  assert(!result.exceptionDetails, JSON.stringify(result.exceptionDetails));
  return result.result.value;
};

// A fresh page with `html`, the script on it, and `saved` as what the program knows for the site.
const load = async (html, saved, protocol = 'https:') => {
  await send('Page.navigate', { url: 'about:blank' });
  await wait(200);
  await run(`document.body.innerHTML = ${JSON.stringify(html)};
    window.asked = [];
    addEventListener('submit', (e) => e.preventDefault());
    const saved = ${JSON.stringify(saved)};
    const webkit = { messageHandlers: { wispKeys: { postMessage: async (text) => {
      const m = JSON.parse(text); asked.push(m);
      if (m.k !== 'want' || !saved) return null;
      const mine = [saved].flat().filter((a) => !m.user || m.user === a.user);
      return !mine.length ? null : JSON.stringify(mine.length > 1 ? { users: mine.map((a) => a.user) } : mine[0]);
    } } } };
    new Function('location', 'webkit', ${JSON.stringify(source)})({ protocol: ${JSON.stringify(protocol)} }, webkit);`);
  await wait(100);
};
const values = () => run(`[...document.querySelectorAll('input')].map((e) => e.value)`);
const saves = () => run(`asked.filter((m) => m.k === 'save')`);
const type = (selector, value) => run(`{ const e = document.querySelector('${selector}'); e.value = ${JSON.stringify(value)}; e.dispatchEvent(new Event('change', { bubbles: true })); }`);
const click = async (selector) => { await run(`document.querySelector('${selector}').click()`); await wait(50); };

const form = '<form><input name="u" type="text"><input name="p" type="password"><button type="button" id="eye">Göster</button><button id="go">Giriş yap</button></form>';
const account = { user: 'ali', password: 'gizli1' };
try {
  await load(form, account);
  assert.deepEqual(await values(), ['ali', 'gizli1'], 'a saved sign-in is filled');
  await type('[name=u]', 'veli');
  await wait(50);
  assert.deepEqual(await values(), ['veli', ''], 'another name takes our password out');

  await load(form, null);
  await type('[name=u]', 'veli');
  await type('[name=p]', 'yeni2');
  await click('#eye');
  assert.deepEqual(await saves(), [], 'showing the password saves nothing');
  await click('#go');
  assert.deepEqual(await saves(), [{ k: 'save', user: 'veli', password: 'yeni2' }], 'signing in asks to save, once');

  await load(form, account);
  await type('[name=p]', 'elle');
  await type('[name=u]', 'ali');
  await wait(50);
  assert.deepEqual(await values(), ['ali', 'elle'], 'what the user typed stays');

  await load('<div id="later"></div>', account);
  await run(`document.querySelector('#later').innerHTML = ${JSON.stringify(form)}`);
  await wait(600);
  assert.deepEqual(await values(), ['ali', 'gizli1'], 'a box that appears later is filled');

  await load('<input name="identifier" type="email" autocomplete="username webauthn"><input type="email" id="news">', account);
  assert.deepEqual(await values(), ['ali', ''], 'the name is filled where a sign-in asks it first, not in other e-mail boxes');

  // Two accounts: nothing is filled until one is chosen from the list under the box (a real click: the list
  // is out of the page's reach).
  const two = [account, { user: 'veli', password: 'yeni2' }];
  const choose = async (selector, row) => {
    const [x, y] = await run(`(() => { const r = document.querySelector('${selector}').getBoundingClientRect(); return [r.left + 20, r.bottom + 9 + 36 * ${row} + 18]; })()`);
    for (const type of ['mousePressed', 'mouseReleased']) await send('Input.dispatchMouseEvent', { type, x, y, button: 'left', clickCount: 1 });
    await wait(100);
  };
  await load(form, two);
  assert.deepEqual(await values(), ['', ''], 'with two accounts nothing is filled by itself');
  await choose('[name=u]', 1);
  assert.deepEqual(await values(), ['veli', 'yeni2'], 'the chosen account is filled');

  await load('<input name="identifier" type="email" autocomplete="username">', two);
  await choose('input', 0);
  assert.deepEqual(await values(), ['ali'], 'the chosen name is filled on a name-only step');

  await load(form, account, 'http:');
  assert.deepEqual([await values(), await run('asked')], [['', ''], []], 'nothing happens without https');
  console.log('keys.js: all checks passed');
} finally {
  await send('Browser.close');
  await wait(500);
  edge.kill();
  fs.rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
