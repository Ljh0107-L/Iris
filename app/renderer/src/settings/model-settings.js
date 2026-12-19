// The editable values of a model in Settings → Models, and which model a conversation talks to. Counts show
// exactly; K and M are accepted when typed.
export const parseTokens = text => {
  const m = /^\s*(\d+(?:\.\d+)?)\s*([kKmM]?)\s*$/.exec(String(text ?? ''));
  if (!m) return undefined;
  const value = Number(m[1]) * (m[2].toLowerCase() === 'm' ? 1048576 : m[2].toLowerCase() === 'k' ? 1024 : 1);
  return Number.isSafeInteger(value) && value > 0 ? value : undefined;
};
// Conservative on purpose: Iris compacts by this number, so a guess too large never compacts in time.
export const DEFAULT_CONTEXT_WINDOW = 200000;
export const DEFAULT_MAX_TOKENS = 32768;

export const PROTOCOLS = {
  'openai-chat': 'OpenAI Chat Completions',
  'openai-responses': 'OpenAI Responses',
  anthropic: 'Anthropic',
  gemini: 'Gemini',
};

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
  protocol: m.protocol ?? '',
  contextWindow: String(m.context_window ?? DEFAULT_CONTEXT_WINDOW), maxTokens: String(m.max_output_tokens ?? DEFAULT_MAX_TOKENS),
  images: m.images ?? true, fast: m.fast ?? false, ultrafast: m.ultrafast ?? false,
  // A level the model does not have is written with an empty value.
  removed: LEVELS.filter(level => m.thinking?.[level] === ''),
  // Values a level is sent as, written by hand in config.toml, are kept.
  sentAs: Object.fromEntries(Object.entries(m.thinking ?? {}).filter(([level, value]) => LEVELS.includes(level) && value)),
  open: false,
});

export const fromRow = r => ({
  id: r.id.trim(),
  ...(r.protocol && { protocol: r.protocol }),
  ...(r.name.trim() && r.name.trim() !== r.id.trim() ? { name: r.name.trim() } : {}),
  context_window: parseTokens(r.contextWindow) ?? DEFAULT_CONTEXT_WINDOW,
  max_output_tokens: parseTokens(r.maxTokens) ?? DEFAULT_MAX_TOKENS,
  images: r.images,
  fast: r.fast,
  ultrafast: r.ultrafast,
  thinking: { ...r.sentAs, ...Object.fromEntries(r.removed.map(level => [level, ''])) },
});

/** The rows after choosing `picked` from what the service offers: edits to models kept stay. */
export function pickedRows(models, available, picked) {
  const keep = models.filter(m => picked.has(m.id));
  const existing = new Set(keep.map(m => m.id));
  const added = available.filter(m => picked.has(m.id) && !existing.has(m.id))
    .map(m => toRow(Object.fromEntries(Object.entries(m).filter(([, value]) => value != null))));
  const order = new Map(available.map((m, i) => [m.id, i]));
  return [...keep, ...added].sort((a, b) => (order.get(a.id) ?? 1e9) - (order.get(b.id) ?? 1e9));
}

/** The service and model a conversation, or the next one, talks to. */
export function chosenModel(settings, provider, model) {
  const service = settings.providers.find(p => p.name === (provider || settings.default));
  if (!service) return { service: null, id: null, model: null };
  const id = model || service.model;
  return { service, id, model: service.models.find(m => m.id === id) ?? null };
}
export const modelName = (model, id) => model?.name || id;
