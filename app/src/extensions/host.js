// The hidden page Orbit keeps open for each extension: the one place that both
// has the extension's APIs and is reachable from the browser. Extension code
// talks to it over a BroadcastChannel (see shim.js); it talks to the browser
// through console lines, and the browser answers by running __orbit* here.
//
// An extension that opens all its files to the web opens this one too. Framed
// in a site it could do nothing the browser would hear, so it does nothing.
if (window !== window.top) throw new Error('Not the host page');

// Chromium can retain a registration by the extension's vendor version even
// when a browser upgrade changes its generated worker URL. Update only that
// stale root registration; the worker's install listener handles activation.
async function refreshRegisteredWorker() {
  const workers = globalThis.navigator?.serviceWorker;
  const runtime = globalThis.chrome?.runtime;
  if (typeof workers?.getRegistration !== 'function' || typeof workers?.register !== 'function' ||
      typeof runtime?.getManifest !== 'function' || typeof runtime?.getURL !== 'function') return;
  const background = runtime.getManifest().background;
  if (typeof background?.service_worker !== 'string') return;
  const scope = runtime.getURL('');
  const worker = new URL(background.service_worker, scope);
  if (!worker.href.startsWith(scope) || worker.search || worker.hash ||
      !/\/orbit_worker_[0-9a-f]{16}\.js$/.test(worker.pathname)) return;
  const registration = await workers.getRegistration(scope);
  if (!registration?.active || registration.scope !== scope) return;
  if (['active', 'waiting', 'installing'].some((state) =>
      registration[state]?.scriptURL === worker.href)) return;
  await workers.register(worker.href, {
    scope,
    type: background.type === 'module' ? 'module' : 'classic',
    updateViaCache: 'none',
  });
}
refreshRegisteredWorker().catch((error) => console.warn('Could not update the extension worker:', error));

const channel = new BroadcastChannel('orbit-bridge');
// Under the name it had while the browser was Bark, until it is written again.
const stored = localStorage.getItem('orbit.listening') ?? localStorage.getItem('bark.listening');
const listening = new Set(stored ? JSON.parse(stored) : []);
const toBrowser = (message) => console.debug(`gpui-cef:message:${JSON.stringify(message)}`);
const seen = new Set();

channel.onmessage = ({ data }) => {
  if (data.kind === 'call') {
    channel.postMessage({ kind: 'ack', id: data.id });
    // A repeat of a call that crossed with its ack.
    if (seen.has(data.id)) return;
    seen.add(data.id);
    toBrowser({ id: data.id, method: data.method, args: data.args });
  } else if (data.kind === 'listen' && !listening.has(data.name)) {
    listening.add(data.name);
    localStorage.setItem('orbit.listening', JSON.stringify([...listening]));
  }
};

window.__orbitReply = (id, value, error) => {
  seen.delete(id);
  channel.postMessage({ kind: 'reply', id, value, error });
};

// Only events something listens for, or every tab change would wake every
// extension's service worker.
window.__orbitEvent = (name, args) => {
  if (listening.has(name)) {
    chrome.runtime.sendMessage({ __orbit: 'event', name, args }).catch(() => {});
  }
};

channel.postMessage({ kind: 'hello' });
