// What Leptos does of its own accord, for the stage to allow.

export const framework = () => ({
  // A query signal that is set has the router wait for a frame, and until that has
  // come none sets the address, in the next test either.
  frames: true,
});

const { addEventListener, removeEventListener } = EventTarget.prototype;

/// What `listen` has Leptos hear on the window, as the arguments it was added with.
let heard;

/// Hear on the window what `listen` adds to it, out of sight of `rehearsal-stage`.
///
/// Called again, they come after every listener added since, as they do in a page
/// that was just loaded: Leptos adds them as it makes the elements, and by then the
/// router has its own.
export function hear(listen) {
  if (!heard) {
    const own = Object.getOwnPropertyDescriptor(window, "addEventListener");
    heard = [];
    window.addEventListener = (...args) => { heard.push(args); };
    try {
      listen();
    } finally {
      delete window.addEventListener;
      if (own) Object.defineProperty(window, "addEventListener", own);
    }
  }
  for (const args of heard) {
    removeEventListener.apply(window, args);
    addEventListener.apply(window, args);
  }
}

export const blur = () => document.activeElement?.blur?.();
