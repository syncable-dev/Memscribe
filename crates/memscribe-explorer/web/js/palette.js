// ⌘K: one search box over decisions, sessions, files and conversations.

import { api } from './api.js';
import { html, setHtml } from './html.js';
import { icon } from './icons.js';
import { ORIGIN_LABELS, plural, relativeTime, sessionLabel, snippet, splitPath } from './format.js';
import { hrefFor, navigate, updateParams } from './router.js';

const SEARCH_DELAY_MS = 140;

const root = () => document.getElementById('palette');
const input = () => root().querySelector('input');
const resultsBox = () => root().querySelector('.palette-results');

let results = [];
let active = 0;
let searchToken = 0;
let timer;

export const isPaletteOpen = () => !root().hidden;

export const openPalette = () => {
  root().hidden = false;
  input().value = '';
  results = [];
  showHint();
  input().focus();
};

export const closePalette = () => {
  root().hidden = true;
};

const hits = (found) => [
  ...found.decisions.items.map((d) => ({
    group: 'Decisions',
    iconName: d.is_ban ? 'ban' : 'diamond',
    tone: d.is_ban ? 'ban' : 'accent',
    title: d.epitome,
    detail: `${ORIGIN_LABELS[d.origin] ?? d.origin} · ${relativeTime(d.timestamp)}`,
    act: () => updateParams({ open: d.id }),
  })),
  ...found.sessions.items.map((s) => ({
    group: 'Sessions',
    iconName: s.kind === 'git_commit' ? 'commit' : 'layers',
    tone: 'session',
    title: s.title ?? sessionLabel(s.id),
    detail: `${sessionLabel(s.id)} · ${plural(s.decisions, 'decision')}`,
    act: () => navigate(hrefFor('sessions', { id: s.id })),
  })),
  ...found.files.items.map((f) => ({
    group: 'Files',
    iconName: 'file',
    tone: 'edit',
    title: splitPath(f.path).name,
    detail: `${splitPath(f.path).dir || './'} · ${plural(f.edits, 'edit')}`,
    act: () => navigate(hrefFor('edits', { params: { tab: 'edits', path: f.path } })),
  })),
  ...found.conversations.items.map((c) => ({
    group: 'Conversations',
    iconName: 'message',
    tone: 'talk',
    title: snippet(c.segments.map((s) => s.text).join(''), 140),
    detail: sessionLabel(c.session),
    act: () => updateParams({ open: c.id }),
  })),
];

const showHint = () =>
  setHtml(resultsBox(), html`<p class="palette-hint">Search what was decided, which files changed, and who said what.</p>`);

const render = () => {
  if (!results.length) {
    setHtml(resultsBox(), html`<p class="palette-hint">Nothing captured matches.</p>`);
    return;
  }
  let lastGroup = null;
  setHtml(
    resultsBox(),
    results.map((hit, index) => {
      const heading = hit.group !== lastGroup ? html`<div class="palette-group">${hit.group}</div>` : '';
      lastGroup = hit.group;
      return html`${heading}<div class="palette-item ${index === active ? 'is-active' : ''}" role="option" aria-selected="${index === active}" data-index="${index}">
        <span class="palette-icon tone-${hit.tone}">${icon(hit.iconName, 15)}</span>
        <span class="palette-text"><span class="palette-title">${hit.title}</span><span class="palette-detail">${hit.detail}</span></span>
        ${icon('arrow-right', 14)}
      </div>`;
    }),
  );
};

const highlight = (index, { scroll }) => {
  active = index;
  for (const item of resultsBox().querySelectorAll('[data-index]')) {
    const on = Number(item.dataset.index) === index;
    item.classList.toggle('is-active', on);
    item.setAttribute('aria-selected', String(on));
  }
  if (scroll) resultsBox().querySelector('.is-active')?.scrollIntoView({ block: 'nearest' });
};

const search = async (text) => {
  const token = ++searchToken;
  if (!text.trim()) {
    results = [];
    showHint();
    return;
  }
  try {
    const found = await api.search(text);
    if (token !== searchToken) return;
    results = hits(found);
    active = 0;
    render();
  } catch (error) {
    if (token === searchToken) setHtml(resultsBox(), html`<p class="palette-hint">${error.message}</p>`);
  }
};

const activate = (index) => {
  const hit = results[index];
  if (!hit) return;
  closePalette();
  hit.act();
};

const onKey = (event) => {
  if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
    event.preventDefault();
    if (!results.length) return;
    const step = event.key === 'ArrowDown' ? 1 : -1;
    highlight((active + step + results.length) % results.length, { scroll: true });
  } else if (event.key === 'Enter') {
    event.preventDefault();
    activate(active);
  } else if (event.key === 'Escape') {
    event.preventDefault();
    closePalette();
  }
};

const typingIn = (target) => target.closest?.('input, textarea, [contenteditable="true"]');

export const installPalette = () => {
  setHtml(root(), html`
    <div class="palette" role="dialog" aria-modal="true" aria-label="Search everything">
      <label class="palette-input">${icon('search', 18)}
        <input type="search" placeholder="Search decisions, files, sessions, conversations…" aria-label="Search everything" autocomplete="off" spellcheck="false">
      </label>
      <div class="palette-results" role="listbox"></div>
      <footer class="palette-foot"><span><kbd>↑</kbd><kbd>↓</kbd> move</span><span><kbd>↵</kbd> open</span><span><kbd>esc</kbd> close</span></footer>
    </div>`);
  input().addEventListener('input', () => {
    clearTimeout(timer);
    timer = setTimeout(() => search(input().value), SEARCH_DELAY_MS);
  });
  input().addEventListener('keydown', onKey);
  root().addEventListener('click', (event) => {
    if (event.target === root()) closePalette();
    const item = event.target.closest('[data-index]');
    if (item) activate(Number(item.dataset.index));
  });
  root().addEventListener('mousemove', (event) => {
    const item = event.target.closest('[data-index]');
    if (item && Number(item.dataset.index) !== active) highlight(Number(item.dataset.index), { scroll: false });
  });
  document.addEventListener('keydown', (event) => {
    const shortcut = (event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k';
    if (shortcut) {
      event.preventDefault();
      isPaletteOpen() ? closePalette() : openPalette();
    } else if (event.key === '/' && !typingIn(event.target) && !isPaletteOpen()) {
      event.preventDefault();
      openPalette();
    }
  });
};
