// Every decision, newest first, filterable by origin and by the human's stand.

import { api } from '../api.js';
import { html, setHtml } from '../html.js';
import {
  decisionCard,
  emptyState,
  mountPagedList,
  pageHead,
  searchField,
  segmented,
  syncSearch,
  wireSearch,
} from '../components.js';
import { withParams } from '../router.js';

const KINDS = [
  { label: 'All', changes: { ban: null, stand: null } },
  { label: 'Bans', changes: { ban: '1', stand: null } },
  { label: 'Rules', changes: { ban: null, stand: 'rule' } },
  { label: 'Requests', changes: { ban: null, stand: 'request' } },
  { label: 'Approvals', changes: { ban: null, stand: 'approval' } },
  { label: 'Answers', changes: { ban: null, stand: 'answer' } },
];

const ORIGINS = [
  { label: 'Any origin', value: null },
  { label: 'Conversation', value: 'conversation', dot: 'tone-talk' },
  { label: 'Git commit', value: 'git_commit', dot: 'tone-session' },
  { label: 'Governance', value: 'governance', dot: 'tone-edit' },
];

const isKind = (params, changes) =>
  (params.get('ban') ?? null) === changes.ban && (params.get('stand') ?? null) === changes.stand;

const filters = (params) => html`
  ${segmented(
    KINDS.map((k) => ({ label: k.label, href: withParams({ ...k.changes, open: null }), active: isKind(params, k.changes) })),
    'Kind of decision',
  )}
  ${segmented(
    ORIGINS.map((o) => ({ label: o.label, dot: o.dot, href: withParams({ origin: o.value, open: null }), active: (params.get('origin') ?? null) === o.value })),
    'Origin',
  )}`;

const FILTER_KEYS = ['q', 'origin', 'ban', 'stand', 'session'];

let host = null;

export default {
  title: 'Decisions',

  render(target, route) {
    host = target;
    setHtml(host, html`
      ${pageHead('Decisions', 'What was decided, who decided it, and what it changed.')}
      <div class="toolbar">
        ${searchField(route.params.get('q') ?? '', 'Search decisions, options, commits…')}
        <div class="toolbar-filters" data-filters></div>
      </div>
      <p class="result-count" data-count></p>
      <div class="stack" data-list></div>
      <div data-footer></div>`);
    wireSearch(host);
    return this.update(route);
  },

  update(route) {
    syncSearch(host, route);
    setHtml(host.querySelector('[data-filters]'), filters(route.params));
    const query = Object.fromEntries(FILTER_KEYS.map((key) => [key, route.params.get(key)]));
    return mountPagedList({
      host,
      fetchPage: (offset) => api.decisions({ ...query, offset }),
      renderItem: decisionCard,
      noun: ['decision', 'decisions'],
      empty: emptyState({
        iconName: 'diamond',
        title: 'No decisions match',
        body: 'Try fewer words, or another kind or origin.',
      }),
    });
  },
};
