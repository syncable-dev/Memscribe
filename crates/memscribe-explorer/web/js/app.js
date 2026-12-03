// The shell: navigation, theme, the live-update check, and routing each URL
// to its screen.

import { api } from './api.js';
import { html, setHtml } from './html.js';
import { icon } from './icons.js';
import { formatNumber, plural, relativeTime, splitPath } from './format.js';
import { closeDrawer, isDrawerOpen, refreshDrawer, syncDrawer } from './drawer.js';
import { closePalette, installPalette, isPaletteOpen, openPalette } from './palette.js';
import { currentRoute, onRouteChange, updateParams } from './router.js';
import overview from './views/overview.js';
import sessions from './views/sessions.js';
import decisions from './views/decisions.js';
import conversations from './views/conversations.js';
import edits from './views/edits.js';

const VIEWS = { overview, sessions, decisions, conversations, edits };

const NAV = [
  { view: 'overview', label: 'Overview', iconName: 'grid' },
  { view: 'sessions', label: 'Sessions', iconName: 'layers', count: (t) => t.agent_sessions + t.git_commits },
  { view: 'decisions', label: 'Decisions', iconName: 'diamond', count: (t) => t.decisions },
  { view: 'conversations', label: 'Conversations', iconName: 'message', count: (t) => t.conversations },
  { view: 'edits', label: 'Edits', iconName: 'file-diff', count: (t) => t.episodes },
];

const POLL_MS = 4000;
const THEME_KEY = 'memscribe-explorer-theme';

const $ = (id) => document.getElementById(id);

let mounted = { key: null, listKey: null };
let servedVersion = null;

// --- theme ------------------------------------------------------------------

const preferredTheme = () =>
  localStorage.getItem(THEME_KEY) ?? (matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark');

const applyTheme = (theme) => {
  document.documentElement.dataset.theme = theme;
  setHtml($('theme-toggle'), icon(theme === 'dark' ? 'sun' : 'moon', 16));
  $('theme-toggle').setAttribute('aria-label', theme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme');
};

const toggleTheme = () => {
  const next = document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark';
  localStorage.setItem(THEME_KEY, next);
  applyTheme(next);
};

// --- chrome -----------------------------------------------------------------

const renderNav = () =>
  setHtml(
    $('nav'),
    NAV.map(
      (item) => html`<a href="#/${item.view === 'overview' ? '' : item.view}" data-view="${item.view}">
        ${icon(item.iconName, 16)}<span>${item.label}</span><span class="nav-count" data-count="${item.view}"></span>
      </a>`,
    ),
  );

const markActiveNav = (view) => {
  for (const link of $('nav').querySelectorAll('a')) {
    const active = link.dataset.view === view;
    link.classList.toggle('is-active', active);
    if (active) link.setAttribute('aria-current', 'page');
    else link.removeAttribute('aria-current');
  }
};

const renderStoreCard = (store) =>
  setHtml(
    $('store-card'),
    html`<div class="store-name">${icon('database', 14)}<span title="${store.path}">${splitPath(store.path).name}</span></div>
      <div class="store-meta">${store.format === 'sqlite' ? 'SQLite' : 'NDJSON'} · ${plural(store.nodes, 'node')}</div>
      <div class="store-meta" title="${store.loaded_at}">Read ${relativeTime(store.loaded_at)}</div>
      ${store.unreadable ? html`<div class="store-warning">${icon('alert', 13)}${plural(store.unreadable, 'record')} could not be read</div>` : ''}`,
  );

const refreshChrome = async () => {
  try {
    const o = await api.overview();
    servedVersion = o.store.version;
    renderStoreCard(o.store);
    for (const item of NAV.filter((n) => n.count)) {
      const slot = $('nav').querySelector(`[data-count="${item.view}"]`);
      if (slot) slot.textContent = formatNumber(item.count(o.totals));
    }
    setLive(true);
  } catch {
    setLive(false);
  }
};

// --- live updates -----------------------------------------------------------

const setLive = (reachable) => {
  $('live-status').classList.toggle('is-offline', !reachable);
  $('live-status').title = reachable ? 'Watching the store for new captures' : 'The explorer is not answering';
  setHtml($('live-status'), html`<span class="pulse"></span>${reachable ? 'Live' : 'Offline'}`);
};

const checkForNewCaptures = async () => {
  if (document.hidden) return;
  try {
    const { version } = await api.version();
    setLive(true);
    if (servedVersion !== null && version !== servedVersion) $('new-captures').hidden = false;
  } catch {
    setLive(false);
  }
};

const showNewCaptures = async () => {
  $('new-captures').hidden = true;
  mounted = { key: null, listKey: null };
  await refreshChrome();
  await handleRoute();
  refreshDrawer();
};

// --- routing ----------------------------------------------------------------

const listKeyOf = (params) => {
  const listParams = new URLSearchParams(params);
  listParams.delete('open');
  return listParams.toString();
};

const handleRoute = async () => {
  const route = currentRoute();
  const view = VIEWS[route.view] ?? overview;
  const key = `${route.view}/${route.id ?? ''}`;
  const listKey = listKeyOf(route.params);
  markActiveNav(VIEWS[route.view] ? route.view : 'overview');
  syncDrawer(route);

  if (key === mounted.key && listKey === mounted.listKey) return;
  const sameScreen = key === mounted.key && view.update;
  mounted = { key, listKey };
  if (sameScreen) {
    await view.update(route);
    return;
  }
  document.title = `${view.title} · Memscribe Explorer`;
  // Each render gets a fresh host, so a slow earlier render lands nowhere.
  const host = document.createElement('div');
  host.className = 'screen';
  $('view').replaceChildren(host);
  window.scrollTo(0, 0);
  await view.render(host, route);
};

// --- events -----------------------------------------------------------------

const copy = async (button) => {
  try {
    await navigator.clipboard.writeText(button.dataset.copy);
    button.classList.add('is-done');
    setTimeout(() => button.classList.remove('is-done'), 1200);
  } catch {
    button.title = 'Copy failed — select the text instead';
  }
};

const installEvents = () => {
  document.addEventListener('click', (event) => {
    const copyButton = event.target.closest('[data-copy]');
    if (copyButton) return void copy(copyButton);
    if (event.target.closest('[data-close]')) return void closeDrawer();
    if (event.target.closest('a, button, input, summary, details')) return;
    const opener = event.target.closest('[data-open]');
    if (opener && !window.getSelection()?.toString()) updateParams({ open: opener.dataset.open });
  });
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && !isPaletteOpen() && isDrawerOpen()) closeDrawer();
    const opener = event.target.closest?.('[data-open]');
    if (opener && event.target === opener && (event.key === 'Enter' || event.key === ' ')) {
      event.preventDefault();
      updateParams({ open: opener.dataset.open });
    }
  });
  $('drawer-scrim').addEventListener('click', closeDrawer);
  $('theme-toggle').addEventListener('click', toggleTheme);
  $('search-trigger').addEventListener('click', () => (isPaletteOpen() ? closePalette() : openPalette()));
  $('new-captures').addEventListener('click', showNewCaptures);
};

const boot = async () => {
  applyTheme(preferredTheme());
  setHtml($('search-icon'), icon('search', 15));
  setHtml($('new-captures'), html`${icon('refresh', 14)}New captures — refresh`);
  renderNav();
  installPalette();
  installEvents();
  onRouteChange(handleRoute);
  await refreshChrome();
  await handleRoute();
  setInterval(checkForNewCaptures, POLL_MS);
};

boot();
