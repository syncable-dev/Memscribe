// Every file the agents touched, and every edit with the reasons behind it.

import { api } from '../api.js';
import { html, setHtml } from '../html.js';
import { icon } from '../icons.js';
import {
  editCard,
  emptyState,
  fileRow,
  mountPagedList,
  pageHead,
  searchField,
  segmented,
  syncSearch,
  wireSearch,
} from '../components.js';
import { withParams } from '../router.js';

const tabOf = (params) => (params.get('tab') === 'edits' ? 'edits' : 'files');

const tabs = (params) =>
  segmented(
    [
      { label: 'Files', href: withParams({ tab: null, path: null, open: null }), active: tabOf(params) === 'files' },
      { label: 'Edits', href: withParams({ tab: 'edits', open: null }), active: tabOf(params) === 'edits' },
    ],
    'Show',
  );

const pathChip = (path) =>
  path
    ? html`<a class="filter-chip" href="${withParams({ path: null, open: null })}" title="Show every file">${icon('file', 13)}<span>${path}</span>${icon('x', 13)}</a>`
    : '';

const listFiles = (query) => {
  let busiest = 1;
  return {
    fetchPage: async (offset) => {
      const page = await api.files({ q: query.q, offset });
      if (offset === 0) busiest = page.items[0]?.edits ?? 1;
      return page;
    },
    renderItem: (file) => fileRow(file, busiest),
    noun: ['file', 'files'],
    empty: emptyState({ iconName: 'file', title: 'No files match', body: 'Try another part of the path.' }),
  };
};

const listEdits = (query) => ({
  fetchPage: (offset) => api.episodes({ q: query.q, path: query.path, session: query.session, offset }),
  renderItem: editCard,
  noun: ['edit', 'edits'],
  empty: emptyState({ iconName: 'file-diff', title: 'No edits match', body: 'Try fewer words, or clear the file filter.' }),
});

let host = null;

export default {
  title: 'Edits',

  render(target, route) {
    host = target;
    setHtml(host, html`
      ${pageHead('Edits', 'Every file the agents touched, and the decisions behind each change.')}
      <div class="toolbar">
        <div data-tabs></div>
        ${searchField(route.params.get('q') ?? '', 'Search paths and what the agent said…')}
        <div data-path></div>
      </div>
      <p class="result-count" data-count></p>
      <div data-list></div>
      <div data-footer></div>`);
    wireSearch(host);
    return this.update(route);
  },

  update(route) {
    const params = route.params;
    syncSearch(host, route);
    setHtml(host.querySelector('[data-tabs]'), tabs(params));
    const showingEdits = tabOf(params) === 'edits';
    setHtml(host.querySelector('[data-path]'), showingEdits ? pathChip(params.get('path')) : '');
    const list = host.querySelector('[data-list]');
    list.className = showingEdits ? 'stack' : 'file-list';
    const query = { q: params.get('q'), path: params.get('path'), session: params.get('session') };
    return mountPagedList({ host, ...(showingEdits ? listEdits(query) : listFiles(query)) });
  },
};
