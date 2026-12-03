// The dashboard: what was captured, where it came from, and what's moving.

import { api } from '../api.js';
import { html, setHtml } from '../html.js';
import { icon } from '../icons.js';
import { MARKER_LABELS, ORIGIN_LABELS, STAND_LABELS, plural, relativeTime, splitPath } from '../format.js';
import {
  activityChart,
  bucketWords,
  emptyState,
  errorState,
  fileRow,
  meterRows,
  note,
  originBadge,
  pageHead,
  panel,
  skeletonList,
  statTile,
} from '../components.js';
import { hrefFor } from '../router.js';

const ORIGIN_TONES = { conversation: 'tone-talk', git_commit: 'tone-session', governance: 'tone-edit' };

const viewAll = (href, label) => html`<a class="panel-link" href="${href}">${label}${icon('arrow-right', 13)}</a>`;

const sessionMix = (t) =>
  [t.agent_sessions && plural(t.agent_sessions, 'agent session'), t.git_commits && plural(t.git_commits, 'commit')]
    .filter(Boolean)
    .join(' · ') || 'none yet';

const stats = (t) => html`
  <section class="stat-grid">
    ${statTile({ href: hrefFor('decisions'), iconName: 'diamond', tone: 'accent', label: 'Decisions', value: t.decisions, detail: t.bans ? plural(t.bans, 'ban') : 'no bans' })}
    ${statTile({ href: hrefFor('sessions'), iconName: 'layers', tone: 'session', label: 'Sessions', value: t.agent_sessions + t.git_commits, detail: sessionMix(t) })}
    ${statTile({ href: hrefFor('conversations'), iconName: 'message', tone: 'talk', label: 'Conversations', value: t.conversations, detail: 'gated dialogue spans' })}
    ${statTile({ href: hrefFor('edits', { params: { tab: 'edits' } }), iconName: 'file-diff', tone: 'edit', label: 'Edits', value: t.episodes, detail: `+${t.lines_added} −${t.lines_removed} lines` })}
    ${statTile({ href: hrefFor('edits'), iconName: 'file', tone: 'muted', label: 'Files touched', value: t.files, detail: 'across every session' })}
    ${statTile({ href: hrefFor('decisions'), iconName: 'link', tone: 'accent', label: 'Links', value: t.bindings, detail: 'decision → edit bindings' })}
  </section>`;

const recentDecision = (d) => html`
  <div class="recent-row ${d.is_ban ? 'is-ban' : ''}" tabindex="0" data-open="${d.id}">
    <span class="recent-icon">${icon(d.is_ban ? 'ban' : 'diamond', 14)}</span>
    <span class="recent-text">${d.epitome}</span>
    ${originBadge(d.origin)}
    <span class="recent-time">${relativeTime(d.timestamp)}</span>
  </div>`;

const dashboard = (o) => {
  const t = o.totals;
  const busiest = o.top_files[0]?.edits ?? 1;
  return html`
    ${pageHead('Overview', html`Everything captured in <code>${splitPath(o.store.path).name}</code>: ${plural(o.store.nodes, 'node')}, read ${relativeTime(o.store.loaded_at)}.`)}
    ${stats(t)}
    <div class="grid-wide">
      ${panel('Decision activity', activityChart(o.activity), { subtitle: `Decisions ${bucketWords(o.activity.bucket)}; bans in rose.` })}
      ${panel(
        'Where decisions come from',
        html`${meterRows(o.origins, (k) => ORIGIN_LABELS[k] ?? k, (k) => ORIGIN_TONES[k] ?? 'tone-muted')}
          ${o.stands.length ? html`<h3 class="panel-subhead">How the human weighed in</h3>${meterRows(o.stands, (k) => STAND_LABELS[k] ?? k, () => 'tone-accent')}` : ''}`,
      )}
    </div>
    <div class="grid-wide">
      ${panel(
        'Recent decisions',
        o.recent_decisions.length ? html`<div class="recent">${o.recent_decisions.map(recentDecision)}</div>` : note('No decisions yet.'),
        { aside: viewAll(hrefFor('decisions'), 'All decisions') },
      )}
      ${panel(
        'Most-edited files',
        o.top_files.length ? html`<div class="file-list compact">${o.top_files.map((f) => fileRow(f, busiest))}</div>` : note('No edits yet.'),
        { aside: viewAll(hrefFor('edits'), 'All files') },
      )}
    </div>
    ${panel(
      'What tripped the gate',
      meterRows(o.markers, (k) => MARKER_LABELS[k] ?? k, (k) => `marker-${k}`),
      {
        subtitle: 'Commitment markers are the rule-table matches that let a turn into memory.',
        aside: viewAll(hrefFor('conversations'), 'Conversations'),
      },
    )}`;
};

// Commands that write into the store this page is reading. `git` writes NDJSON
// only, so a SQLite store is offered `watch` alone.
const captureCommands = (store) => [
  `memscribe watch --sink ${store.format} --out ${store.path}`,
  ...(store.format === 'ndjson' ? [`memscribe git --repo . --out ${store.path}`] : []),
];

const onboarding = (o) => html`
  ${pageHead('Overview', '')}
  ${emptyState({
    iconName: 'database',
    title: 'Nothing captured yet',
    body: html`<code>${o.store.path}</code> holds no prepared nodes. Capture some with one of these, and this page picks them up on its own.`,
    commands: captureCommands(o.store),
  })}`;

export default {
  title: 'Overview',

  async render(host) {
    setHtml(host, html`${pageHead('Overview', 'Reading the store…')}${skeletonList(3)}`);
    try {
      const o = await api.overview();
      setHtml(host, o.store.nodes ? dashboard(o) : onboarding(o));
    } catch (error) {
      setHtml(host, errorState(error));
    }
  },
};
