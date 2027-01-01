// The page's half of a stage: what the application under it started and has not
// ended is counted here, and what it kept is cleared before it is shown again.

/// The longest that work which ends by itself is waited for once the application
/// is down, in milliseconds.
const DRAIN = 500;

/// The longest the browser may take to delete a database, in milliseconds. One it
/// deletes at all is gone within a few, but Firefox has been seen to answer
/// neither that it is nor that something keeps it.
const DELETE = 500;

/// The longest everything else that is waited for to clear the page may take
/// together, in milliseconds, with `DRAIN` in it.
const CLEAR = 1000;

/// What is answered in place of what took too long.
const LATE = Symbol("late");

/// Set by the build tools' loaders, by chromedriver, and for a frame's index.
const NOT_OURS = /^(\d+|wasmBindings|\$?cdc_.*|se_exportedFunctionSymbol|ret_nodes)$/;

/// The runner's own error watch, which goes on hearing the next test.
const KEPT_LISTENERS = new Set(["error", "unhandledrejection"]);

export const driven = () => navigator.webdriver === true && !("rehearsalStage" in window);

let downed = () => {};
let upped = () => {};

export const isDown = () => downed();
export const isUp = () => upped();

/// `framework` says what the framework does of its own accord, each where it does:
///
/// * `keeps(target, type, options)`: whether a listener is one it has for as long
///   as the page lives.
/// * `yields(ms)`: whether a timeout of `ms` may be one it cannot go on without.
/// * `frames`: that it waits for animation frames it cannot go on without.
export function install(show, framework) {
  const wait = window.setTimeout.bind(window);
  const started = track(framework);
  const page = remember();

  const drain = async () => {
    const until = performance.now() + DRAIN;
    await new Promise(done => wait(done));
    if (framework.frames) started.keepFrames();
    while (started.ending(() => page.changed().length > 0) && performance.now() < until) {
      await new Promise(done => wait(done, 1));
    }
    started.cancel();
  };

  window.rehearsalStage = Object.freeze({
    // Take the application down, and say as JSON what it left behind. What the
    // browser stores for the page is cleared unless `keep`.
    async down(keep) {
      const late = new Promise(done => wait(done, CLEAR, LATE));
      const gone = new Promise(done => { downed = done; show(false); });
      if (await Promise.race([gone, late]) === LATE) return JSON.stringify(["an application that did not go away"]);
      await drain();
      const left = [...started.left(), ...page.changed()];
      if (left.length === 0 && !keep) left.push(...await forget(wait, late));
      return JSON.stringify(left);
    },
    // Show it afresh at `path`, in a history entry of its own where `push`.
    async up(path, push) {
      page.restore();
      history[push ? "pushState" : "replaceState"](null, "", path);
      await new Promise(done => { upped = done; show(true); });
    },
    // The sockets the application has open, for the runner to close.
    sockets: () => started.sockets(),
  });

  page.settle();
}

/// Count what is started through the page's own functions and has not ended.
///
/// Of each, `what` says what it is, `ends` whether it soon does so by itself,
/// `open` whether it has not where only it can tell, and `cancel` ends it where
/// nothing then comes of it. The runner's own scripts wait by other means.
function track({ keeps, yields }) {
  const live = new Map();
  let ids = 0;

  // A callback the browser makes once: gone when it has run or is cancelled.
  const once = (start, stop, name, about) => {
    const begin = window[start].bind(window), cancel = window[stop].bind(window);
    window[start] = (run, ...args) => {
      if (typeof run !== "function") return begin(run, ...args);
      const id = begin((...given) => { live.delete(name + id); return run.apply(window, given); }, ...args);
      live.set(name + id, { cancel: () => cancel(id), ...about(...args) });
      return id;
    };
    window[stop] = id => { cancel(id); live.delete(name + id); };
  };

  once("setTimeout", "clearTimeout", "timer ", (ms = 0) => ({
    what: `a timeout of ${ms} ms`,
    ends: !(ms > DRAIN),
    ...(yields?.(ms) ? { cancel: undefined } : {}),
  }));
  once("requestAnimationFrame", "cancelAnimationFrame", "frame ", () => ({ what: "an animation frame", ends: true }));
  if (window.requestIdleCallback) {
    once("requestIdleCallback", "cancelIdleCallback", "idle ", () => ({ what: "an idle callback", ends: true }));
  }

  const { setInterval, clearInterval, clearTimeout } = window;
  window.setInterval = (run, ms = 0, ...args) => {
    const id = setInterval.call(window, run, ms, ...args);
    live.set(`timer ${id}`, { what: `an interval of ${ms} ms`, cancel: () => clearInterval.call(window, id) });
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

  // Held for as long as the promise of whoever has it takes, which may be one
  // that a cancelled timer was to settle.
  const { request } = window.LockManager?.prototype ?? {};
  if (request) {
    LockManager.prototype.request = function (name, ...args) { return during(`the lock ${name}`, request.call(this, name, ...args)); };
  }

  // What is held open until it is closed, and how to tell that it is.
  const holds = (name, what, open) => {
    const Real = window[name];
    if (!Real) return;
    window[name] = class extends Real {
      constructor(...args) {
        super(...args);
        live.set(`held ${ids++}`, { what: `${what} ${args[0] ?? ""}`.trim(), held: this, open: () => open(this) });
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

  const { body, documentElement } = document;
  for (const [target, name] of [[window, "window"], [document, "document"], [documentElement, "html"], [body, "body"]]) {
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
      if (keeps?.(target, type, options)) return;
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
    /// Whether to wait for something that ends by itself. What can be cancelled
    /// is worth it only where it may yet clear something away: something else
    /// here, or what `changed` says there is on the page.
    ending(changed) {
      const all = open();
      const kept = all.filter(({ cancel }) => !cancel);
      return kept.some(({ ends }) => ends) || (all.some(({ ends }) => ends) && (kept.length > 0 || changed()));
    },
    /// Have the frames asked for so far run, in place of being cancelled.
    keepFrames() {
      for (const [id, frame] of live) if (id.startsWith("frame ")) frame.cancel = undefined;
    },
    cancel() {
      for (const [id, { cancel }] of live) if (cancel) { cancel(); live.delete(id); }
    },
    /// The sockets that are open or opening.
    sockets() {
      return [...live.values()].filter(({ held, open }) => held instanceof WebSocket && open()).map(({ held }) => held);
    },
    left() {
      for (const [id, { open }] of live) if (open && !open()) live.delete(id);
      return open().map(({ what }) => what);
    },
  };
}

/// The property `name` of `of`, its own or inherited, without reading it.
function find(of, name) {
  for (; of; of = Object.getPrototypeOf(of)) {
    const found = Object.getOwnPropertyDescriptor(of, name);
    if (found) return found;
  }
}

const same = (a, b) => a === b || (!!a && !!b && a.value === b.value && a.get === b.get && a.set === b.set);

/// What can be told of `sheet` and each of its rules, nested ones too, for much
/// less than their text costs. Nothing where there is no sheet, as while it loads.
function read(sheet) {
  if (!sheet) return;
  const said = [sheet, sheet.disabled, sheet.media.mediaText];
  const add = rules => {
    for (const rule of rules) {
      const { cssRules, media, style } = rule;
      said.push(rule, media?.mediaText, style?.length);
      if (cssRules?.length) add(cssRules);
    }
  };
  try {
    add(sheet.cssRules);
  } catch {
    // It is of another origin.
  }
  return said;
}

/// The stylesheets that are on the page, and which of them changed since.
function sheets() {
  const were = new Map();
  const adopted = () => [...document.adoptedStyleSheets ?? []].flatMap(read);
  const had = adopted();
  const elements = [...document.querySelectorAll("link, style")];
  // A `<link>` that is disabled has no sheet, nor has one enabled since until the
  // browser has loaded it.
  const say = element => read(element.sheet) ?? [element.disabled, element.isConnected];

  for (const element of elements) {
    // One still loading is read once it is there, and again where the page has
    // a handler that changes it then. Later loads are a test's doing.
    const look = () => {
      if (were.has(element) && document.readyState === "complete") return;
      if (element.sheet || element.disabled) were.set(element, say(element));
    };
    element.addEventListener("load", look);
    look();
  }

  const differ = (now, was) => now.length !== was.length || was.some((of, n) => of !== now[n]);
  const styles = elements.filter(({ localName }) => localName === "style");
  const called = element => element.getAttribute("href")
    ?? (element.id ? `<style#${element.id}>` : `<style> ${styles.indexOf(element) + 1}`);

  return {
    changed() {
      const left = [...were].filter(([element, was]) => differ(say(element), was)).map(([element]) => called(element));
      if (differ(adopted(), had)) left.push("document.adoptedStyleSheets");
      return left.map(what => `a stylesheet changed: ${what}`);
    },
  };
}

/// What the page was before the application was first shown on it.
function remember() {
  const { title } = document;
  const elements = new Set(document.querySelectorAll("*"));
  const attributes = [document.documentElement, document.body].map(of => [of, [...of.attributes].map(a => [a.name, a.value])]);
  const globals = new Set(Object.getOwnPropertyNames(window));
  // Assigning to one of these leaves a property of its own, which hides the
  // one the browser gives it.
  const singles = Object.entries({
    history, navigator, document, screen, performance, console, Math, Date,
    URL: window.URL,
    crypto: window.crypto,
    "crypto.subtle": window.crypto?.subtle,
    indexedDB: window.indexedDB,
    "navigator.clipboard": navigator.clipboard,
    "navigator.mediaDevices": navigator.mediaDevices,
    "navigator.permissions": navigator.permissions,
    "navigator.serviceWorker": navigator.serviceWorker,
    "navigator.storage": navigator.storage,
    "screen.orientation": screen.orientation,
  }).filter(([, of]) => of);

  // What else tests replace to see or hold what the application does.
  const others = [
    ...[
      "fetch", "open", "WebSocket", "setTimeout", "setInterval", "requestAnimationFrame",
      "localStorage", "sessionStorage", "Date",
    ].map(name => [name, window, name]),
    ...[
      ["WebSocket", "send"],
      ["XMLHttpRequest", "open"],
      ["IDBObjectStore", "get"],
      ["ClipboardEvent", "clipboardData"],
      ["CanvasRenderingContext2D", "clearRect"],
    ].map(([of, name]) => [`${of}.${name}`, window[of]?.prototype, name]),
  ].filter(([, of]) => of);

  const styled = sheets();
  let own = [];
  let found = [];

  return {
    settle() {
      globals.add("rehearsalStage");
      own = singles.map(([, of]) => new Map(Object.getOwnPropertyNames(of).map(name => [name, find(of, name)])));
      found = others.map(([, of, name]) => find(of, name));
    },
    changed() {
      const left = [];
      for (const name of Object.getOwnPropertyNames(window)) {
        if (!globals.has(name) && !NOT_OURS.test(name)) left.push(`a global ${name}`);
      }
      singles.forEach(([single, of], n) => {
        for (const name of new Set([...own[n].keys(), ...Object.getOwnPropertyNames(of)])) {
          if (NOT_OURS.test(name)) continue;
          // The runner's error watch, which goes on hearing the next test.
          if (of === console && name === "error" && document.body.hasAttribute("data-watching")) continue;
          // One put back by assigning it is still there, and does no harm.
          const was = own[n].get(name) ?? find(Object.getPrototypeOf(of), name);
          if (!same(find(of, name), was)) left.push(`${single}.${name} ${was ? "replaced" : "added"}`);
        }
      });
      others.forEach(([what, of, name], n) => { if (!same(find(of, name), found[n])) left.push(`${what} replaced`); });
      // What is inside a new one goes with it.
      for (const element of document.querySelectorAll("*")) {
        const { localName, parentElement: parent } = element;
        if (elements.has(element) || !elements.has(parent)) continue;
        left.push(`a <${localName}> in the ${parent.localName}${parent.id && `#${parent.id}`}`);
      }
      return [...left, ...styled.changed()];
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
/// `wait` is the page's own `setTimeout`, and `late` settles with `LATE` once
/// anything but a database has taken too long.
async function forget(wait, late) {
  localStorage.clear();
  sessionStorage.clear();

  const databases = await Promise.race([window.indexedDB?.databases?.(), late]) ?? [];
  if (databases === LATE) return ["databases the browser did not name"];

  const left = await Promise.all([
    Promise.race([forgetCaches(), late.then(() => ["caches the browser did not answer for"])]),
    ...databases.map(({ name }) => forgetDatabase(name, wait)),
  ]);
  return left.flat();
}

async function forgetCaches() {
  if (window.caches) for (const name of await caches.keys()) await caches.delete(name);
  return (await navigator.serviceWorker?.getRegistrations?.() ?? []).length > 0 ? ["a service worker"] : [];
}

const forgetDatabase = (name, wait) => new Promise(done => {
  wait(done, DELETE, [`the database ${name}, which the browser did not delete`]);
  const deleting = indexedDB.deleteDatabase(name);
  deleting.onsuccess = () => done([]);
  deleting.onerror = deleting.onblocked = () => done([`the database ${name}`]);
});
