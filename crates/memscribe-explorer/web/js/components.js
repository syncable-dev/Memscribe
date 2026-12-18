// The pieces every screen is built from.

import { appendHtml, html, setHtml } from './html.js';
import { icon } from './icons.js';
import {
  MARKER_LABELS,
  ORIGIN_LABELS,
  STAND_LABELS,
  formatDateTime,
  formatNumber,
  personName,
  plural,
  relativeTime,
  sessionLabel,
  shortSha,
  splitPath,
  timeSpan,
} from './format.js';
import { hrefFor, updateParams } from './router.js';

const LEFT_TO_RIGHT_MARK = '\u200E';

// --- small marks ------------------------------------------------------------

export const badge = (label, tone = 'muted', iconName = null) =>
  html`<span class="badge tone-${tone}">${iconName ? icon(iconName, 12) : ''}${label}</span>`;

const ORIGIN_STYLE = {
  conversation: ['talk', 'message'],
  git_commit: ['session', 'commit'],
  governance: ['edit', 'scroll'],
};

export const originBadge = (origin) => {
  const [tone, iconName] = ORIGIN_STYLE[origin] ?? ['muted', null];
  return badge(ORIGIN_LABELS[origin] ?? origin, tone, iconName);
};

export const standBadge = (stand) => (stand ? badge(STAND_LABELS[stand] ?? stand, 'muted', 'user') : '');

export const banBadge = (isBan) => (isBan ? badge('Ban', 'ban', 'ban') : '');

export const markerChip = (category) =>
  html`<span class="marker-chip marker-${category}"><span class="dot"></span>${MARKER_LABELS[category] ?? category}</span>`;

export const sessionLink = (session) =>
  html`<a class="session-link" href="${hrefFor('sessions', { id: session })}">${icon('layers', 13)}${sessionLabel(session)}</a>`;

export const optionChips = (options) =>
  options?.length
    ? html`<div class="options">${options.map(
        (o) => html`<span class="option ${o.chosen ? 'is-chosen' : 'is-rejected'}">${icon(o.chosen ? 'check' : 'x', 12)}${o.text}</span>`,
      )}</div>`
    : '';

const DIFFSTAT_BLOCKS = 5;

export const diffStat = (added, removed) => {
  const total = added + removed;
  // Nothing counted means no diff was captured (a git-mined edit), not an empty change.
  if (!total) return '';
  const greens = total ? Math.round((added / total) * DIFFSTAT_BLOCKS) : 0;
  const reds = total ? DIFFSTAT_BLOCKS - greens : 0;
  const blocks = [
    ...Array(greens).fill('add'),
    ...Array(reds).fill('del'),
    ...Array(DIFFSTAT_BLOCKS - greens - reds).fill('none'),
  ];
  return html`<span class="diffstat" title="${formatNumber(added)} added, ${formatNumber(removed)} removed">
    <span class="add">+${formatNumber(added)}</span><span class="del">−${formatNumber(removed)}</span>
    <span class="diffstat-blocks">${blocks.map((kind) => html`<i class="${kind}"></i>`)}</span>
  </span>`;
};

export const highlighted = (segments) =>
  segments.map((s) =>
    s.category
      ? html`<mark class="marker marker-${s.category}" title="${MARKER_LABELS[s.category] ?? s.category} · ${s.rule_id}">${s.text}</mark>`
      : s.text,
  );

const pathParts = (path) => {
  const { dir, name } = splitPath(path);
  // The directory is laid out right-to-left so a long one loses its start,
  // not its end; the marks keep its slashes where they belong.
  const ltr = dir ? `${LEFT_TO_RIGHT_MARK}${dir}${LEFT_TO_RIGHT_MARK}` : '';
  return html`<span class="path" title="${dir}${name}"><span class="path-dir">${ltr}</span><span class="path-name">${name}</span></span>`;
};

// --- cards ------------------------------------------------------------------

// A card inside a session's own timeline need not name that session again.
const sessionLinkElsewhere = (session, viewedSession) => (session === viewedSession ? '' : sessionLink(session));

export const decisionCard = (d, { viewedSession } = {}) => html`
  <article class="card decision-card ${d.is_ban ? 'is-ban' : ''}" tabindex="0" data-open="${d.id}">
    <div class="card-top">
      ${originBadge(d.origin)} ${banBadge(d.is_ban)} ${standBadge(d.stand)}
      ${d.doc_state ? badge(d.doc_state) : ''}
      <span class="card-time" title="${formatDateTime(d.timestamp)}">${relativeTime(d.timestamp)}</span>
    </div>
    <p class="card-title">${d.epitome}</p>
    ${optionChips(d.options)}
    <div class="card-meta">
      ${d.decided_by ? html`<span>${icon('user', 13)}${personName(d.decided_by)}</span>` : ''}
      ${sessionLinkElsewhere(d.session, viewedSession)}
      ${d.edit_count
        ? html`<span class="meta-strong tone-edit">${icon('file-diff', 13)}${plural(d.edit_count, 'edit')}</span>`
        : html`<span class="meta-faint">No linked edits</span>`}
    </div>
  </article>`;

const turnLabel = (c) =>
  c.turn_end - c.turn_start > 1 ? `turns ${c.turn_start}–${c.turn_end - 1}` : `turn ${c.turn_start}`;

export const conversationCard = (c, { viewedSession } = {}) => html`
  <article class="card conversation-card" tabindex="0" data-open="${c.id}">
    <div class="card-top">
      ${sessionLinkElsewhere(c.session, viewedSession)}
      <span class="card-time">${turnLabel(c)}</span>
    </div>
    <p class="said">${highlighted(c.segments)}${c.truncated ? '…' : ''}</p>
    <div class="card-meta">
      ${c.categories.map(markerChip)}
      ${c.edit_count ? html`<span class="meta-strong tone-edit">${icon('file-diff', 13)}${plural(c.edit_count, 'edit')}</span>` : ''}
    </div>
  </article>`;

export const editCard = (e, { viewedSession } = {}) => html`
  <article class="card edit-card" tabindex="0" data-open="${e.id}">
    <div class="edit-head">
      <span class="file-icon">${icon('file', 16)}</span>
      ${pathParts(e.path)}
      ${diffStat(e.added, e.removed)}
    </div>
    ${e.narration ? html`<p class="narration">${e.narration}</p>` : ''}
    <div class="card-meta">
      ${e.sha ? html`<span class="mono">${icon('commit', 13)}${shortSha(e.sha)}${e.branch ? ` · ${e.branch}` : ''}</span>` : ''}
      ${sessionLinkElsewhere(e.session, viewedSession)}
      ${e.generated_at ? html`<span title="${formatDateTime(e.generated_at)}">${icon('clock', 13)}${relativeTime(e.generated_at)}</span>` : ''}
      ${e.source_count ? html`<span class="meta-strong tone-accent">${icon('link', 13)}${plural(e.source_count, 'reason')}</span>` : ''}
    </div>
  </article>`;

export const compactEditRow = (e) => html`
  <div class="compact-edit" tabindex="0" data-open="${e.id}">
    ${icon('file', 14)} ${pathParts(e.path)} ${diffStat(e.added, e.removed)}
  </div>`;

export const fileRow = (f, busiest) => html`
  <a class="file-row" href="${hrefFor('edits', { params: { tab: 'edits', path: f.path } })}">
    <span class="file-icon">${icon('file', 16)}</span>
    ${pathParts(f.path)}
    <span class="file-bar" aria-hidden="true"><span style="width:${Math.max(4, (f.edits / Math.max(busiest, 1)) * 100)}%"></span></span>
    <span class="file-stats">
      <strong>${plural(f.edits, 'edit')}</strong>
      ${f.decisions ? html`<span class="tone-accent">${plural(f.decisions, 'decision')}</span>` : ''}
    </span>
    ${diffStat(f.added, f.removed)}
  </a>`;

export const sessionCard = (s) => html`
  <a class="card session-card" href="${hrefFor('sessions', { id: s.id })}">
    <div class="card-top">
      ${s.kind === 'git_commit' ? badge('Git commit', 'session', 'commit') : badge('Agent session', 'talk', 'message')}
      <span class="card-time">${timeSpan(s.started_at, s.ended_at)}</span>
    </div>
    <p class="card-title">${s.title ? (s.kind === 'agent' ? `“${s.title}”` : s.title) : sessionLabel(s.id)}</p>
    <div class="card-meta">
      <span class="mono">${sessionLabel(s.id)}</span>
      ${s.transcript ? html`<span title="${s.transcript}">${icon('file', 13)}${splitPath(s.transcript).name}</span>` : ''}
    </div>
    <div class="session-counts">
      <span class="tone-talk" title="Conversation spans">${icon('message', 13)}${formatNumber(s.conversations)}</span>
      <span class="tone-accent" title="Decisions">${icon('diamond', 13)}${formatNumber(s.decisions)}</span>
      <span class="tone-edit" title="Edits">${icon('file-diff', 13)}${formatNumber(s.episodes)}</span>
    </div>
  </a>`;

// --- larger pieces ----------------------------------------------------------

const diffLineKind = (line) => {
  if (line.startsWith('@@')) return 'hunk';
  if (line.startsWith('+++') || line.startsWith('---')) return 'file';
  if (line.startsWith('+')) return 'add';
  if (line.startsWith('-')) return 'del';
  return 'ctx';
};

export const diffView = (text) => {
  if (!text) return note('No diff content was captured for this edit — only that the file changed.');
  return html`<div class="diff" role="region" aria-label="Diff">${text.split('\n').map((line) => {
    const kind = diffLineKind(line);
    const sign = kind === 'add' || kind === 'del' ? line[0] : '';
    return html`<div class="diff-line diff-${kind}"><span class="sign">${sign}</span><span class="code">${(sign ? line.slice(1) : line) || ' '}</span></div>`;
  })}</div>`;
};

const BUCKET_WORDS = { day: 'per day', week: 'per week', month: 'per month' };

const chartLabel = (start, bucket) => {
  const date = new Date(`${start}T00:00:00`);
  const options = bucket === 'month' ? { month: 'short', year: 'numeric' } : { month: 'short', day: 'numeric' };
  return date.toLocaleDateString(undefined, options);
};

export const activityChart = (activity) => {
  const points = activity.points;
  if (!points.length) return note('No dated decisions yet.');
  const peak = Math.max(1, ...points.map((p) => p.decisions));
  const ticks = [points[0], points[Math.floor(points.length / 2)], points[points.length - 1]];
  return html`
    <div class="chart" aria-label="Decisions ${BUCKET_WORDS[activity.bucket]}">
      <div class="chart-peak">${formatNumber(peak)}</div>
      <div class="chart-bars">${points.map((p) => {
        const height = p.decisions ? Math.max(6, (p.decisions / peak) * 100) : 0;
        const banShare = p.decisions ? (p.bans / p.decisions) * 100 : 0;
        const tip = `${chartLabel(p.start, activity.bucket)} · ${plural(p.decisions, 'decision')}${p.bans ? `, ${plural(p.bans, 'ban')}` : ''}`;
        return html`<div class="chart-col" data-tip="${tip}"><div class="chart-bar" style="height:${height}%"><span class="chart-ban" style="height:${banShare}%"></span></div></div>`;
      })}</div>
      <div class="chart-axis">${ticks.map((p) => html`<span>${chartLabel(p.start, activity.bucket)}</span>`)}</div>
    </div>`;
};

export const bucketWords = (bucket) => BUCKET_WORDS[bucket] ?? '';

export const meterRows = (tallies, labelOf, toneOf) => {
  const total = tallies.reduce((sum, t) => sum + t.count, 0);
  if (!total) return note('Nothing yet.');
  return html`<div class="meters">${tallies.map((t) => {
    const share = (t.count / total) * 100;
    return html`<div class="meter ${toneOf(t.key)}">
      <div class="meter-label"><span class="dot"></span>${labelOf(t.key)}</div>
      <div class="meter-value">${formatNumber(t.count)}<span>${Math.round(share)}%</span></div>
      <div class="meter-track"><span style="width:${share}%"></span></div>
    </div>`;
  })}</div>`;
};

export const statTile = ({ href, iconName, tone, label, value, detail }) => html`
  <a class="stat tone-${tone}" href="${href}">
    <span class="stat-icon">${icon(iconName, 16)}</span>
    <span class="stat-value">${formatNumber(value)}</span>
    <span class="stat-label">${label}</span>
    ${detail ? html`<span class="stat-detail">${detail}</span>` : ''}
  </a>`;

export const pageHead = (title, subtitle, aside = '') => html`
  <header class="page-head">
    <div><h1>${title}</h1>${subtitle ? html`<p>${subtitle}</p>` : ''}</div>
    ${aside}
  </header>`;

export const panel = (title, body, { aside = '', subtitle = '' } = {}) => html`
  <section class="panel">
    <div class="panel-head"><div><h2>${title}</h2>${subtitle ? html`<p>${subtitle}</p>` : ''}</div>${aside}</div>
    ${body}
  </section>`;

export const note = (text) => html`<p class="note">${text}</p>`;

export const commandLine = (command) => html`
  <div class="command">${icon('terminal', 14)}<code>${command}</code>
    <button class="icon-button small" data-copy="${command}" aria-label="Copy command">${icon('copy', 14)}</button>
  </div>`;

export const emptyState = ({ iconName = 'search', title, body, commands = [] }) => html`
  <div class="empty">
    <div class="empty-icon">${icon(iconName, 22)}</div>
    <h3>${title}</h3>
    ${body ? html`<p>${body}</p>` : ''}
    ${commands.length ? html`<div class="commands">${commands.map(commandLine)}</div>` : ''}
  </div>`;

export const errorState = (error) =>
  emptyState({ iconName: 'alert', title: 'Could not load this', body: error?.message ?? String(error) });

export const skeletonList = (count = 4) =>
  html`<div class="skeletons" aria-busy="true">${Array.from({ length: count }, () => html`<div class="skeleton"></div>`)}</div>`;

// --- toolbars ---------------------------------------------------------------

export const searchField = (value, placeholder) => html`
  <label class="search-field">${icon('search', 15)}
    <input type="search" value="${value}" placeholder="${placeholder}" data-search aria-label="${placeholder}" autocomplete="off" spellcheck="false">
  </label>`;

// Typing filters the list in place; the URL follows without stacking history.
export const wireSearch = (host) => {
  const input = host.querySelector('[data-search]');
  let timer;
  input.addEventListener('input', () => {
    clearTimeout(timer);
    timer = setTimeout(() => updateParams({ q: input.value.trim(), open: null }, { replace: true }), 220);
  });
};

export const syncSearch = (host, route) => {
  const input = host.querySelector('[data-search]');
  if (input && document.activeElement !== input) input.value = route.params.get('q') ?? '';
};

export const segmented = (items, label) => html`
  <nav class="segmented" aria-label="${label}">${items.map(
    (item) => html`<a href="${item.href}" class="${item.active ? 'is-active' : ''}" aria-current="${item.active ? 'true' : 'false'}">${item.dot ? html`<span class="dot ${item.dot}"></span>` : ''}${item.label}</a>`,
  )}</nav>`;

// A list that loads a page at a time. Results that arrive after the list was
// asked for something else are dropped.
export const mountPagedList = async ({ host, fetchPage, renderItem, noun, empty }) => {
  const list = host.querySelector('[data-list]');
  const footer = host.querySelector('[data-footer]');
  const count = host.querySelector('[data-count]');
  const token = (host.pagedListToken = (host.pagedListToken ?? 0) + 1);
  const isCurrent = () => host.pagedListToken === token;
  let loaded = 0;

  const loadMore = async () => {
    const page = await fetchPage(loaded);
    if (!isCurrent()) return;
    if (loaded === 0) setHtml(list, '');
    if (!page.total) {
      setHtml(list, empty);
      if (count) setHtml(count, '');
      setHtml(footer, '');
      return;
    }
    appendHtml(list, page.items.map(renderItem));
    loaded += page.items.length;
    if (count) setHtml(count, plural(page.total, noun[0], noun[1]));
    setHtml(
      footer,
      loaded < page.total
        ? html`<div class="pager"><span>Showing ${formatNumber(loaded)} of ${formatNumber(page.total)}</span><button class="button" data-more>Load more</button></div>`
        : '',
    );
  };

  footer.onclick = (event) => {
    if (event.target.closest('[data-more]')) loadMore().catch((error) => setHtml(footer, errorState(error)));
  };
  setHtml(list, skeletonList());
  setHtml(footer, '');
  try {
    await loadMore();
  } catch (error) {
    if (isCurrent()) setHtml(list, errorState(error));
  }
};
