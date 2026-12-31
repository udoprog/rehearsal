// The page's half of a stage: what the application under it started and has not
// ended is counted here, and what it kept is cleared before it is shown again.

/// How long work that ends by itself is waited for once the application is down.
const DRAIN = 500;

/// Set by the build tools' loaders, by chromedriver, and for a frame's index.
const NOT_OURS = /^(\d+|wasmBindings|\$?cdc_.*|se_exportedFunctionSymbol|ret_nodes)$/;

/// The runner's own error watch, which goes on hearing the next test, and the
/// listeners routers keep for as long as the page lives.
const KEPT_LISTENERS = new Set(["error", "unhandledrejection", "popstate", "hashchange"]);

export const driven = () => navigator.webdriver === true && !("rehearsalStage" in window);

let downed = () => {};
let upped = () => {};

export const isDown = () => downed();
export const isUp = () => upped();

export function install(show) {
  const wait = window.setTimeout.bind(window);
  const started = track();
  const page = remember();

  const drain = async () => {
    const until = performance.now() + DRAIN;
    await new Promise(done => wait(done));
    while (started.ending() && performance.now() < until) await new Promise(done => wait(done, 1));
  };

  window.rehearsalStage = Object.freeze({
    // Take the application down, and say as JSON what it left behind. What the
    // browser stores for the page is cleared unless `keep`.
    async down(keep) {
      await new Promise(done => { downed = done; show(false); });
      await drain();
      const left = [...started.left(), ...page.changed()];
      if (left.length === 0 && !keep) left.push(...await forget());
      return JSON.stringify(left);
    },
    // Show it afresh at `path`, in a history entry of its own where `push`.
    async up(path, push) {
      page.restore();
      history[push ? "pushState" : "replaceState"](null, "", path);
      await new Promise(done => { upped = done; show(true); });
    },
  });

  page.settle();
}

/// Count what is started through the page's own functions and has not ended.
function track() {
  const live = new Map();
  let ids = 0;

  // A callback the browser makes once: gone when it has run or is cancelled.
  const once = (start, stop, name, what) => {
    const begin = window[start].bind(window), cancel = window[stop].bind(window);
    window[start] = (run, ...args) => {
      if (typeof run !== "function") return begin(run, ...args);
      const id = begin((...given) => { live.delete(name + id); return run.apply(window, given); }, ...args);
      live.set(name + id, what(...args));
      return id;
    };
    window[stop] = id => { cancel(id); live.delete(name + id); };
  };

  once("setTimeout", "clearTimeout", "timer ", (ms = 0) => ({ what: `a timeout of ${ms} ms`, ends: ms <= DRAIN }));
  once("requestAnimationFrame", "cancelAnimationFrame", "frame ", () => ({ what: "an animation frame", ends: true }));
  if (window.requestIdleCallback) {
    once("requestIdleCallback", "cancelIdleCallback", "idle ", () => ({ what: "an idle callback", ends: true }));
  }

  const { setInterval, clearInterval, clearTimeout } = window;
  window.setInterval = (run, ms = 0, ...args) => {
    const id = setInterval.call(window, run, ms, ...args);
    live.set(`timer ${id}`, { what: `an interval of ${ms} ms` });
    return id;
  };
  // Either function ends either kind.
  window.clearInterval = window.clearTimeout = id => {
    clearInterval.call(window, id);
    clearTimeout.call(window, id);
    live.delete(`timer ${id}`);
  };

  const during = (what, promise) => {
    const id = `work ${ids++}`;
    const end = () => live.delete(id);
    live.set(id, { what, ends: true });
    promise.then(end, end);
    return promise;
  };

  const { fetch } = window;
  window.fetch = (input, init) => during(`a request to ${input?.url ?? input}`, fetch.call(window, input, init));
  for (const name of ["arrayBuffer", "blob", "bytes", "formData", "json", "text"]) {
    const read = Response.prototype[name];
    if (read) Response.prototype[name] = function () { return during(`the answer from ${this.url}`, read.call(this)); };
  }

  // What is held open until it is closed, and how to tell that it is.
  const holds = (name, what, open) => {
    const Real = window[name];
    if (!Real) return;
    window[name] = class extends Real {
      constructor(...args) {
        super(...args);
        live.set(`held ${ids++}`, { what: `${what} ${args[0] ?? ""}`.trim(), open: () => open(this) });
      }
    };
    Object.defineProperty(window[name], "name", { value: name });
  };

  const ended = new WeakSet();
  holds("WebSocket", "a socket to", socket => socket.readyState < 2);
  holds("EventSource", "an event source at", source => source.readyState < 2);
  holds("AudioContext", "an audio context", context => context.state !== "closed");
  holds("Worker", "a worker running", worker => !ended.has(worker));
  if (window.Worker) {
    const { terminate } = Worker.prototype;
    Worker.prototype.terminate = function () { ended.add(this); return terminate.call(this); };
  }

  for (const [target, name] of [[window, "window"], [document, "document"]]) {
    const { addEventListener, removeEventListener } = target;
    const heard = new Map();
    const captures = options => typeof options === "object" && options !== null ? !!options.capture : !!options;
    const key = (type, listener, options) => {
      if (!heard.has(listener)) heard.set(listener, ids++);
      return `heard ${name} ${type} ${captures(options)} ${heard.get(listener)}`;
    };

    target.addEventListener = (type, listener, options) => {
      addEventListener.call(target, type, listener, options);
      if (!listener || KEPT_LISTENERS.has(type) || options?.signal?.aborted) return;
      const id = key(type, listener, options);
      live.set(id, { what: `a ${type} listener on the ${name}` });
      options?.signal?.addEventListener("abort", () => live.delete(id));
      if (options?.once) addEventListener.call(target, type, () => live.delete(id), { once: true, capture: captures(options) });
    };
    target.removeEventListener = (type, listener, options) => {
      removeEventListener.call(target, type, listener, options);
      if (listener) live.delete(key(type, listener, options));
    };
  }

  const open = () => [...live.values()].filter(({ open }) => !open || open());

  return {
    ending: () => open().some(({ ends }) => ends),
    left() {
      for (const [id, { open }] of live) if (open && !open()) live.delete(id);
      return open().map(({ what }) => what);
    },
  };
}

/// What the page was before the application was first shown on it.
function remember() {
  const { title } = document;
  const elements = new Set([...document.head.children, ...document.body.children]);
  const attributes = [document.documentElement, document.body].map(of => [of, [...of.attributes].map(a => [a.name, a.value])]);
  const globals = new Set(Object.getOwnPropertyNames(window));
  let functions = [];

  // What a test replaces to see or hold what the application does.
  const read = () => [
    ["fetch", window.fetch],
    ["WebSocket", window.WebSocket],
    ["WebSocket.send", window.WebSocket?.prototype.send],
    ["setTimeout", window.setTimeout],
    ["setInterval", window.setInterval],
    ["requestAnimationFrame", window.requestAnimationFrame],
    ["localStorage", Object.getOwnPropertyDescriptor(window, "localStorage")?.get],
    ["sessionStorage", Object.getOwnPropertyDescriptor(window, "sessionStorage")?.get],
    ["the clipboard", navigator.clipboard?.writeText],
    ["clearRect", window.CanvasRenderingContext2D?.prototype.clearRect],
    ["Date", window.Date],
    ["Date.now", Date.now],
    ["Math.random", Math.random],
  ];

  return {
    settle() {
      globals.add("rehearsalStage");
      functions = read();
    },
    changed() {
      const left = [];
      for (const name of Object.getOwnPropertyNames(window)) {
        if (!globals.has(name) && !NOT_OURS.test(name)) left.push(`a global ${name}`);
      }
      const now = read();
      functions.forEach(([name, was], n) => { if (now[n][1] !== was) left.push(`${name} replaced`); });
      for (const element of [...document.head.children, ...document.body.children]) {
        if (!elements.has(element)) left.push(`a <${element.localName}> in the ${element.parentNode.localName}`);
      }
      return left;
    },
    restore() {
      for (const [element, had] of attributes) {
        // Says that the runner's error watch is on this page already.
        for (const { name } of [...element.attributes]) if (name !== "data-watching") element.removeAttribute(name);
        for (const [name, value] of had) element.setAttribute(name, value);
      }
      if (document.title !== title) document.title = title;
      document.activeElement?.blur?.();
      getSelection()?.removeAllRanges();
      scrollTo(0, 0);
    },
  };
}

/// Clear what the browser stores for this origin, and say what would not go.
async function forget() {
  localStorage.clear();
  sessionStorage.clear();
  const left = [];

  for (const { name } of await window.indexedDB?.databases?.() ?? []) {
    const gone = await new Promise(done => {
      const deleting = indexedDB.deleteDatabase(name);
      deleting.onsuccess = () => done(true);
      deleting.onerror = deleting.onblocked = () => done(false);
    });
    if (!gone) left.push(`the database ${name}`);
  }

  if (window.caches) for (const name of await caches.keys()) await caches.delete(name);
  if ((await navigator.serviceWorker?.getRegistrations?.() ?? []).length > 0) left.push("a service worker");
  return left;
}
