// Turning captured values into words a person reads at a glance.

const SECOND = 1000;
const MINUTE = 60 * SECOND;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

export const ORIGIN_LABELS = {
  conversation: 'Conversation',
  git_commit: 'Git commit',
  governance: 'Governance doc',
};

export const STAND_LABELS = {
  request: 'Request',
  approval: 'Approval',
  answer: 'Answer',
  rule: 'Rule',
};

export const MARKER_LABELS = {
  decision_verb: 'Decision verb',
  rejection: 'Rejection',
  ban: 'Ban',
  imperative: 'Imperative',
  memory: 'Memory',
  confirmation: 'Confirmation',
  action_request: 'Action request',
};

export const RELATION_LABELS = {
  produced: 'Produced',
  governs: 'Governs',
  derived_from: 'Derived from',
  correlated_with: 'Correlated with',
};

export const FACT_LABELS = {
  observed: 'Observed — verbatim from the source',
  deterministically_derived: 'Derived — computed deterministically',
  statistically_ranked: 'Ranked — statistical',
  llm_hypothesis: 'Hypothesis — flagged for review',
};

const numberFormat = new Intl.NumberFormat();

export const formatNumber = (n) => numberFormat.format(n ?? 0);

export const plural = (n, one, many = `${one}s`) => `${formatNumber(n)} ${n === 1 ? one : many}`;

export const formatDate = (iso) =>
  new Date(iso).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });

export const formatDateTime = (iso) =>
  iso ? new Date(iso).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' }) : 'Unknown';

export const relativeTime = (iso) => {
  if (!iso) return 'time unknown';
  const elapsed = Date.now() - Date.parse(iso);
  if (elapsed < 0) return formatDate(iso);
  if (elapsed < 45 * SECOND) return 'just now';
  if (elapsed < 45 * MINUTE) return `${Math.round(elapsed / MINUTE)}m ago`;
  if (elapsed < 22 * HOUR) return `${Math.round(elapsed / HOUR)}h ago`;
  if (elapsed < 26 * DAY) return `${Math.round(elapsed / DAY)}d ago`;
  return formatDate(iso);
};

export const timeSpan = (startIso, endIso) => {
  if (!startIso) return 'time unknown';
  if (!endIso || formatDate(startIso) === formatDate(endIso)) return formatDateTime(startIso);
  return `${formatDate(startIso)} – ${formatDate(endIso)}`;
};

export const splitPath = (path) => {
  const cut = path.lastIndexOf('/');
  return cut < 0 ? { dir: '', name: path } : { dir: path.slice(0, cut + 1), name: path.slice(cut + 1) };
};

export const shortSha = (sha) => (sha ? sha.slice(0, 7) : '');

export const sessionLabel = (id) => {
  if (id === 'unknown') return 'Unattributed';
  if (id.startsWith('git:')) return `Commit ${id.slice(4, 11)}`;
  return id.length > 28 ? `${id.slice(0, 12)}…${id.slice(-8)}` : id;
};

// "Ada Lovelace <ada@example.com>" reads as "Ada Lovelace".
export const personName = (author) => (author ? author.replace(/\s*<[^>]*>\s*$/, '') || author : '');

export const snippet = (text, max = 120) => (text.length > max ? `${text.slice(0, max - 1)}…` : text);
