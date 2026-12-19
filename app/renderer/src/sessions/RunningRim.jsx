// Staggered steps(60) can collectively make the compositor draw at full refresh.
// Align step boundaries, not angles: each highlight keeps its own place in the turn.
const STEP_MS = 2000 / 60;

// A reorder can restart a row's CSS animation without remounting it. Batch starts
// and resumes into one adjustment, then leave the sweeps to the compositor.
let frame;
function alignSteps() {
  if (frame) return;
  frame = requestAnimationFrame(() => {
    frame = 0;
    for (const sweep of document.getAnimations()) {
      if (sweep.animationName !== 'rim-sweep' || sweep.playState !== 'running') continue;
      const start = sweep.startTime ?? document.timeline.currentTime - sweep.currentTime;
      const aligned = Math.round(start / STEP_MS) * STEP_MS;
      if (Math.abs(start - aligned) > 0.01) sweep.startTime = aligned;
    }
  });
}

function updateRims(entries) {
  for (const { target, isIntersecting } of entries) {
    target.classList.toggle('offscreen', !isIntersecting);
    if (isIntersecting) alignSteps();
  }
}

// The viewport observer accounts for both the scrolling sidebar and the transformed map stage.
let observer;
let mounted = 0;
function watchRim(node) {
  observer ??= new IntersectionObserver(updateRims);
  if (++mounted === 1) window.addEventListener('focus', alignSteps);
  observer.observe(node);
  return () => {
    observer.unobserve(node);
    if (--mounted === 0) window.removeEventListener('focus', alignSteps);
  };
}

export function RunningRim() {
  return <span className="running-rim" aria-hidden="true" ref={watchRim} onAnimationStart={alignSteps} />;
}
