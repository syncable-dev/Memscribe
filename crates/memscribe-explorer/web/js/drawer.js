// The side panel that shows one decision, edit or conversation in full — and
// everything it links to. Which node is open lives in the URL (`open=`), so a
// panel can be shared and the back button closes it.

import { api } from './api.js';
import { html, setHtml } from './html.js';
import { icon } from './icons.js';
import {
  FACT_LABELS,
  MARKER_LABELS,
  RELATION_LABELS,
  formatDateTime,
  personName,
  plural,
  relativeTime,
  shortSha,
  splitPath,
} from './format.js';
import {
  badge,
  banBadge,
  conversationCard,
  decisionCard,
  diffStat,
  diffView,
  editCard,
  errorState,
  highlighted,
  markerChip,
  note,
  optionChips,
  originBadge,
  sessionLink,
  skeletonList,
  standBadge,
} from './components.js';
import { hrefFor, updateParams } from './router.js';

const drawer = () => document.getElementById('drawer');
const scrim = () => document.getElementById('drawer-scrim');

let shownId = null;
let requestToken = 0;
let returnFocusTo = null;

export const closeDrawer = () => updateParams({ open: null });

export const isDrawerOpen = () => shownId !== null;

export const syncDrawer = (route) => {
  const id = route.params.get('open');
  if (!id) hide();
  else if (id !== shownId) show(id);
};

export const refreshDrawer = () => {
  if (shownId) show(shownId);
};

const head = (label, tone) => html`
  <header class="drawer-head tone-${tone}">
    <span class="drawer-kind">${label}</span>
    <button class="icon-button" data-close aria-label="Close panel">${icon('x', 16)}</button>
  </header>`;

const section = (title, body, count = 0) => html`
  <section class="drawer-section">
    <h3>${title}${count ? html`<span class="count-pill">${count}</span>` : ''}</h3>
    ${body}
  </section>`;

const fact = (label, value) => html`<div class="fact"><dt>${label}</dt><dd>${value}</dd></div>`;

const show = async (id) => {
  const token = ++requestToken;
  if (!shownId) returnFocusTo = document.activeElement;
  shownId = id;
  setHtml(drawer(), html`${head('Loading…', 'muted')}<div class="drawer-body">${skeletonList(3)}</div>`);
  drawer().classList.add('is-open');
  drawer().setAttribute('aria-hidden', 'false');
  scrim().hidden = false;
  try {
    const panel = await panelFor(id);
    if (token !== requestToken) return;
    setHtml(drawer(), panel);
    drawer().querySelector('.drawer-body').scrollTop = 0;
    drawer().querySelector('[data-close]')?.focus({ preventScroll: true });
  } catch (error) {
    if (token === requestToken) setHtml(drawer(), html`${head('Not found', 'muted')}<div class="drawer-body">${errorState(error)}</div>`);
  }
};

const hide = () => {
  if (!shownId) return;
  shownId = null;
  requestToken += 1;
  drawer().classList.remove('is-open');
  drawer().setAttribute('aria-hidden', 'true');
  scrim().hidden = true;
  returnFocusTo?.focus?.({ preventScroll: true });
  returnFocusTo = null;
};

const panelFor = async (id) => {
  if (id.startsWith('decision:')) return decisionPanel(await api.decision(id));
  if (id.startsWith('episode:')) return editPanel(await api.episode(id));
  if (id.startsWith('conversation:')) return conversationPanel(await api.conversation(id));
  throw new Error(`Nothing captured is called ${id}.`);
};

// --- decision ---------------------------------------------------------------

const standQuote = (stand) => html`
  <blockquote class="quote-human">${stand.words}</blockquote>
  ${stand.replying_to
    ? html`<details class="replying"><summary>What the agent had said</summary><blockquote class="quote-agent">${stand.replying_to}</blockquote></details>`
    : ''}`;

const governanceFacts = (governance, adrKey) => html`
  <dl class="facts">
    ${fact('Document class', governance.doc_class.replaceAll('_', ' '))}
    ${fact('Status', governance.doc_state)}
    ${fact('In effect', governance.governance_effective ? 'Yes' : 'No')}
    ${adrKey ? fact('ADR', adrKey) : ''}
    ${governance.scope?.selectors?.length ? fact('Governs', governance.scope.selectors.map((s) => html`<code>${s}</code> `)) : ''}
  </dl>`;

const decisionPanel = (d) => html`
  ${head(html`${icon(d.is_ban ? 'ban' : 'diamond', 14)}${d.is_ban ? 'Ban' : 'Decision'}`, d.is_ban ? 'ban' : 'accent')}
  <div class="drawer-body">
    <div class="drawer-badges">${originBadge(d.origin)} ${banBadge(d.is_ban)} ${standBadge(d.stand)} ${d.doc_state ? badge(d.doc_state) : ''}</div>
    <h2 class="drawer-title" id="drawer-title">${d.epitome}</h2>
    <dl class="facts">
      ${fact('When', formatDateTime(d.timestamp))}
      ${d.decided_by ? fact('Decided by', personName(d.decided_by)) : ''}
      ${fact('Session', sessionLink(d.session))}
      ${fact('Fact status', FACT_LABELS[d.record.fact_status] ?? d.record.fact_status)}
    </dl>
    ${d.options.length ? section('Options weighed', optionChips(d.options)) : ''}
    ${d.record.stand ? section('In the human’s words', standQuote(d.record.stand)) : ''}
    ${d.record.commit_message ? section('Commit message', html`<pre class="commit-message">${d.record.commit_message}</pre>`) : ''}
    ${d.record.governance ? section('Governance', governanceFacts(d.record.governance, d.record.adr_key)) : ''}
    ${section(
      'What it changed',
      d.edits.length ? html`<div class="stack">${d.edits.map((e) => editCard(e, { viewedSession: d.session }))}</div>` : note('No edits are linked to this decision.'),
      d.edits.length,
    )}
    ${d.conversation
      ? section(
          'Where it was said',
          html`<blockquote class="quote-said">${highlighted(d.conversation.segments)}</blockquote>
            ${d.conversation.transcript ? html`<p class="source-line">${icon('file', 13)}<code>${d.conversation.transcript}</code></p>` : ''}`,
        )
      : ''}
    ${section('Id', html`<code class="id-line">${d.id}</code>`)}
  </div>`;

// --- edit -------------------------------------------------------------------

const sourceLink = (s) => html`
  <div class="source">
    <div class="source-head">
      ${badge(RELATION_LABELS[s.relation] ?? s.relation, s.relation === 'produced' ? 'accent' : 'muted', 'link')}
      <span title="${formatDateTime(s.t_use)} → ${formatDateTime(s.t_gen)}">${relativeTime(s.t_gen)}</span>
      ${s.correlation ? html`<span title="support ${s.correlation.support} · confidence ${s.correlation.confidence} · p ${s.correlation.p}">lift ${s.correlation.lift.toFixed(2)}</span>` : ''}
    </div>
    ${s.decision ? decisionCard(s.decision) : s.conversation ? conversationCard(s.conversation) : html`<code class="id-line">${s.from}</code>`}
  </div>`;

const editPanel = (e) => {
  const { dir, name } = splitPath(e.path);
  return html`
    ${head(html`${icon('file-diff', 14)}Edit`, 'edit')}
    <div class="drawer-body">
      <div class="drawer-badges">${diffStat(e.added, e.removed)} ${e.sha ? badge(shortSha(e.sha), 'muted', 'commit') : ''} ${e.branch ? badge(e.branch) : ''}</div>
      <h2 class="drawer-title path-title" id="drawer-title"><span class="path-dir">${dir}</span>${name}</h2>
      <dl class="facts">
        ${fact('Session', sessionLink(e.session))}
        ${fact('Made', formatDateTime(e.generated_at))}
        ${fact('History', html`<a href="${hrefFor('edits', { params: { tab: 'edits', path: e.path } })}">Every edit to this file ${icon('arrow-right', 12)}</a>`)}
      </dl>
      ${e.narration_full ? section('What the agent said', html`<blockquote class="quote-agent">${e.narration_full}</blockquote>`) : ''}
      ${section('Diff', diffView(e.diff))}
      ${section(
        'Why it changed',
        e.sources.length ? html`<div class="stack">${e.sources.map(sourceLink)}</div>` : note('No decision or conversation is linked to this edit.'),
        e.sources.length,
      )}
      ${section('Id', html`<code class="id-line">${e.id}</code>`)}
    </div>`;
};

// --- conversation -----------------------------------------------------------

const markerLegend = (segments) => {
  const marked = segments.filter((s) => s.category);
  if (!marked.length) return note('No commitment marker fired on this span; it was kept as context for an edit.');
  return html`<ul class="legend">${marked.map(
    (s) => html`<li>${markerChip(s.category)}<mark class="marker marker-${s.category}">${s.text}</mark><code>${s.rule_id}</code></li>`,
  )}</ul>`;
};

const conversationPanel = (c) => html`
  ${head(html`${icon('message', 14)}Conversation`, 'talk')}
  <div class="drawer-body">
    <div class="drawer-badges">${c.categories.map(markerChip)}</div>
    <blockquote class="quote-said large" id="drawer-title">${highlighted(c.segments)}</blockquote>
    <dl class="facts">
      ${fact('Session', sessionLink(c.session))}
      ${fact('Turns', c.turn_end - c.turn_start > 1 ? `${c.turn_start}–${c.turn_end - 1}` : String(c.turn_start))}
      ${c.edit_count ? fact('Led to', plural(c.edit_count, 'edit')) : ''}
      ${c.transcript ? fact('Transcript', html`<code>${c.transcript}</code>`) : ''}
    </dl>
    ${section('Why it was kept', markerLegend(c.segments))}
    <p class="source-line muted">${Object.keys(MARKER_LABELS).length} marker categories make up the commitment gate: the rule table that decides which turns become memory.</p>
  </div>`;
