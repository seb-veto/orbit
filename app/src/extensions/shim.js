// Runs first in every page and the service worker of an installed extension.
//
// Orbit's tabs are Chromium's real pages, so most of the extension APIs work on
// them untouched. What Chromium cannot do is list them, or find "the current
// window": those go through its tab strip, and Orbit has none. This fills that
// gap with the browser's own state, reached through the extension's hidden
// host page (see host.js).
(() => {
  const chrome = globalThis.chrome;
  if (globalThis.__orbitBridge || !chrome?.runtime?.getManifest) return;
  globalThis.__orbitBridge = true;

  // A changed bridge has a new generated worker URL. Activate that worker
  // during installation: restored extension pages can otherwise keep the
  // previous registration active and route messages to its old bridge.
  if (typeof globalThis.skipWaiting === 'function' && typeof globalThis.addEventListener === 'function') {
    const skipWaiting = globalThis.skipWaiting.bind(globalThis);
    globalThis.addEventListener('install', (event) => event.waitUntil(skipWaiting()));
  }

  // Taken now: hardened extensions (MetaMask's LavaMoat) take globals away
  // once they start.
  const setInterval = globalThis.setInterval.bind(globalThis);
  const clearInterval = globalThis.clearInterval.bind(globalThis);
  const setTimeout = globalThis.setTimeout.bind(globalThis);
  const clearTimeout = globalThis.clearTimeout.bind(globalThis);
  const location = globalThis.location;
  const Set = globalThis.Set;

  const define = (object, name, value) => {
    try {
      Object.defineProperty(object, name, { value, configurable: true, writable: true });
    } catch {
      object[name] = value;
    }
  };

  // Chromium forgets extensions loaded at launch, so it tells each one it was
  // just installed every time Orbit starts, and many then open their welcome
  // page again. The version that was here last launch is kept in the
  // extension's own cache storage: a reinstall of it is Chrome's silence, and
  // of another version an update.
  const installed = chrome.runtime.onInstalled;
  if (typeof installed?.addListener === 'function' && globalThis.caches) {
    const version = chrome.runtime.getManifest().version;
    const MARK = 'https://orbit.invalid/installed-version';
    // What the cache and the mark were called while the browser was Bark:
    // read once, so an extension from then is not told it is new.
    const OLD_CACHE = 'bark';
    const OLD_MARK = 'https://bark.invalid/installed-version';
    const before = caches
      .open('orbit')
      .then(async (cache) => {
        const had =
          (await cache.match(MARK)) ??
          (await caches.match(OLD_MARK, { cacheName: OLD_CACHE }).catch(() => undefined));
        const known = had ? await had.text() : null;
        await cache.put(MARK, new Response(version));
        // Only once the new mark is there: the worker and a page may both be
        // at this for the first time.
        caches.delete(OLD_CACHE).catch(() => {});
        return known;
      })
      .catch(() => null);
    const relays = new WeakMap();
    const relayFor = (listener) => {
      if (typeof listener !== 'function') return listener;
      if (!relays.has(listener)) {
        relays.set(listener, (details) => {
          if (details?.reason !== 'install') return listener(details);
          before.then((known) => {
            if (known === null) listener(details);
            else if (known !== version) listener({ ...details, reason: 'update', previousVersion: known });
          });
        });
      }
      return relays.get(listener);
    };
    for (const name of ['addListener', 'removeListener', 'hasListener']) {
      const original = installed[name].bind(installed);
      define(installed, name, (listener) => original(relayFor(listener)));
    }
  }

  // Talking to the browser. Calls are repeated until the host page has them:
  // at startup the service worker can run before the page is up.
  const channel = new BroadcastChannel('orbit-bridge');
  const prefix = crypto.randomUUID();
  const pending = new Map();
  let nextCall = 0;
  const events = new Map();

  channel.onmessage = ({ data }) => {
    if (data.kind === 'hello') {
      for (const name of events.keys()) channel.postMessage({ kind: 'listen', name });
      return;
    }
    const call = pending.get(data.id);
    if (!call) return;
    if (data.kind === 'ack') {
      clearInterval(call.resend);
    } else if (data.kind === 'reply') {
      pending.delete(data.id);
      clearInterval(call.resend);
      clearTimeout(call.timeout);
      clearInterval(call.awake);
      data.error ? call.reject(new Error(data.error)) : call.resolve(data.value);
    }
  };

  // A patient call waits on the user, who may take a while, and whose answer
  // would otherwise find the service worker asleep.
  const call = (method, args, { patient = false } = {}) =>
    new Promise((resolve, reject) => {
      const id = `${prefix}:${++nextCall}`;
      const message = { kind: 'call', id, method, args };
      const resend = setInterval(() => channel.postMessage(message), 200);
      const timeout = patient
        ? null
        : setTimeout(() => {
            pending.delete(id);
            clearInterval(resend);
            reject(new Error(`The browser did not answer ${method}`));
          }, 30000);
      const awake = patient
        ? setInterval(() => chrome.runtime.getPlatformInfo(() => {}), 20000)
        : null;
      pending.set(id, { resolve, reject, resend, timeout, awake });
      channel.postMessage(message);
    });

  const failWith = (callback) => (error) => {
    define(chrome.runtime, 'lastError', { message: error.message });
    try {
      callback();
    } finally {
      delete chrome.runtime.lastError;
    }
  };

  // Extensions call these with a callback or for a promise.
  const api = (object, name, run) => {
    if (!object) return;
    define(object, name, (...args) => {
      const callback = typeof args.at(-1) === 'function' ? args.pop() : null;
      const result = Promise.resolve().then(() => run(...args));
      if (!callback) return result;
      result.then(callback, failWith(callback));
    });
  };

  class OrbitEvent {
    listeners = new Set();
    constructor(name) {
      this.name = name;
    }
    addListener(listener) {
      this.listeners.add(listener);
      channel.postMessage({ kind: 'listen', name: this.name });
    }
    removeListener(listener) {
      this.listeners.delete(listener);
    }
    hasListener(listener) {
      return this.listeners.has(listener);
    }
    hasListeners() {
      return this.listeners.size > 0;
    }
  }

  const event = (object, property, name) => {
    if (!object) return;
    const orbitEvent = new OrbitEvent(name);
    events.set(name, orbitEvent);
    define(object, property, orbitEvent);
  };

  // A native CEF view is an ordinary tab to Chromium, including a browser-owned
  // popup or side panel. A sender from one must have Chrome's panel semantics.
  // URL alone cannot establish that: an ordinary extension tab can load the
  // same URL. Check the native document, then ask the browser which view owns it.
  const nativeContexts = chrome.runtime.getContexts?.bind(chrome.runtime);
  const extensionOrigin = chrome.runtime.getURL('');
  const candidateSender = (sender, external) => {
    if (
      !nativeContexts ||
      !Number.isInteger(sender?.tab?.id) ||
      typeof sender.documentId !== 'string' || !sender.documentId ||
      typeof sender.tab.url !== 'string' || !sender.tab.url.startsWith(extensionOrigin)
    ) return false;
    if (external) {
      return sender.id === undefined && sender.frameId > 0 &&
        typeof sender.url === 'string' && /^https?:\/\//.test(sender.url);
    }
    return sender.id === chrome.runtime.id && sender.frameId === 0 &&
      sender.url === sender.tab.url;
  };
  const senderLookups = new Map();
  const normalizedSender = (sender, external) => {
    const key = JSON.stringify([external, sender.documentId, sender.tab.id, sender.url, sender.tab.url]);
    if (!senderLookups.has(key)) {
      const lookup = (async () => {
        const filter = external ? { tabIds: [sender.tab.id] } : { documentIds: [sender.documentId] };
        let context;
        // A newly opened panel can speak before the browser has learned its
        // Chromium tab ID. Retry only that explicit pending state, at most
        // ten times over 500 ms; a mismatch or closed document fails closed.
        for (let attempt = 0; attempt <= 10; attempt++) {
          const native = await nativeContexts(filter);
          const present = native.some((context) =>
            context.tabId === sender.tab.id && context.frameId === 0 &&
            context.documentUrl === sender.tab.url &&
            (external || context.documentId === sender.documentId),
          );
          if (!present) return sender;
          context = await call('runtime.senderContext', [{
            documentId: sender.documentId, tabId: sender.tab.id,
            url: sender.url, topLevelUrl: sender.tab.url,
          }]);
          if (context?.pending !== true) break;
          if (attempt === 10) return sender;
          await new Promise((resolve) => setTimeout(resolve, 50));
        }
        if (!['SIDE_PANEL', 'POPUP'].includes(context?.contextType)) return sender;
        const normalized = { ...sender };
        delete normalized.tab;
        return normalized;
      })().catch(() => sender);
      senderLookups.set(key, lookup);
      lookup.finally(() => senderLookups.delete(key));
    }
    return senderLookups.get(key);
  };

  // Keep the native registration for each listener. Making every listener async
  // would let an unrelated Promise<undefined> win the response race. Only the
  // sender lookup needs a keepalive; a listener that declines to respond must
  // not manufacture a response, and a literal true still keeps its callback.
  const reportListenerError = (error) => console.error('Extension listener failed:', error);
  const messageEvent = (native, external, skip) => {
    if (!native) return;
    const wrapped = new WeakMap();
    const wrap = (listener) => {
      if (typeof listener !== 'function') return listener;
      if (!wrapped.has(listener)) {
        wrapped.set(listener, (message, sender, respond) => {
          if (skip?.(message, sender)) return undefined;
          if (!candidateSender(sender, external)) return listener(message, sender, respond);
          normalizedSender(sender, external).then((normalized) => {
            let synchronous = true;
            let asynchronous = false;
            const reply = (...args) => {
              if (synchronous || asynchronous) respond(...args);
            };
            try {
              const result = listener(message, normalized, reply);
              asynchronous = result === true;
              if (result && typeof result.then === 'function') {
                asynchronous = true;
                Promise.resolve(result).then(reply, reportListenerError);
              }
            } catch (error) {
              reportListenerError(error);
            } finally {
              synchronous = false;
            }
          });
          return true;
        });
      }
      return wrapped.get(listener);
    };
    return {
      addListener: (listener) => native.addListener(wrap(listener)),
      removeListener: (listener) => native.removeListener(wrap(listener)),
      hasListener: (listener) => native.hasListener(wrap(listener)),
      hasListeners: () => native.hasListeners(),
    };
  };

  // Port messages can arrive while its sender is being checked. Buffer them
  // until the extension has received onConnect and attached its listeners.
  const connectEvent = (native, external) => {
    if (!native) return;
    const wrapped = new WeakMap();
    const ports = new WeakMap();
    const prepare = (port) => {
      if (ports.has(port)) return ports.get(port);
      let sender = port.sender;
      let ready = false;
      let closed = false;
      let flushScheduled = false;
      const queued = [];
      const localEvent = () => {
        const listeners = new Set();
        return {
          addListener: (listener) => listeners.add(listener),
          removeListener: (listener) => listeners.delete(listener),
          hasListener: (listener) => listeners.has(listener),
          hasListeners: () => listeners.size > 0,
          emit: (...args) => {
            for (const listener of [...listeners]) {
              try { listener(...args); } catch (error) { reportListenerError(error); }
            }
          },
        };
      };
      const messages = localEvent();
      const disconnected = localEvent();
      const publicEvent = ({ emit, ...event }) => event;
      const cleanup = () => {
        port.onMessage.removeListener(onMessage);
        port.onDisconnect.removeListener(onDisconnect);
      };
      const exposed = {
        get name() { return port.name; },
        get sender() { return sender; },
        onMessage: publicEvent(messages),
        onDisconnect: publicEvent(disconnected),
        postMessage: (...args) => port.postMessage(...args),
        disconnect: () => {
          closed = true;
          queued.length = 0;
          cleanup();
          return port.disconnect();
        },
      };
      const deliver = (entry) => {
        if (closed) return;
        if (entry.kind === 'message') {
          messages.emit(entry.message, exposed);
        } else {
          // lastError exists only during the native disconnect callback.
          const previous = chrome.runtime.lastError;
          if (entry.error) define(chrome.runtime, 'lastError', entry.error);
          try {
            disconnected.emit(exposed);
          } finally {
            if (entry.error) {
              if (previous) define(chrome.runtime, 'lastError', previous);
              else delete chrome.runtime.lastError;
            }
            closed = true;
            cleanup();
          }
        }
      };
      const receive = (entry) => ready ? deliver(entry) : queued.push(entry);
      const onMessage = (message) => receive({ kind: 'message', message });
      const onDisconnect = () => receive({
        kind: 'disconnect',
        error: chrome.runtime.lastError ? { message: chrome.runtime.lastError.message } : null,
      });
      port.onMessage.addListener(onMessage);
      port.onDisconnect.addListener(onDisconnect);
      const prepared = {
        promise: normalizedSender(sender, external).then((normalized) => {
          sender = normalized;
          return exposed;
        }),
        flush: () => {
          if (flushScheduled) return;
          flushScheduled = true;
          setTimeout(() => {
            ready = true;
            for (const entry of queued.splice(0)) deliver(entry);
          }, 0);
        },
      };
      ports.set(port, prepared);
      return prepared;
    };
    const wrap = (listener) => {
      if (typeof listener !== 'function') return listener;
      if (!wrapped.has(listener)) {
        wrapped.set(listener, (port) => {
          if (!candidateSender(port.sender, external)) return listener(port);
          const prepared = prepare(port);
          prepared.promise.then((exposed) => {
            try { listener(exposed); } catch (error) { reportListenerError(error); }
            finally { prepared.flush(); }
          });
        });
      }
      return wrapped.get(listener);
    };
    return {
      addListener: (listener) => native.addListener(wrap(listener)),
      removeListener: (listener) => native.removeListener(wrap(listener)),
      hasListener: (listener) => native.hasListener(wrap(listener)),
      hasListeners: () => native.hasListeners(),
    };
  };

  // Events arrive as runtime messages, because those wake a sleeping service
  // worker. The extension's own listeners must not see them. Its content
  // scripts can send it messages too, and wallets pass on what pages post, so
  // an event counts only if it comes from the host page.
  const hostPage = chrome.runtime.getURL('orbit_bridge/host.html');
  const isEvent = (message, sender) => message?.__orbit === 'event' && sender?.url === hostPage;
  const onMessage = chrome.runtime.onMessage;
  onMessage.addListener((message, sender) => {
    if (!isEvent(message, sender)) return;
    for (const listener of events.get(message.name)?.listeners ?? []) listener(...message.args);
  });
  define(chrome.runtime, 'onMessage', messageEvent(onMessage, false, isEvent));
  if (chrome.runtime.onMessageExternal) {
    define(chrome.runtime, 'onMessageExternal', messageEvent(chrome.runtime.onMessageExternal, true));
  }
  for (const [name, external] of [['onConnect', false], ['onConnectExternal', true]]) {
    if (chrome.runtime[name]) define(chrome.runtime, name, connectEvent(chrome.runtime[name], external));
  }

  const manifest = chrome.runtime.getManifest();

  // Tabs carry their address only for extensions allowed to see it: the
  // browser takes it out before they get here.
  const state = () => call('state', []);

  const matches = (pattern, url) => {
    if (pattern === '<all_urls>') return /^(https?|file|ftp):/.test(url);
    const parts = /^(\*|[^:]+):\/\/([^/]*)(\/.*)$/.exec(pattern);
    if (!parts) return false;
    const glob = (text) => text.replace(/[.+?^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*');
    const scheme = parts[1] === '*' ? 'https?' : glob(parts[1]);
    const host =
      parts[2] === '*'
        ? '[^/]*'
        : parts[2].startsWith('*.')
          ? `([^/]*\\.)?${glob(parts[2].slice(2))}`
          : glob(parts[2]);
    return new RegExp(`^${scheme}://${host}${glob(parts[3])}$`).test(url);
  };

  const isCurrent = (windowId) =>
    windowId === chrome.windows?.WINDOW_ID_CURRENT || windowId === -2;

  const query = (info, { tabs, windows, focused }) =>
    tabs.filter((tab) => {
      const urls = info.url === undefined ? null : [info.url].flat();
      const titled = (title) =>
        new RegExp(`^${title.split('*').map((part) => part.replace(/[.+?^${}()|[\]\\]/g, '\\$&')).join('.*')}$`, 'i');
      return (
        (info.active === undefined || tab.active === info.active) &&
        (info.pinned === undefined || tab.pinned === info.pinned) &&
        (info.groupId === undefined || tab.groupId === info.groupId) &&
        (info.audible === undefined || tab.audible === info.audible) &&
        (info.muted === undefined || tab.mutedInfo.muted === info.muted) &&
        (info.status === undefined || tab.status === info.status) &&
        (info.index === undefined || tab.index === info.index) &&
        (!info.currentWindow || tab.windowId === focused) &&
        (!info.lastFocusedWindow || tab.windowId === focused) &&
        (info.windowId === undefined ||
          tab.windowId === (isCurrent(info.windowId) ? focused : info.windowId)) &&
        (info.windowType === undefined ||
          windows.find((window) => window.id === tab.windowId)?.type === info.windowType) &&
        (info.title === undefined || titled(info.title).test(tab.title)) &&
        (!urls || urls.some((pattern) => matches(pattern, tab.url)))
      );
    });

  const activeId = async () => {
    const current = await state();
    const tab = query({ active: true, currentWindow: true }, current)[0];
    if (!tab) throw new Error('No active tab');
    return tab.id;
  };

  const { tabs, tabGroups, windows, action, sidePanel, identity, contextMenus, commands } = chrome;

  // The tab this page is in, if it is in one the browser lists. A popup, a
  // side panel and the service worker are not.
  const nativeGetCurrent = tabs?.getCurrent?.bind(tabs);
  const ownTab = async (current) => {
    const tab = await nativeGetCurrent?.();
    return current.tabs.find((known) => known.id === tab?.id);
  };

  if (tabs) {
    api(tabs, 'query', async (info = {}) => query(info, await state()));
    api(tabs, 'get', async (id) => {
      const tab = (await state()).tabs.find((tab) => tab.id === id);
      if (!tab) throw new Error(`No tab with id: ${id}.`);
      return tab;
    });
    api(tabs, 'getCurrent', async () => ownTab(await state()));
    api(tabs, 'create', (properties = {}) => call('tabs.create', [properties]));
    api(tabs, 'group', (options = {}) => call('tabs.group', [options]));
    api(tabs, 'ungroup', (ids) => call('tabs.ungroup', [[ids].flat()]));
    api(tabs, 'duplicate', async (id) => {
      const tab = (await state()).tabs.find((tab) => tab.id === id);
      if (!tab) throw new Error(`No tab with id: ${id}.`);
      return call('tabs.create', [{ url: tab.url }]);
    });
    api(tabs, 'remove', (ids) => call('tabs.remove', [[ids].flat()]));
    api(tabs, 'update', async (...args) => {
      const properties = args.pop() ?? {};
      const id = args[0] ?? (await activeId());
      return call('tabs.update', [id, properties]);
    });
    api(tabs, 'captureVisibleTab', (...args) => {
      const windowId = typeof args[0] === 'number' ? args[0] : null;
      const options = args.find((arg) => arg && typeof arg === 'object') ?? {};
      return call('tabs.captureVisibleTab', [windowId, options]);
    });
    const nativeReload = tabs.reload.bind(tabs);
    api(tabs, 'reload', async (...args) => {
      const id = typeof args[0] === 'number' ? args.shift() : await activeId();
      return nativeReload(id, ...args);
    });
    event(tabs, 'onActivated', 'tabs.onActivated');
    event(tabs, 'onCreated', 'tabs.onCreated');
    event(tabs, 'onRemoved', 'tabs.onRemoved');
    event(tabs, 'onUpdated', 'tabs.onUpdated');
  }

  if (tabGroups) {
    api(tabGroups, 'get', (id) => call('tabGroups.get', [id]));
    api(tabGroups, 'query', (info = {}) => call('tabGroups.query', [info]));
    api(tabGroups, 'update', (id, properties = {}) => call('tabGroups.update', [id, properties]));
    api(tabGroups, 'move', (id, properties = {}) => call('tabGroups.move', [id, properties]));
    for (const name of ['onCreated', 'onUpdated', 'onRemoved', 'onMoved']) {
      event(tabGroups, name, `tabGroups.${name}`);
    }
  }

  if (windows) {
    const withTabs = (window, tabs, options) =>
      options?.populate
        ? { ...window, tabs: tabs.filter((tab) => tab.windowId === window.id) }
        : window;
    const windowOf = async (pick, options) => {
      const current = await state();
      const id = await pick(current);
      const window = current.windows.find((window) => window.id === id);
      if (!window) throw new Error('No window');
      return withTabs(window, current.tabs, options);
    };
    // A wallet's confirmation window asks this to learn that it is a popup,
    // and may no longer have the focus.
    api(windows, 'getCurrent', (options) =>
      windowOf(async (current) => (await ownTab(current))?.windowId ?? current.focused, options),
    );
    api(windows, 'getLastFocused', (options) => windowOf(({ focused }) => focused, options));
    api(windows, 'get', (id, options) =>
      windowOf(({ focused }) => (isCurrent(id) ? focused : id), options),
    );
    api(windows, 'getAll', async (options) => {
      const current = await state();
      return current.windows.map((window) => withTabs(window, current.tabs, options));
    });
    api(windows, 'create', (data = {}) => call('windows.create', [data]));
    api(windows, 'update', (id, info = {}) => call('windows.update', [id, info]));
    api(windows, 'remove', (id) => call('windows.remove', [id]));
    event(windows, 'onFocusChanged', 'windows.onFocusChanged');
    event(windows, 'onCreated', 'windows.onCreated');
    event(windows, 'onRemoved', 'windows.onRemoved');
  }

  if (action) {
    // Chromium keeps these, but only shows them in a toolbar Orbit does not
    // have, so the browser is told as well.
    for (const name of ['setBadgeText', 'setBadgeBackgroundColor', 'setPopup', 'setTitle']) {
      const native = action[name].bind(action);
      api(action, name, async (details) => {
        await native(details);
        await call('action.set', [name, details]);
      });
    }
    api(action, 'getUserSettings', async () => ({ isOnToolbar: true }));
    api(action, 'openPopup', () => call('action.openPopup', []));
    event(action, 'onClicked', 'action.onClicked');
  }

  if (sidePanel) {
    // Extensions can call setOptions and open consecutively without awaiting.
    // Native validation is asynchronous, so keep configuration forwards ordered
    // and finish them before open reaches the browser. Each caller keeps its
    // own error; a rejected update must not block later operations.
    let panelConfiguration = Promise.resolve();
    const configurePanel = (update) => {
      const result = panelConfiguration.then(update);
      panelConfiguration = result.catch(() => {});
      return result;
    };
    api(sidePanel, 'open', (options = {}) =>
      panelConfiguration.then(() => call('sidePanel.open', [options])),
    );
    api(sidePanel, 'close', () => call('sidePanel.close', []));
    // Chromium holds these too and gives them back, but never acts on them.
    for (const name of ['setOptions', 'setPanelBehavior']) {
      const native = sidePanel[name]?.bind(sidePanel);
      api(sidePanel, name, (options = {}) => configurePanel(async () => {
        await native?.(options);
        await call(`sidePanel.${name}`, [options]);
      }));
    }
    event(sidePanel, 'onOpened', 'sidePanel.onOpened');
    event(sidePanel, 'onClosed', 'sidePanel.onClosed');
  }

  if (contextMenus) {
    const clicks = new Map();
    let nextItem = 0;
    let hearing = false;
    // Returns its id right away, as Chromium's does, before the browser knows.
    define(contextMenus, 'create', (properties, done) => {
      const { onclick, ...item } = properties;
      item.id ??= `${prefix}:${++nextItem}`;
      if (onclick) {
        clicks.set(item.id, onclick);
        if (!hearing) {
          hearing = true;
          contextMenus.onClicked.addListener((info, tab) =>
            clicks.get(info.menuItemId)?.(info, tab),
          );
        }
      }
      const result = call('contextMenus.create', [item]);
      result.then(() => done?.(), done ? failWith(done) : () => {});
      return item.id;
    });
    api(contextMenus, 'update', (id, properties = {}) => {
      const { onclick, ...changes } = properties;
      return call('contextMenus.update', [id, changes]);
    });
    api(contextMenus, 'remove', (id) => call('contextMenus.remove', [id]));
    api(contextMenus, 'removeAll', () => call('contextMenus.removeAll', []));
    event(contextMenus, 'onClicked', 'contextMenus.onClicked');
  }

  if (commands) event(commands, 'onCommand', 'commands.onCommand');

  if (identity) {
    const patient = { patient: true };
    api(identity, 'launchWebAuthFlow', (details = {}) =>
      call('identity.launchWebAuthFlow', [details], patient),
    );
    // Promises get an object, and callbacks the two values apart.
    define(identity, 'getAuthToken', (...args) => {
      const callback = typeof args.at(-1) === 'function' ? args.pop() : null;
      const result = call('identity.getAuthToken', [args[0] ?? {}], patient);
      if (!callback) return result;
      result.then(({ token, grantedScopes }) => callback(token, grantedScopes), failWith(callback));
    });
    api(identity, 'removeCachedAuthToken', (details = {}) =>
      call('identity.removeCachedAuthToken', [details]),
    );
    api(identity, 'clearAllCachedAuthTokens', () => call('identity.clearAllCachedAuthTokens', []));
    // Orbit has no signed-in browser profile to say anything about.
    api(identity, 'getProfileUserInfo', async () => ({ email: '', id: '' }));
    api(identity, 'getAccounts', async () => []);
    define(identity, 'getRedirectURL', (path = '') =>
      `https://${chrome.runtime.id}.chromiumapp.org/${`${path}`.replace(/^\//, '')}`,
    );
  }

  if (nativeContexts) {
    // A normal extension tab can have the same URL as a panel. Match the
    // browser-owned view by its native tab ID as well, retain Chromium's
    // document identity, then apply the filter to the corrected context.
    api(chrome.runtime, 'getContexts', async (filter = {}) => {
      const known = await call('runtime.contexts', []);
      const native = await nativeContexts({});
      const contexts = native.map((context) => {
        const own = known.find((entry) =>
          entry.nativeTabId === context.tabId && entry.documentUrl === context.documentUrl &&
          context.frameId === 0,
        );
        return own
          ? { ...context, contextType: own.contextType, tabId: -1, windowId: own.windowId }
          : context;
      });
      const fields = {
        contextIds: 'contextId', contextTypes: 'contextType', documentIds: 'documentId',
        documentOrigins: 'documentOrigin', documentUrls: 'documentUrl', frameIds: 'frameId',
        tabIds: 'tabId', windowIds: 'windowId',
      };
      return contexts.filter((context) =>
        Object.entries(fields).every(([key, field]) =>
          filter[key] === undefined || filter[key].includes(context[field]),
        ) && (filter.incognito === undefined || context.incognito === filter.incognito),
      );
    });
  }

  api(chrome.runtime, 'openOptionsPage', async () => {
    const page = manifest.options_ui?.page ?? manifest.options_page;
    if (page) await call('tabs.create', [{ url: chrome.runtime.getURL(page) }]);
  });

  if (typeof window !== 'undefined') {
    // Chromium would close the browser behind the app's back. A popup that
    // closes itself after a click, a side panel, and a page in a tab or window
    // all go through here.
    window.close = () => {
      const href = location.href;
      const closing = chrome.tabs?.getCurrent ? chrome.tabs.getCurrent() : Promise.resolve();
      closing.catch(() => {}).then((tab) => call('page.close', [tab?.id ?? null, href]));
    };
  }
})();
