// What Yew and its router do of their own accord, for `install` of `rehearsal-stage`.

/// Yew hears events for its components on the element it is mounted on, and goes
/// on doing so once they are gone. Only its options tell its listeners from others:
/// what else sets these two alone is taken for its own.
const byYew = options => options?.capture === true && Object.keys(options).join() === "capture,passive";

/// What routers hear for as long as the page lives.
const ROUTED = new Set(["popstate", "hashchange"]);

export const framework = () => ({
  keeps: (target, type, options) => ROUTED.has(type) || (target instanceof Element && byYew(options)),
  // Without a delay it may be Yew's scheduler, which gives way to the browser
  // through one and never runs again in this page if that does not come.
  yields: ms => !(ms > 0),
});
