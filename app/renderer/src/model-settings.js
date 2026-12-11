// The editable values of a model in Settings → Models, and which model a conversation talks to. Counts show
// exactly; K and M are accepted when typed.
export const parseTokens = text => {
  const m = /^\s*(\d+(?:\.\d+)?)\s*([kKmM]?)\s*$/.exec(String(text ?? ''));
  if (!m) return undefined;
  const value = Number(m[1]) * (m[2].toLowerCase() === 'm' ? 1048576 : m[2].toLowerCase() === 'k' ? 1024 : 1);
  return Number.isSafeInteger(value) && value > 0 ? value : undefined;
};
const tokenField = n => n == null ? '' : String(n);
// Conservative on purpose: Iris compacts by this number, so a guess too large never compacts in time.
export const DEFAULT_CONTEXT_WINDOW = 200000;
export const DEFAULT_MAX_TOKENS = 32768;

export const LEVELS = ['low', 'medium', 'high', 'xhigh', 'max'];
const LEVEL_NAMES = { low: 'Low', medium: 'Medium', high: 'High', xhigh: 'Extra', max: 'Max' };
export const levelName = level => LEVEL_NAMES[level] ?? level;

/** The level in force, as irisd works it out (src/thinking.rs): the one chosen if the model has it, else the nearest to medium. */
export function effectiveLevel(offered, chosen) {
  if (offered.includes(chosen)) return chosen;
  const distance = level => Math.abs(LEVELS.indexOf(level) - LEVELS.indexOf('medium'));
  return offered.reduce((best, level) => best == null || distance(level) < distance(best) ? level : best, null);
}

export const SPEED_NAMES = { standard: 'Standard', fast: 'Fast', ultrafast: 'Ultrafast' };

export const toRow = m => ({
  base: m, id: m.id, name: m.name && m.name !== m.id ? m.name : '',
  contextWindow: tokenField(m.context_window ?? DEFAULT_CONTEXT_WINDOW), maxTokens: tokenField(m.max_output_tokens ?? DEFAULT_MAX_TOKENS),
  images: m.images ?? true, fast: m.fast ?? false, ultrafast: m.ultrafast ?? false, localOnly: m.local_only ?? false,
  // A level the model does not have is written with an empty value.
  removed: LEVELS.filter(level => m.thinking?.[level] === ''),
  // Values a level is sent as, written by hand in config.toml, are kept.
  sentAs: Object.fromEntries(Object.entries(m.thinking ?? {}).filter(([level, value]) => LEVELS.includes(level) && value)),
  open: false,
});

export const fromRow = r => ({
  id: r.id.trim(),
  ...(r.name.trim() && r.name.trim() !== r.id.trim() ? { name: r.name.trim() } : {}),
  context_window: parseTokens(r.contextWindow) ?? DEFAULT_CONTEXT_WINDOW,
  max_output_tokens: parseTokens(r.maxTokens) ?? DEFAULT_MAX_TOKENS,
  images: r.images,
  fast: r.fast,
  ultrafast: r.ultrafast,
  local_only: r.localOnly,
  thinking: { ...r.sentAs, ...Object.fromEntries(r.removed.map(level => [level, ''])) },
});

/** The rows after choosing `picked` from what the service offers: edits to models kept stay. */
export function pickedRows(models, available, picked) {
  const keep = models.filter(m => picked.has(m.id));
  const added = available.filter(m => picked.has(m.id) && !keep.some(k => k.id === m.id))
    .map(m => toRow(Object.fromEntries(Object.entries(m).filter(([, value]) => value != null))));
  const order = new Map(available.map((m, i) => [m.id, i]));
  return [...keep, ...added].sort((a, b) => (order.get(a.id) ?? 1e9) - (order.get(b.id) ?? 1e9));
}

/** Whether a service is the one the ChatGPT plan pays for. */
export const onPlan = service => service?.auth === 'chatgpt';
/** Where the user sets how much of the plan Iris may use. */
export const USAGE_PAGE = 'https://chatgpt.com/settings/usage';
export const openUsage = () => window.iris.invoke('shell.openExternal', { url: USAGE_PAGE });

/** The service and model a conversation, or the next one, talks to. */
export function chosenModel(settings, provider, model) {
  const service = settings.providers.find(p => p.name === (provider || settings.default));
  if (!service) return { service: null, id: null, model: null };
  const id = model || service.model;
  return { service, id, model: service.models.find(m => m.id === id) ?? null };
}
export const modelName = (model, id) => model?.name || id;

/** What can be chosen where a conversation runs: a host over SSH has none of the models kept for this Mac. */
export function offeredOn(settings, host) {
  if (!host) return settings;
  const providers = settings.providers
    .map(p => ({ ...p, models: p.models.filter(m => !m.local_only) }))
    .filter(p => p.models.length)
    .map(p => p.models.some(m => m.id === p.model) ? p : { ...p, model: p.models[0].id });
  const kept = providers.some(p => p.name === settings.default);
  return { ...settings, providers, default: kept ? settings.default : providers[0]?.name ?? null };
}

/** The model a new conversation there starts with: the one asked for, unless it is kept for this Mac. */
export function chosenOn(settings, host, provider, model) {
  const asked = chosenModel(settings, provider, model);
  if (!host || !asked.model?.local_only) return asked;
  const offered = offeredOn(settings, host);
  const same = chosenModel(offered, asked.service.name);
  return same.service ? same : chosenModel(offered);
}
