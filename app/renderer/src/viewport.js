// One observer for syntax and diff pages. Nested scroll containers also
// clip the intersection, so a folded tool or hidden tab costs no work.
const callbacks = new WeakMap();
let viewport;
export function onVisible(node, callback) {
  viewport ??= new IntersectionObserver(entries => {
    for (const { target, isIntersecting } of entries) callbacks.get(target)?.(isIntersecting);
  }, { rootMargin: '400px 0px', scrollMargin: '320px 0px' });
  callbacks.set(node, callback);
  viewport.observe(node);
  return () => {
    callbacks.delete(node);
    viewport.unobserve(node);
  };
}
