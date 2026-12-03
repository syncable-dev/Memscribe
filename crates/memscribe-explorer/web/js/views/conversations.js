// The gated dialogue spans, with the words that tripped the gate marked.

import { api } from '../api.js';
import { html, setHtml } from '../html.js';
import { MARKER_LABELS } from '../format.js';
import {
  conversationCard,
  emptyState,
  mountPagedList,
  pageHead,
  searchField,
  segmented,
  syncSearch,
  wireSearch,
} from '../components.js';
import { withParams } from '../router.js';

const filters = (params) =>
  segmented(
    [
      { label: 'Every marker', href: withParams({ marker: null, open: null }), active: !params.get('marker') },
      ...Object.entries(MARKER_LABELS).map(([key, label]) => ({
        label,
        dot: `marker-${key}`,
        href: withParams({ marker: key, open: null }),
        active: params.get('marker') === key,
      })),
    ],
    'Marker',
  );

const FILTER_KEYS = ['q', 'marker', 'session'];

let host = null;

export default {
  title: 'Conversations',

  render(target, route) {
    host = target;
    setHtml(host, html`
      ${pageHead('Conversations', 'The turns that made it into memory, and the words that let them in.')}
      <div class="toolbar">
        ${searchField(route.params.get('q') ?? '', 'Search what was said…')}
      </div>
      <div class="toolbar-filters scrollable" data-filters></div>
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
      fetchPage: (offset) => api.conversations({ ...query, offset }),
      renderItem: conversationCard,
      noun: ['conversation span', 'conversation spans'],
      empty: emptyState({
        iconName: 'message',
        title: 'No conversations match',
        body: 'Try fewer words, or another marker.',
      }),
    });
  },
};
