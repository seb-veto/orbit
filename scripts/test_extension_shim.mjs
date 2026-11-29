#!/usr/bin/env node
// Exercise the real shim with native extension events and a controlled browser
// bridge. Run: node --test scripts/test_extension_shim.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { randomUUID } from 'node:crypto';
import vm from 'node:vm';
import test from 'node:test';

const source = readFileSync(new URL('../app/src/extensions/shim.js', import.meta.url), 'utf8');
const ID = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
const BASE = 'chrome-extension://' + ID + '/';
const PANEL = BASE + 'panel.html';
const tick = () => new Promise((resolve) => setTimeout(resolve, 8));
const plain = (value) => JSON.parse(JSON.stringify(value));

function event() {
  const listeners = new Set();
  return {
    addListener(listener) { listeners.add(listener); },
    removeListener(listener) { listeners.delete(listener); },
    hasListener(listener) { return listeners.has(listener); },
    hasListeners() { return listeners.size > 0; },
    emit(...args) { return [...listeners].map((listener) => listener(...args)); },
  };
}
function context(tabId = 11, documentId = 'panel-document', documentUrl = PANEL) {
  return {
    contextId: 'context-' + tabId, contextType: 'TAB', documentId, documentUrl,
    documentOrigin: BASE.slice(0, -1), frameId: 0, tabId, windowId: -1, incognito: false,
  };
}
function sender(overrides = {}) {
  return {
    id: ID, url: PANEL, origin: BASE.slice(0, -1), frameId: 0,
    documentId: 'panel-document', tab: { id: 11, url: PANEL, windowId: -1 },
    ...overrides,
  };
}
function harness({
  contexts = [context()],
  known = [{ contextType: 'SIDE_PANEL', nativeTabId: 11, documentUrl: PANEL, windowId: 7 }],
  lookupGate = null,
  bridgeError = null,
  pendingLookups = 0,
  sidePanel = null,
  bridgeReply = null,
  globals = {},
} = {}) {
  const calls = [];
  const nativeQueries = [];
  const errors = [];
  const native = {
    onMessage: event(), onMessageExternal: event(),
    onConnect: event(), onConnectExternal: event(),
  };
  const runtime = {
    ...native, id: ID,
    getManifest: () => ({ version: '1' }),
    getURL: (path) => BASE + path,
    getContexts: async (filter) => {
      nativeQueries.push(plain(filter));
      return contexts.filter((item) =>
        (!filter.documentIds || filter.documentIds.includes(item.documentId)) &&
        (!filter.tabIds || filter.tabIds.includes(item.tabId)) &&
        (!filter.contextTypes || filter.contextTypes.includes(item.contextType)),
      );
    },
  };
  class Channel {
    constructor() { this.onmessage = null; }
    postMessage(message) {
      if (message.kind !== 'call') return;
      calls.push(plain(message));
      queueMicrotask(async () => {
        let value;
        let error = null;
        try {
          if (message.method === 'runtime.contexts') value = known;
          else if (message.method === 'runtime.senderContext') {
            if (lookupGate) await lookupGate;
            if (bridgeError) throw new Error(bridgeError);
            const [request] = message.args;
            if (pendingLookups > 0) {
              pendingLookups--;
              value = { pending: true };
            } else {
              value = known.find((item) =>
                item.nativeTabId === request.tabId && item.documentUrl === request.topLevelUrl,
              ) ?? null;
            }
          } else if (bridgeReply) value = await bridgeReply(message.method, message.args);
          else throw new Error('Unexpected method ' + message.method);
        } catch (caught) { error = caught.message; }
        this.onmessage?.({ data: { kind: 'reply', id: message.id, value, error } });
      });
    }
  }
  const chrome = { runtime, ...(sidePanel ? { sidePanel } : {}) };
  vm.runInNewContext(source, {
    chrome, BroadcastChannel: Channel, crypto: { randomUUID },
    setTimeout, clearTimeout,
    setInterval: (...args) => { const timer = setInterval(...args); timer.unref(); return timer; },
    clearInterval,
    console: { error: (...args) => errors.push(args) },
    ...globals,
  });
  return { chrome, native, calls, nativeQueries, errors };
}
function port(from) {
  const messages = event();
  const disconnections = event();
  const sent = [];
  let disconnects = 0;
  const instance = {
    name: 'panel-port', sender: from, onMessage: messages, onDisconnect: disconnections,
    postMessage(message) { assert.equal(this, instance); sent.push(message); },
    disconnect() { assert.equal(this, instance); disconnects++; },
  };
  return { instance, messages, disconnections, sent, disconnects: () => disconnects };
}

test('a replacement service worker activates while installation waits for skipWaiting', async () => {
  const listeners = new Map();
  let calls = 0;
  let activate;
  const activation = new Promise((resolve) => { activate = resolve; });
  harness({ globals: {
    skipWaiting() {
      assert.equal(typeof this.addEventListener, 'function');
      calls++;
      return activation;
    },
    addEventListener(name, listener) { listeners.set(name, listener); },
  } });
  assert.deepEqual([...listeners.keys()], ['install']);
  assert.equal(calls, 0, 'activation starts in the install event');
  let lifetime;
  listeners.get('install')({ waitUntil(promise) { lifetime = promise; } });
  assert.equal(calls, 1);
  assert.equal(lifetime, activation, 'the install event waits for the native activation promise');
  activate();
  await lifetime;
});

test('ordinary extension pages do not register worker lifecycle listeners', () => {
  harness({ globals: {
    addEventListener() { assert.fail('a page has no skipWaiting capability'); },
  } });
});

test('a real panel sender has no tab, retains identity, and can answer synchronously', async () => {
  const h = harness();
  const original = sender();
  const responses = [];
  let seen;
  h.chrome.runtime.onMessage.addListener((message, from, reply) => {
    seen = from; reply({ ok: message.ping });
  });
  assert.equal(h.native.onMessage.emit({ ping: true }, original, (r) => responses.push(r)).at(-1), true);
  await tick();
  assert.equal(seen.tab, undefined);
  for (const key of ['id', 'url', 'origin', 'frameId', 'documentId']) assert.equal(seen[key], original[key]);
  assert.equal(original.tab.id, 11);
  assert.deepEqual(plain(responses), [{ ok: true }]);
  assert.deepEqual(h.nativeQueries, [{ documentIds: ['panel-document'] }]);
});

test('ordinary extension tab with identical URL is not promoted to a panel', async () => {
  const h = harness({ contexts: [context(22, 'ordinary-document')] });
  const original = sender({ documentId: 'ordinary-document', tab: { id: 22, url: PANEL } });
  let seen;
  h.chrome.runtime.onMessage.addListener((_, from) => { seen = from; });
  h.native.onMessage.emit({}, original, () => assert.fail('unhandled message must not respond'));
  await tick();
  assert.equal(seen, original);
  assert.equal(h.calls.length, 1);
});

test('content scripts, missing metadata, and foreign extensions retain native synchronous delivery', async () => {
  for (const original of [
    sender({ url: 'https://example.test/', tab: { id: 11, url: 'https://example.test/' } }),
    sender({ id: 'other-extension' }),
    sender({ documentId: undefined }),
    sender({ frameId: 1 }),
    sender({ tab: undefined }),
  ]) {
    const h = harness();
    let seen;
    h.chrome.runtime.onMessage.addListener((_, from) => { seen = from; return false; });
    assert.equal(h.native.onMessage.emit({}, original, () => {}).at(-1), false);
    assert.equal(seen, original);
    assert.equal(h.calls.length, 0);
    assert.equal(h.nativeQueries.length, 0);
  }
});

test('missing or stale native document identity fails closed before browser lookup', async () => {
  for (const contexts of [[], [context(11, 'new-document')], [context(12)], [{ ...context(), frameId: 1 }]]) {
    const h = harness({ contexts });
    const original = sender();
    let seen;
    h.chrome.runtime.onMessage.addListener((_, from) => { seen = from; });
    h.native.onMessage.emit({}, original, () => {});
    await tick();
    assert.equal(seen, original);
    assert.equal(h.calls.length, 0);
  }
});

test('bridge error leaves native tab metadata intact', async () => {
  const h = harness({ bridgeError: 'view closed' });
  const original = sender();
  let seen;
  h.chrome.runtime.onMessage.addListener((_, from) => { seen = from; });
  h.native.onMessage.emit({}, original, () => {});
  await tick();
  assert.equal(seen, original);
});

test('an external iframe in the real panel is normalized without changing its origin', async () => {
  const h = harness();
  const original = sender({
    id: undefined, url: 'https://claude.ai/cic/iframe', origin: 'https://claude.ai',
    frameId: 3, documentId: 'child-document',
  });
  let seen;
  h.chrome.runtime.onMessageExternal.addListener((_, from, reply) => { seen = from; reply('account'); });
  const replies = [];
  h.native.onMessageExternal.emit({}, original, (r) => replies.push(r));
  await tick();
  assert.equal(seen.tab, undefined);
  assert.equal(seen.origin, 'https://claude.ai');
  assert.equal(seen.url, original.url);
  assert.equal(seen.id, undefined);
  assert.equal(seen.frameId, 3);
  assert.equal(seen.documentId, 'child-document');
  assert.deepEqual(replies, ['account']);
  assert.deepEqual(h.nativeQueries, [{ tabIds: [11] }]);
});

test('ordinary Claude page and same-URL extension tab iframe are not privileged panels', async () => {
  const webpage = sender({
    id: undefined, url: 'https://claude.ai/', origin: 'https://claude.ai',
    tab: { id: 11, url: 'https://claude.ai/' }, frameId: 0,
  });
  const h = harness();
  let seen;
  h.chrome.runtime.onMessageExternal.addListener((_, from) => { seen = from; return false; });
  assert.equal(h.native.onMessageExternal.emit({}, webpage, () => {})[0], false);
  assert.equal(seen, webpage);
  assert.equal(h.calls.length, 0);

  const ordinary = sender({
    id: undefined, url: 'https://claude.ai/cic/iframe', origin: 'https://claude.ai',
    frameId: 2, documentId: 'ordinary-child', tab: { id: 22, url: PANEL },
  });
  const other = harness({ contexts: [context(22, 'ordinary-document')] });
  other.chrome.runtime.onMessageExternal.addListener((_, from) => { seen = from; });
  other.native.onMessageExternal.emit({}, ordinary, () => {});
  await tick();
  assert.equal(seen, ordinary);
});

test('true preserves async callbacks; an unrelated listener does not steal the response', async () => {
  const h = harness();
  const replies = [];
  h.chrome.runtime.onMessage.addListener(() => undefined);
  h.chrome.runtime.onMessage.addListener((_, from, reply) => {
    assert.equal(from.tab, undefined);
    setTimeout(() => reply('real-response'), 1);
    return true;
  });
  h.native.onMessage.emit({}, sender(), (reply) => replies.push(reply));
  await tick();
  assert.deepEqual(replies, ['real-response']);
  assert.equal(h.calls.length, 1, 'simultaneous listeners share only the in-flight identity check');
});

test('false does not accidentally authorize a late callback', async () => {
  const h = harness();
  const replies = [];
  h.chrome.runtime.onMessage.addListener((_, from, reply) => {
    setTimeout(() => reply('too-late'), 1);
    return false;
  });
  h.native.onMessage.emit({}, sender(), (reply) => replies.push(reply));
  await tick();
  assert.deepEqual(replies, []);
});

test('Promise-returning listener and listener removal keep their behavior', async () => {
  const h = harness();
  const replies = [];
  const removed = () => assert.fail('removed callback');
  const active = async () => 'promised-response';
  h.chrome.runtime.onMessage.addListener(removed);
  assert.equal(h.chrome.runtime.onMessage.hasListener(removed), true);
  h.chrome.runtime.onMessage.removeListener(removed);
  assert.equal(h.chrome.runtime.onMessage.hasListener(removed), false);
  h.chrome.runtime.onMessage.addListener(active);
  h.native.onMessage.emit({}, sender(), (reply) => replies.push(reply));
  await tick();
  assert.deepEqual(replies, ['promised-response']);
});

test('ports retain messages and disconnect error while sender verification is pending', async () => {
  let finishLookup;
  const h = harness({ lookupGate: new Promise((resolve) => { finishLookup = resolve; }) });
  const p = port(sender());
  const received = [];
  let seen;
  h.chrome.runtime.onConnect.addListener((connected) => {
    seen = connected;
    connected.postMessage('ready');
    connected.onMessage.addListener((message, connection) => {
      assert.equal(connection, connected); received.push(message);
    });
    connected.onDisconnect.addListener((connection) => {
      assert.equal(connection, connected);
      received.push('disconnect:' + h.chrome.runtime.lastError.message);
    });
  });
  h.native.onConnect.emit(p.instance);
  p.messages.emit('one', p.instance);
  p.messages.emit('two', p.instance);
  h.chrome.runtime.lastError = { message: 'closed-before-ready' };
  p.disconnections.emit(p.instance);
  delete h.chrome.runtime.lastError;
  finishLookup();
  await tick();
  assert.equal(seen.sender.tab, undefined);
  assert.equal(seen.name, 'panel-port');
  assert.deepEqual(p.sent, ['ready']);
  assert.deepEqual(received, ['one', 'two', 'disconnect:closed-before-ready']);
  assert.equal(h.chrome.runtime.lastError, undefined);
});

test('multiple connect listeners share one exposed port and local disconnect drops queued input', async () => {
  const h = harness();
  const p = port(sender());
  const seen = [];
  const forbidden = () => assert.fail('queued input after local disconnect');
  h.chrome.runtime.onConnect.addListener((connection) => {
    seen.push(connection);
    connection.onMessage.addListener(forbidden);
    connection.onMessage.removeListener(forbidden);
    assert.equal(connection.onMessage.hasListener(forbidden), false);
  });
  h.chrome.runtime.onConnect.addListener((connection) => {
    seen.push(connection);
    connection.onMessage.addListener(forbidden);
    connection.disconnect();
  });
  h.native.onConnect.emit(p.instance);
  p.messages.emit('queued', p.instance);
  await tick();
  assert.equal(seen[0], seen[1]);
  assert.equal(p.disconnects(), 1);
});

test('external panel ports are normalized; normal web ports retain native identity', async () => {
  const h = harness();
  const child = sender({
    id: undefined, url: 'https://claude.ai/cic/iframe', origin: 'https://claude.ai',
    frameId: 2, documentId: 'child-document',
  });
  const p = port(child);
  let seen;
  h.chrome.runtime.onConnectExternal.addListener((connection) => { seen = connection; });
  h.native.onConnectExternal.emit(p.instance);
  await tick();
  assert.equal(seen.sender.tab, undefined);
  seen.disconnect();

  const ordinary = port(sender({
    id: undefined, url: 'https://claude.ai/', tab: { id: 31, url: 'https://claude.ai/' },
  }));
  h.native.onConnectExternal.emit(ordinary.instance);
  assert.equal(seen, ordinary.instance);
});

test('getContexts maps only the owned native tab, preserving document identity and applying filters after mapping', async () => {
  const h = harness({ contexts: [context(), context(22, 'ordinary-document')] });
  const runtime = h.chrome.runtime;
  const all = await runtime.getContexts({});
  assert.equal(all.length, 2);
  assert.deepEqual(plain(all[0]), { ...context(), contextType: 'SIDE_PANEL', tabId: -1, windowId: 7 });
  assert.deepEqual(plain(all[1]), context(22, 'ordinary-document'));
  const panels = await runtime.getContexts({
    contextTypes: ['SIDE_PANEL'], windowIds: [7], documentIds: ['panel-document'],
    contextIds: ['context-11'], tabIds: [-1], frameIds: [0],
    documentUrls: [PANEL], documentOrigins: [BASE.slice(0, -1)], incognito: false,
  });
  assert.equal(panels.length, 1);
  assert.equal(panels[0].documentId, 'panel-document');
  assert.equal((await runtime.getContexts({ windowIds: [-1], contextTypes: ['SIDE_PANEL'] })).length, 0);
  assert.equal((await runtime.getContexts({ contextTypes: [] })).length, 0);
  assert.equal((await runtime.getContexts({ incognito: true })).length, 0);
});

test('browser event messages never reach application listeners', async () => {
  const h = harness();
  h.chrome.runtime.onMessage.addListener(() => assert.fail('bridge event leaked'));
  h.native.onMessage.emit(
    { __orbit: 'event', name: 'tabs.onActivated', args: [] },
    { url: BASE + 'orbit_bridge/host.html' }, () => {},
  );
  assert.equal(h.calls.length, 0);
});

test('a newly registered panel waits for its native tab mapping before delivery', { timeout: 2000 }, async () => {
  const h = harness({ pendingLookups: 2 });
  const original = sender();
  const received = new Promise((resolve) => {
    h.chrome.runtime.onMessage.addListener((_, from) => { resolve(from); });
  });
  h.native.onMessage.emit({}, original, () => {});
  const seen = await received;
  assert.equal(seen.tab, undefined);
  assert.equal(h.calls.length, 3);
  assert.equal(h.nativeQueries.length, 3, 'native document proof is rechecked after each wait');
});

test('a panel whose mapping never arrives fails closed after the bounded retries', { timeout: 2000 }, async () => {
  const h = harness({ pendingLookups: Infinity });
  const original = sender();
  const received = new Promise((resolve) => {
    h.chrome.runtime.onMessage.addListener((_, from) => { resolve(from); });
  });
  h.native.onMessage.emit({}, original, () => {});
  const seen = await received;
  assert.equal(seen, original);
  assert.equal(seen.tab.id, 11);
  assert.equal(h.calls.length, 11, 'one initial lookup plus ten retries');
});

test('a document replaced during pending lookup cannot inherit panel privileges', { timeout: 2000 }, async () => {
  const contexts = [context()];
  const h = harness({ contexts, pendingLookups: 1 });
  const original = sender();
  const received = new Promise((resolve) => {
    h.chrome.runtime.onMessage.addListener((_, from) => { resolve(from); });
  });
  h.native.onMessage.emit({}, original, () => {});
  setTimeout(() => { contexts[0] = context(11, 'replacement-document'); }, 0);
  const seen = await received;
  assert.equal(seen, original);
  assert.equal(h.calls.length, 1, 'stop before another bridge call once native identity is gone');
});


test('side panel open waits for preceding native validation and browser configuration', async () => {
  let finishNative;
  let finishForward;
  const nativeGate = new Promise((resolve) => { finishNative = resolve; });
  const forwardGate = new Promise((resolve) => { finishForward = resolve; });
  const options = { tabId: 21, path: 'panel.html?tabId=21', enabled: true };
  let nativeStarted = false;
  let nativeValidated = false;
  let configured = false;
  const h = harness({
    sidePanel: {
      async setOptions(value) {
        assert.equal(this, h.chrome.sidePanel);
        assert.deepEqual(value, options);
        nativeStarted = true;
        await nativeGate;
        nativeValidated = true;
      },
    },
    async bridgeReply(method, args) {
      if (method === 'sidePanel.setOptions') {
        assert.equal(nativeValidated, true, 'native validation must succeed before forwarding');
        assert.deepEqual(plain(args), [options]);
        await forwardGate;
        configured = true;
        return null;
      }
      assert.equal(method, 'sidePanel.open');
      assert.equal(configured, true, 'the browser must know the path before opening');
      assert.deepEqual(plain(args), [{ tabId: 21 }]);
      return 'opened';
    },
  });
  // Claude invokes these consecutively without awaiting setOptions.
  const setting = h.chrome.sidePanel.setOptions(options);
  const opening = h.chrome.sidePanel.open({ tabId: 21 });
  opening.catch(() => {});
  try {
    await tick();
    assert.equal(nativeStarted, true);
    assert.deepEqual(h.calls, [], 'open must not overtake pending native validation');
    finishNative();
    await tick();
    assert.deepEqual(h.calls.map((call) => call.method), ['sidePanel.setOptions'],
      'open must also wait for the browser to accept configuration');
    finishForward();
    await setting;
    assert.equal(await opening, 'opened');
    assert.deepEqual(h.calls.map((call) => call.method), ['sidePanel.setOptions', 'sidePanel.open']);
  } finally {
    finishNative();
    finishForward();
    await Promise.allSettled([setting, opening]);
  }
});

test('side panel configuration errors reach callers without poisoning later requests', async () => {
  const nativeError = new Error('native validation failed');
  const nativePaths = [];
  let path;
  const h = harness({
    sidePanel: {
      async setOptions(options) {
        nativePaths.push(options.path);
        if (options.path === 'native-invalid.html') throw nativeError;
      },
    },
    async bridgeReply(method, args) {
      if (method === 'sidePanel.setOptions') {
        if (args[0].path === 'bridge-invalid.html') throw new Error('browser rejected configuration');
        path = args[0].path;
        return null;
      }
      assert.equal(method, 'sidePanel.open');
      assert.equal(path, 'valid.html');
      return 'opened';
    },
  });
  const nativeFailure = h.chrome.sidePanel.setOptions({ tabId: 21, path: 'native-invalid.html' });
  const bridgeFailure = h.chrome.sidePanel.setOptions({ tabId: 21, path: 'bridge-invalid.html' });
  const success = h.chrome.sidePanel.setOptions({ tabId: 21, path: 'valid.html' });
  const opening = h.chrome.sidePanel.open({ tabId: 21 });
  await Promise.all([
    assert.rejects(nativeFailure, (error) => error === nativeError),
    assert.rejects(bridgeFailure, /browser rejected configuration/),
    success,
    opening.then((value) => assert.equal(value, 'opened')),
  ]);
  assert.deepEqual(nativePaths, ['native-invalid.html', 'bridge-invalid.html', 'valid.html']);
  assert.deepEqual(h.calls.map((call) => [call.method, call.args[0]?.path]), [
    ['sidePanel.setOptions', 'bridge-invalid.html'],
    ['sidePanel.setOptions', 'valid.html'],
    ['sidePanel.open', undefined],
  ]);
});
