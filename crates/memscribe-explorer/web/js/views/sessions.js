// Sessions, and one session told as a story: what was said, what was
// decided, and what changed — in the order it happened.

import { api } from '../api.js';
import { html, setHtml } from '../html.js';
import { icon } from '../icons.js';
import { formatNumber, plural, sessionLabel, timeSpan } from '../format.js';
import {
  badge,
  compactEditRow,
  conversationCard,
  decisionCard,
  emptyState,
  errorState,
  mountPagedList,
  pageHead,
  searchField,
  segmented,
  sessionCard,
  skeletonList,
  syncSearch,
  wireSearch,
} from '../components.js';
import { hrefFor, withParams } from '../router.js';

// --- the list ---------------------------------------------------------------

const KINDS = [
  { label: 'All', value: null },
  { label: 'Agent sessions', value: 'agent', dot: 'tone-talk' },
  { label: 'Git commits', value: 'git_commit', dot: 'tone-session' },
];

const kindFilter = (params) =>
  segmented(
    KINDS.map((k) => ({ label: k.label, dot: k.dot, href: withParams({ kind: k.value }), active: (params.get('kind') ?? null) === k.value })),
    'Kind of session',
  );

let host = null;

const renderList = (route) => {
  setHtml(host, html`
    ${pageHead('Sessions', 'Every agent session and mined commit, most recent first.')}
    <div class="toolbar">
      ${searchField(route.params.get('q') ?? '', 'Search first words, ids, transcript files…')}
      <div class="toolbar-filters" data-filters></div>
    </div>
    <p class="result-count" data-count></p>
    <div class="card-grid" data-list></div>
    <div data-footer></div>`);
  wireSearch(host);
  return updateList(route);
};

const updateList = (route) => {
  syncSearch(host, route);
  setHtml(host.querySelector('[data-filters]'), kindFilter(route.params));
  return mountPagedList({
    host,
    fetchPage: (offset) => api.sessions({ q: route.params.get('q'), kind: route.params.get('kind'), offset }),
    renderItem: sessionCard,
    noun: ['session', 'sessions'],
    empty: emptyState({ iconName: 'layers', title: 'No sessions match', body: 'Try another word or kind.' }),
  });
};

// --- one session ------------------------------------------------------------

// Runs of consecutive edits read as one step: "edited these files".
const chapters = (timeline) => {
  const steps = [];
  for (const item of timeline) {
    const previous = steps[steps.length - 1];
    if (item.kind === 'episode' && previous?.kind === 'edits') previous.items.push(item);
    else if (item.kind === 'episode') steps.push({ kind: 'edits', items: [item] });
    else steps.push(item);
  }
  return steps;
};

const stepIn = (viewedSession) => (item) => {
  switch (item.kind) {
    case 'conversation':
      return html`<li class="step tone-talk"><span class="step-node">${icon('message', 14)}</span>${conversationCard(item, { viewedSession })}</li>`;
    case 'decision':
      return html`<li class="step step-decision ${item.is_ban ? 'tone-ban' : 'tone-accent'}"><span class="step-node">${icon(item.is_ban ? 'ban' : 'diamond', 14)}</span>${decisionCard(item, { viewedSession })}</li>`;
    default:
      return html`<li class="step tone-edit"><span class="step-node">${icon('file-diff', 14)}</span>
        <div class="card edits-group">
          <div class="step-label">Edited ${plural(item.items.length, 'file')}</div>
          ${item.items.map(compactEditRow)}
        </div></li>`;
  }
};

const sessionHero = (s) => html`
  <a class="back-link" href="${hrefFor('sessions')}">${icon('arrow-left', 14)}All sessions</a>
  <header class="session-hero">
    <div class="drawer-badges">
      ${s.kind === 'git_commit' ? badge('Git commit', 'session', 'commit') : badge('Agent session', 'talk', 'message')}
      <span class="muted">${timeSpan(s.started_at, s.ended_at)}</span>
    </div>
    <h1>${s.title ? (s.kind === 'agent' ? `“${s.title}”` : s.title) : sessionLabel(s.id)}</h1>
    <div class="card-meta">
      <span class="mono">${s.id}</span>
      ${s.transcript ? html`<span class="mono" title="${s.transcript}">${icon('file', 13)}${s.transcript}</span>` : ''}
    </div>
    <div class="session-counts large">
      <span class="tone-talk">${icon('message', 14)}${plural(s.conversations, 'conversation span')}</span>
      <span class="tone-accent">${icon('diamond', 14)}${plural(s.decisions, 'decision')}</span>
      <span class="tone-edit">${icon('file-diff', 14)}${plural(s.episodes, 'edit')}</span>
    </div>
  </header>`;

const renderSession = async (id) => {
  setHtml(host, html`${skeletonList(4)}`);
  try {
    const s = await api.session(id);
    const steps = chapters(s.timeline);
    setHtml(host, html`
      ${sessionHero(s)}
      ${steps.length
        ? html`<ol class="timeline">${steps.map(stepIn(s.id))}</ol>`
        : emptyState({ iconName: 'layers', title: 'This session holds nothing yet' })}
      ${s.timeline_total > s.timeline.length
        ? html`<p class="note">Showing the first ${formatNumber(s.timeline.length)} of ${formatNumber(s.timeline_total)} steps.</p>`
        : ''}`);
  } catch (error) {
    setHtml(host, html`<a class="back-link" href="${hrefFor('sessions')}">${icon('arrow-left', 14)}All sessions</a>${errorState(error)}`);
  }
};

export default {
  title: 'Sessions',

  render(target, route) {
    host = target;
    return route.id ? renderSession(route.id) : renderList(route);
  },

  update(route) {
    return route.id ? renderSession(route.id) : updateList(route);
  },
};
