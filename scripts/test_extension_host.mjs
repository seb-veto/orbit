#!/usr/bin/env node
// Exercise the generated extension host's persistent-worker upgrade path.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import test from 'node:test';

const source = readFileSync(new URL('../app/src/extensions/host.js', import.meta.url), 'utf8');
const BASE = 'chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/';
const CURRENT = 'orbit_worker_1111111111111111.js';
const OLD = 'orbit_worker_0000000000000000.js';
const flush = () => new Promise((resolve) => setImmediate(resolve));
const plain = (value) => JSON.parse(JSON.stringify(value));

function harness({
  background = { service_worker: CURRENT, type: 'module' },
  registration = { scope: BASE, active: { scriptURL: BASE + OLD } },
  error = null,
  framed = false,
} = {}) {
  const queries = [];
  const registrations = [];
  const warnings = [];
  const browserMessages = [];
  const posted = [];
  let channel;
  class Channel {
    constructor() { channel = this; }
    postMessage(message) { posted.push(plain(message)); }
  }
  const window = {};
  window.top = framed ? {} : window;
  const sandbox = {
    window, URL, BroadcastChannel: Channel,
    localStorage: { getItem: () => null, setItem() {} },
    console: {
      warn: (...args) => warnings.push(args),
      debug: (message) => browserMessages.push(message),
    },
    chrome: { runtime: {
      getManifest: () => ({ background }),
      getURL: (path) => BASE + path,
      sendMessage: async () => {},
    } },
    navigator: { serviceWorker: {
      getRegistration: async (scope) => { queries.push(scope); return registration; },
      register: async (url, options) => {
        registrations.push({ url, options: plain(options) });
        if (error) throw error;
        return registration;
      },
    } },
  };
  vm.runInNewContext(source, sandbox);
  return { queries, registrations, warnings, browserMessages, posted, channel };
}

test('a stale legacy registration upgrades to the declared module worker without unregistering', async () => {
  const h = harness({ registration: { scope: BASE, active: { scriptURL: BASE + 'orbit_worker.js' } } });
  await flush();
  assert.deepEqual(h.queries, [BASE]);
  assert.deepEqual(h.registrations, [{
    url: BASE + CURRENT,
    options: { scope: BASE, type: 'module', updateViaCache: 'none' },
  }]);
  assert.equal(h.warnings.length, 0);
});

test('a previous hashed registration upgrades a nested classic worker with the root scope', async () => {
  const h = harness({ background: { service_worker: 'js/' + CURRENT } });
  await flush();
  assert.deepEqual(h.registrations, [{
    url: BASE + 'js/' + CURRENT,
    options: { scope: BASE, type: 'classic', updateViaCache: 'none' },
  }]);
});

test('current or already-pending workers and absent root registrations are left alone', async () => {
  for (const registration of [
    { scope: BASE, active: { scriptURL: BASE + CURRENT } },
    { scope: BASE, active: { scriptURL: BASE + OLD }, waiting: { scriptURL: BASE + CURRENT } },
    { scope: BASE, active: { scriptURL: BASE + OLD }, installing: { scriptURL: BASE + CURRENT } },
    { scope: BASE, waiting: { scriptURL: BASE + CURRENT } },
    { scope: BASE + 'other/', active: { scriptURL: BASE + OLD } },
    undefined,
  ]) {
    // Null represents the missing registration without selecting harness defaults.
    const h = harness({ registration: registration ?? null });
    await flush();
    assert.equal(h.registrations.length, 0);
    assert.equal(h.warnings.length, 0);
  }
});

test('vendor workers and workers outside this extension never trigger registration', async () => {
  for (const background of [
    undefined,
    { service_worker: 'vendor.js' },
    { service_worker: 'orbit_worker_custom.js' },
    { service_worker: 'https://example.com/' + CURRENT },
    { service_worker: 'chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/' + CURRENT },
    { service_worker: CURRENT + '?alternate=1' },
    { service_worker: CURRENT + '#alternate' },
  ]) {
    const h = harness({ background: background ?? null });
    await flush();
    assert.equal(h.queries.length, 0);
    assert.equal(h.registrations.length, 0);
  }
});

test('registration failure is reported without disabling the browser bridge', async () => {
  const error = new Error('Registration denied');
  const h = harness({ error });
  await flush();
  assert.equal(h.warnings.length, 1);
  assert.equal(h.warnings[0][1], error);
  assert.deepEqual(h.posted, [{ kind: 'hello' }]);
  h.channel.onmessage({ data: { kind: 'call', id: 'request', method: 'tabs.query', args: [{}] } });
  assert.deepEqual(h.posted.at(-1), { kind: 'ack', id: 'request' });
  assert.equal(h.browserMessages.length, 1);
  assert.match(h.browserMessages[0], /tabs\.query/);
});

test('a framed copy of the generated host cannot start registration', () => {
  assert.throws(() => harness({ framed: true }), /Not the host page/);
});
