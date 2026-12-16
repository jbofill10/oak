// Keyboard navigation.
//
// The window has three panes (sidebar, conversation, changes) and two modes:
// typing, when the cursor is in a text field, and navigating, when plain keys
// move around. Every key lives in BINDS; the key bar and the full list are
// drawn from the same table, so they cannot drift from what the keys do.
//
// Where a key needs a cursor (a session row, a changed file) the cursor is
// plain DOM focus, and scrolling works on whatever is on screen. That keeps
// the panes free of navigation state.
//
// In the diff view the changes pane is the whole window. The sidebar and the
// conversation are out of sight, and of the conversation's pane only the dock
// is left, under the diffs: the composer, the queue and a waiting request.

import { api } from './api';
import { changesFindClear, changesFindStep, changesFindStop } from './lib/changesFind';
import { findClear, findStep } from './lib/find';
import { hintKey, hinting, startHints, stopHints } from './lib/hints';
import { referChange } from './lib/refs';
import { openTabs, rootOf } from './lib/tabs';
import { diffPaged, onlyPanel, panelOf, sidebarShown, useStore, type Pane } from './store';

export type When = 'global' | 'typing' | 'nav' | 'search' | 'hints' | 'dialog' | 'brain' | 'artifacts' | 'queue' | Pane;

export interface Bind {
  /** "j", "G", "C-p" for Ctrl+P, "g g" for a sequence. */
  keys: string[];
  /** How the keys are drawn, when listing each one would be too many. */
  caps?: string[];
  when: When;
  label: string;
  /** Name in the key bar. Binds without one are listed only in the full sheet. */
  bar?: string;
  /** One per key. Returning false leaves the key to the browser. */
  run?: (() => unknown)[];
  /** The key presses the on-screen button marked with it (`data-hotkey`). */
  button?: boolean;
  /** Whether the bar should offer it right now. */
  show?: () => boolean;
  /** Whether the bind is there at all. One that belongs to an experiment is not while that is off. */
  on?: () => boolean;
  /** A key of the conversation that also works in the diff view, where only the dock is left of it. */
  dock?: boolean;
  /** A key held down does it once, not over and over: for what sends or removes something. */
  once?: boolean;
  /**
   * Its names in the list of commands, one per key. A bind of one key goes by
   * its label. One of several without names is left out, as moving about is
   * not a command, and so is any bind with no names here.
   */
  each?: string[];
}

const ORDER: Pane[] = ['sidebar', 'chat', 'changes'];
const ROOT: Record<Pane, string> = { sidebar: '.sidebar', chat: '.main', changes: '.changes' };

const $ = (selector: string) => document.querySelector<HTMLElement>(selector);
const $$ = (selector: string) => Array.from(document.querySelectorAll<HTMLElement>(selector));
const clamp = (n: number, low: number, high: number) => Math.min(Math.max(n, low), high);
/** Once React has drawn whatever the last state change asked for. */
const later = (fn: () => void) => setTimeout(fn, 0);

export function isEditable(el: Element | null): boolean {
  if (el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement) return true;
  if (el instanceof HTMLInputElement) return !['checkbox', 'radio', 'button', 'submit'].includes(el.type);
  return el instanceof HTMLElement && el.isContentEditable;
}

/**
 * The set of keys that applies in a pane. The brain and artifacts panels sit
 * where the changes panel does but have keys of their own, and so does the
 * queue above the composer while the keyboard is on one of its messages.
 */
export function placeOf(s: {
  pane: Pane;
  artifactsOpen: boolean;
  brainOpen: boolean;
  changesOpen: boolean;
  activeId: string | null;
  queueAt: string | null;
}): When {
  if (s.pane === 'chat' && s.activeId && s.queueAt) return 'queue';
  const panel = panelOf(s);
  return s.pane === 'changes' && s.activeId && (panel === 'brain' || panel === 'artifacts') ? panel : s.pane;
}

function paneOf(el: Element | null): Pane | null {
  if (!el) return null;
  if (el.closest('.sidebar')) return 'sidebar';
  if (el.closest('.changes')) return 'changes';
  if (el.closest('.main')) return 'chat';
  return null;
}

// ---- panes ----------------------------------------------------------------

/** Whether the diff view is up: the changes across the whole window. */
const paged = () => diffPaged(useStore.getState());

function focusNow(pane: Pane) {
  const target =
    pane === 'sidebar'
      ? (cursorRow() ?? $('.sidebar .session.active') ?? $('.sidebar [data-nav]') ?? $('.projects'))
      : pane === 'chat'
        ? (chatView() ?? $('.main'))
        : ($('.changes-body') ?? $('.brain-queue') ?? $('.artifact-view') ?? $('.artifact-list') ?? $('.changes'));
  target?.focus({ preventScroll: true });
  useStore.setState({ pane, insert: false });
}

/** Put the keyboard in a pane, opening the changes panel or bringing the sidebar back if that is where it is going. */
export function focusPane(pane: Pane) {
  const s = useStore.getState();
  if (pane === 'sidebar' && !sidebarShown(s)) {
    s.setPrefs({ sidebarOpen: true });
    later(() => focusNow('sidebar'));
    return;
  }
  if (pane === 'changes' && !$('.changes')) {
    if (!s.activeId || !s.views[s.activeId]) return;
    s.setPrefs(onlyPanel('changes'));
    later(() => focusNow('changes'));
    return;
  }
  focusNow(pane);
}

function movePane(d: number) {
  // The diff view has no sidebar to go to.
  const order = paged() ? ORDER.filter((pane) => pane !== 'sidebar') : ORDER;
  const next = order[order.indexOf(useStore.getState().pane) + d];
  if (next) focusPane(next);
}

/** A conversation is up. Only then can the sidebar be put away: without one it is the way to one. The diff view has none to show. */
const conversing = () => !!useStore.getState().activeId && !paged();

/** Put the sidebar away, or bring it back. The keyboard stays where it is, unless the sidebar had it. */
function toggleSidebar() {
  const s = useStore.getState();
  if (!conversing()) return false;
  s.setPrefs({ sidebarOpen: !s.sidebarOpen });
}

/** In the diff view, put its column of files away or bring it back. */
function toggleFiles() {
  if (!paged()) return false;
  const s = useStore.getState();
  s.setPrefs({ filesOpen: !s.filesOpen });
  later(() => {
    // A file's row in the column may have had the keyboard.
    if (document.activeElement === document.body) focusNow(useStore.getState().pane);
  });
}

/** Put the cursor in the composer. A session still loading takes it when it appears. */
export function compose() {
  useStore.setState({ compose: true, pane: 'chat' });
  $('.composer textarea')?.focus();
}

/** What scrolls in the middle pane: the conversation, its trace, or the list of its subagents. Nothing while the diff view covers them. */
function chatView(): HTMLElement | null {
  return paged() ? null : ($('.timeline') ?? $('.trace') ?? $('.agents'));
}

function scroller(pane: Pane): HTMLElement | null {
  if (pane === 'chat') return chatView();
  return pane === 'changes' ? ($('.changes-body') ?? $('.brain-body') ?? $('.artifact-view') ?? $('.artifact-list')) : null;
}

/** Where `el` starts inside its scroller. */
function offset(view: HTMLElement, el: HTMLElement): number {
  return el.getBoundingClientRect().top - view.getBoundingClientRect().top + view.scrollTop;
}

function scroll(lines: number, pages = 0) {
  const pane = useStore.getState().pane;
  if (pane === 'sidebar') return moveRow(lines + pages * 16);
  const view = scroller(pane);
  if (!view) return false;
  view.scrollBy({ top: lines * 56 + pages * view.clientHeight });
}

function edge(end: boolean) {
  const pane = useStore.getState().pane;
  if (pane === 'sidebar') return moveRow(end ? Infinity : -Infinity);
  const view = scroller(pane);
  if (!view) return false;
  view.scrollTop = end ? view.scrollHeight : 0;
}

/**
 * Scroll to the next or previous of `marks`, leaving `gap` above it. Past the
 * last one it goes to the end, and before the first to the start.
 */
function hop(view: HTMLElement, marks: HTMLElement[], d: number, gap: number) {
  const tops = marks.map((m) => offset(view, m) - gap);
  const at = view.scrollTop;
  // A mark already sitting at the top counts as the current one, not the next.
  const i = d > 0 ? tops.findIndex((t) => t > at + 24) : tops.findLastIndex((t) => t < at - 1);
  view.scrollTop = i >= 0 ? tops[i] : d > 0 ? view.scrollHeight : 0;
}

// ---- sidebar --------------------------------------------------------------

function cursorRow(): HTMLElement | null {
  return document.activeElement?.closest<HTMLElement>('.sidebar [data-nav]') ?? null;
}

function moveRow(d: number) {
  const rows = $$('.sidebar [data-nav]');
  if (!rows.length) return false;
  const from = cursorRow() ?? $('.sidebar .session.active');
  const i = from ? rows.indexOf(from) : -1;
  const next = rows[clamp(i < 0 && Number.isFinite(d) ? 0 : i + d, 0, rows.length - 1)];
  next.focus({ preventScroll: true });
  next.scrollIntoView({ block: 'nearest' });
}

function rowProject(row: HTMLElement | null): string | undefined {
  return row?.closest<HTMLElement>('[data-project]')?.dataset.project;
}

function rowOpen() {
  // Only when the row itself has the cursor: a button inside it keeps its own Enter.
  const row = document.activeElement;
  if (!(row instanceof HTMLElement) || !row.matches('.sidebar [data-nav]')) return false;
  const s = useStore.getState();
  if (row.dataset.session) {
    void s.openSession(row.dataset.session);
    compose();
  } else {
    const project = rowProject(row);
    if (project) s.toggleProject(project);
  }
}

function rowFold(collapse: boolean) {
  const row = cursorRow();
  const project = rowProject(row);
  if (!row || !project) return false;
  const s = useStore.getState();
  if (!!s.collapsed[project] === collapse) return;
  // The row goes away with its project or machine, so the cursor moves up to its head first.
  if (collapse) row.closest('[data-project]')?.querySelector<HTMLElement>('[data-head]')?.focus();
  s.toggleProject(project);
}

/** A session in the project under the cursor, or a discovery or one-shot session there. */
function rowNew(kind?: 'discovery' | 'oneshot') {
  const s = useStore.getState();
  let project = rowProject(cursorRow()) ?? s.app?.sessions.find((x) => x.id === s.activeId)?.project_id;
  // On a machine's row, a session in its Home.
  if (project?.startsWith('machine:')) {
    const host = project.slice('machine:'.length);
    project = s.app?.projects.find((p) => p.home && (p.host_id ?? 'local') === host)?.id;
  }
  if (!project) return false;
  if (kind === 'discovery') s.newDiscovery(project);
  else if (kind === 'oneshot') s.newOneShot(project);
  else s.newSession(project);
}

function rowRename() {
  const id = cursorRow()?.dataset.session;
  if (!id) return false;
  useStore.setState({ renaming: id });
}

/** Put the session under the cursor away. It comes back from the list behind the archive button. */
function rowArchive() {
  const row = cursorRow();
  const id = row?.dataset.session;
  if (!row || !id) return false;
  // The row leaves the sidebar, so the cursor steps to a neighbour first.
  const rows = $$('.sidebar [data-nav]');
  (rows[rows.indexOf(row) + 1] ?? rows[rows.indexOf(row) - 1])?.focus({ preventScroll: true });
  void useStore.getState().archive(id);
}

/** Step through the sessions in the order the sidebar shows them. */
function cycle(d: number) {
  const s = useStore.getState();
  const ids = $$('.sidebar .session').map((el) => el.dataset.session ?? '');
  if (!ids.length) return false;
  // The sidebar lists sessions; the one on screen may be showing any of its tabs.
  const active = rootOf(s.app?.sessions ?? [], s.activeId)?.id;
  const i = active ? ids.indexOf(active) : -1;
  const next = ids[i < 0 ? (d > 0 ? 0 : ids.length - 1) : (i + d + ids.length) % ids.length];
  // Typing stays typing and navigating stays navigating across the switch.
  void s.openSession(next, s.insert);
  later(() => {
    const row = $('.sidebar .session.active');
    row?.scrollIntoView({ block: 'nearest' });
    if (useStore.getState().pane === 'sidebar') row?.focus({ preventScroll: true });
    else if (document.activeElement === document.body) focusNow(useStore.getState().pane);
  });
}

// ---- tabs -----------------------------------------------------------------

/** The tabs of the session on screen, and which of them is showing. */
function tabsNow() {
  const s = useStore.getState();
  // The ones in the strip. `at` is -1 while a tab read from the archive is showing.
  const list = s.activeId ? openTabs(s.app?.sessions ?? [], s.activeId) : [];
  return { list, at: list.findIndex((t) => t.id === s.activeId) };
}

function showTab(pick: (at: number, count: number) => number) {
  const s = useStore.getState();
  const { list, at } = tabsNow();
  const next = list[pick(at, list.length)];
  if (!next || next.id === s.activeId) return false;
  // Typing stays typing and navigating stays navigating across the switch.
  void s.open(next.id, s.insert);
  later(() => {
    if (document.activeElement === document.body) focusNow(useStore.getState().pane);
  });
}

// From a tab that is not in the strip, a step lands on the strip's first or last.
const stepTab = (d: number) => showTab((at, count) => (at < 0 ? (d > 0 ? 0 : count - 1) : (at + d + count) % count));
const manyTabs = () => tabsNow().list.length > 1;

/** Another conversation in the session on screen, on the client of the tab that is showing. */
function newTab() {
  const s = useStore.getState();
  const session = s.app?.sessions.find((x) => x.id === s.activeId);
  if (!session) return false;
  void s.newTab(session.id, session.client_id);
}

// ---- conversation ---------------------------------------------------------

function turn(d: number) {
  const view = chatView();
  if (!view) return false;
  if (view.matches('.trace')) hop(view, $$('.trace-turn'), d, 0);
  else hop(view, $$('.timeline-inner > .msg-user'), d, 16);
}

function openFind() {
  if (!$('.timeline')) return false;
  const { find, activeId } = useStore.getState();
  const blank = { sessionId: activeId, query: '', terms: [], count: 0, index: -1 };
  useStore.setState({ find: { ...(find ?? blank), focus: Date.now() } });
}

/** Clear the find of the pane the keys are in, or else the other pane's. */
function clearFind() {
  const s = useStore.getState();
  if (!s.find && !s.changesFind) return false;
  if (s.changesFind && (s.pane === 'changes' || !s.find)) changesFindClear();
  else findClear();
}

function hasSelection(): boolean {
  const el = document.activeElement;
  if (el instanceof HTMLTextAreaElement || el instanceof HTMLInputElement) return el.selectionStart !== el.selectionEnd;
  return !(window.getSelection()?.isCollapsed ?? true);
}

function interrupt() {
  const s = useStore.getState();
  const state = s.activeId ? s.statuses[s.activeId]?.state : undefined;
  if (state !== 'running' && state !== 'awaiting') return false;
  // With text selected the key is still copy.
  if (hasSelection()) return false;
  api.interrupt(s.activeId!).catch(s.fail);
}

// ---- the queue ------------------------------------------------------------

const queueRows = () => $$('.queue-item');

/** The queued message the keys act on: the one the keyboard is on, or was on when a dialog came up over it. */
function queueRow(): HTMLElement | null {
  const id = useStore.getState().queueAt;
  return id ? (queueRows().find((row) => row.dataset.queued === id) ?? null) : null;
}

/** Whether the conversation on screen has messages waiting in its queue. */
function queued(): boolean {
  const s = useStore.getState();
  return !!s.activeId && (s.views[s.activeId]?.queue.items.length ?? 0) > 0;
}

/** Whether the queue was gone into from the composer. Once it runs out, the keyboard goes back there. */
let queueFromTyping = false;

function queueFocus(row: HTMLElement) {
  row.focus({ preventScroll: true });
  row.scrollIntoView({ block: 'nearest' });
}

/**
 * Put the keyboard on a queued message: the one that goes next, or coming
 * from the composer the last one, which sits right above it.
 */
export function queueEnter(fromTyping = false) {
  const rows = queueRows();
  const row = fromTyping ? rows[rows.length - 1] : rows[0];
  if (!row) return false;
  queueFromTyping = fromTyping;
  queueFocus(row);
}

/** Take the keyboard out of the queue: to the composer, or to the conversation to navigate. */
export function queueLeave(typing = false) {
  if (typing) compose();
  else focusNow('chat');
  // Wherever it went, and even if nothing could take it, it is off the message.
  if (useStore.getState().queueAt) useStore.setState({ queueAt: null });
}

/** The queue ran out under the keyboard, which goes back where it came into the queue from. */
export const queueDone = () => queueLeave(queueFromTyping);

function queueStep(d: number, out = false) {
  const rows = queueRows();
  const row = queueRow();
  if (!row) return false;
  const at = rows.indexOf(row);
  // Down from the last one is the composer, right under it.
  if (out && d > 0 && at === rows.length - 1) return queueLeave(true);
  queueFocus(rows[clamp(at + d, 0, rows.length - 1)]);
}

/** Put the message under the cursor one place down or up. The cursor stays on it. */
function queueMove(d: number) {
  const s = useStore.getState();
  const rows = queueRows();
  const row = queueRow();
  const to = row ? rows.indexOf(row) + d : -1;
  if (!s.activeId || !s.queueAt || to < 0 || to >= rows.length) return false;
  api.queue(s.activeId, { op: 'move', item: s.queueAt, index: to }).catch(s.fail);
}

// ---- subagents ------------------------------------------------------------

/** What the Subagents tab of the conversation on screen has open: the list, one subagent, or nothing while another view is up. */
function agentsTab(): 'list' | 'one' | null {
  const s = useStore.getState();
  const id = s.activeId;
  const agents = id ? s.views[id]?.agents : undefined;
  if (!id || s.lens[id] !== 'agents' || !agents?.length) return null;
  return agents.some((a) => a.id === s.agentShown[id]) ? 'one' : 'list';
}

/** Whether the conversation on screen has started a subagent, which is what gives it the tab. */
function hasAgents(): boolean {
  const s = useStore.getState();
  return !!s.activeId && (s.views[s.activeId]?.agents.length ?? 0) > 0;
}

/** Move the cursor through the list of subagents. Elsewhere the keys scroll. */
function agentRow(d: number) {
  const rows = $$('.agents [data-agent]');
  if (!rows.length) return false;
  const i = rows.indexOf(document.activeElement as HTMLElement);
  const next = rows[clamp(i < 0 ? 0 : i + d, 0, rows.length - 1)];
  next.focus({ preventScroll: true });
  next.scrollIntoView({ block: 'nearest' });
}

/** From one subagent back to the list. A find that is up is cleared first. */
function agentBack() {
  if (useStore.getState().find) return false;
  const back = $('.agents-bar [data-hotkey="h"]');
  if (!back) return false;
  back.click();
}

// ---- changes --------------------------------------------------------------

/** The file the keys act on: the one with the cursor if it is in view, else the one under the top edge. */
function currentFile(view: HTMLElement, heads: HTMLElement[]): number {
  const frame = view.getBoundingClientRect();
  const focused = heads.indexOf(document.activeElement as HTMLElement);
  if (focused >= 0) {
    const box = heads[focused].parentElement!.getBoundingClientRect();
    if (box.bottom > frame.top + 1 && box.top < frame.bottom) return focused;
  }
  return heads.findLastIndex((h) => h.parentElement!.getBoundingClientRect().top <= frame.top + 1);
}

function file(d: number) {
  const view = $('.changes-body');
  const heads = $$('.changes-body .file-head');
  if (!view || !heads.length) return false;
  const at = currentFile(view, heads);
  // Going back from the middle of a file lands on its start first.
  const inside = at >= 0 && heads[at].parentElement!.getBoundingClientRect().top < view.getBoundingClientRect().top - 1;
  const next = heads[clamp(d < 0 && inside ? at : at + d, 0, heads.length - 1)];
  next.focus({ preventScroll: true });
  view.scrollTop = offset(view, next.parentElement!);
}

function fold() {
  const view = $('.changes-body');
  const heads = $$('.changes-body .file-head');
  if (!view || !heads.length) return false;
  const head = heads[Math.max(0, currentFile(view, heads))];
  head.focus({ preventScroll: true });
  head.click();
  // Folding a file from its middle would leave the view somewhere in the next one.
  later(() => {
    const top = offset(view, head.parentElement!);
    if (top < view.scrollTop) view.scrollTop = top;
  });
}

/**
 * The first line of every run of changed lines. The diffs draw into shadow
 * roots and lay out differently for unified and split, so runs are told apart
 * by position: a change that does not touch the one above starts a new run.
 *
 * Only the lines near the view are drawn. A run that reaches the top of what
 * a diff has drawn may have begun above it, so it is not counted as a start.
 */
function changeStarts(view: HTMLElement): HTMLElement[] {
  const lines: { el: HTMLElement; top: number; bottom: number; cut: boolean }[] = [];
  for (const host of view.querySelectorAll('diffs-container')) {
    const root = host.shadowRoot;
    if (!root) continue;
    const above = root.querySelector<HTMLElement>('[data-virtualizer-buffer="before"]');
    const edge = above && above.offsetHeight > 0 ? root.querySelector('[data-line]')?.getBoundingClientRect().top : undefined;
    for (const el of root.querySelectorAll<HTMLElement>('[data-line-type^="change"]')) {
      const box = el.getBoundingClientRect();
      if (box.height > 0) lines.push({ el, top: box.top, bottom: box.bottom, cut: edge !== undefined && box.top <= edge + 1 });
    }
  }
  lines.sort((a, b) => a.top - b.top);
  const starts: HTMLElement[] = [];
  let reach = -Infinity;
  for (const line of lines) {
    if (line.top > reach + 1 && !line.cut) starts.push(line.el);
    reach = Math.max(reach, line.bottom);
  }
  return starts;
}

/** Which lines the diffs have drawn. It stops moving once they have caught up with the view. */
function drawn(view: HTMLElement): string {
  let mark = '';
  for (const host of view.querySelectorAll('diffs-container')) {
    const rows = host.shadowRoot?.querySelectorAll<HTMLElement>('[data-line]');
    if (rows?.length) mark += `${rows[0].dataset.lineIndex}+${rows.length};`;
  }
  return mark;
}

/** How far past the view the diffs keep lines drawn, less a margin. A search for a change steps no further at once. */
const DRAWN = 800;
/** The search under way. A newer one, or leaving the panel, ends it. */
let seeking = 0;

/**
 * Go to the next or previous change. When none of the drawn lines starts one,
 * as in the middle of a long block, look again a stretch further on, until
 * one turns up or the list ends.
 */
function seekChange(view: HTMLElement, d: number, id: number, moved: number, hops: number) {
  if (id !== seeking || !view.isConnected) return;
  // Clear the file header pinned to the top, plus a line of context.
  const tops = changeStarts(view).map((m) => offset(view, m) - 56);
  const at = view.scrollTop;
  // A change already sitting at the top counts as the current one, not the next.
  const i = d > 0 ? tops.findIndex((t) => t > at + 24) : tops.findLastIndex((t) => t < at + moved - 1);
  const end = d > 0 ? view.scrollHeight - view.clientHeight : 0;
  if (i >= 0 || Math.abs(at - end) < 1 || hops >= 60) {
    view.scrollTop = i >= 0 ? tops[i] : end;
    return;
  }
  const step = Math.min(view.clientHeight + DRAWN, Math.abs(end - at));
  view.scrollTop = at + d * step;
  // Wait for the diffs to draw what is now near the view: two frames, then until nothing changes.
  let frames = 0;
  let before = '';
  const wait = () => {
    const now = drawn(view);
    if (++frames >= 3 && (now === before || frames >= 8)) seekChange(view, d, id, d < 0 ? moved + step : 0, hops + 1);
    else {
      before = now;
      requestAnimationFrame(wait);
    }
  };
  requestAnimationFrame(wait);
}

function change(d: number) {
  const view = $('.changes-body');
  if (!view) return false;
  seekChange(view, d, ++seeking, 0, 0);
}

function openChangesFind() {
  if (!$('.changes-body')) return false;
  const { changesFind, activeId } = useStore.getState();
  const blank = { sessionId: activeId, query: '', terms: [], count: 0, index: -1 };
  useStore.setState({ changesFind: { ...(changesFind ?? blank), focus: Date.now() } });
}

/** Whatever the user does next takes over from a search, or a trip to a match, that is still under way. */
function stopSeek() {
  seeking++;
  changesFindStop();
}

function closeChanges() {
  const page = paged();
  useStore.getState().setPrefs(onlyPanel(null));
  // The conversation comes back from under the diff view on the next draw, and can take the keyboard then.
  if (page) later(() => focusNow('chat'));
  else focusNow('chat');
}

/** Put the changes across the whole window, or back beside the conversation. The keyboard goes with them. */
function diffPage() {
  const s = useStore.getState();
  if (!s.activeId || !s.views[s.activeId]) return false;
  s.showDiffPage(!paged());
  later(() => focusNow('changes'));
}

/**
 * Reference a change in the message being written: the first one that starts
 * in view, which is the one `[` or `]` last went to. It takes the whole run of
 * changed lines, removed and added.
 */
function refer() {
  const view = $('.changes-body');
  if (!view) return false;
  const frame = view.getBoundingClientRect();
  // Below the file header pinned to the top of the view.
  const first = changeStarts(view).find((line) => {
    const top = line.getBoundingClientRect().top;
    return top >= frame.top + 31 && top < frame.bottom;
  });
  return !!first && referChange(first);
}

function closeBrain() {
  useStore.getState().setPrefs(onlyPanel(null));
  focusNow('chat');
}

// ---- artifacts ------------------------------------------------------------

/** Move the cursor through the list. With one artifact open there is no list, and the keys scroll it. */
function artifactRow(d: number) {
  const rows = $$('.artifact-list [data-artifact]');
  if (!rows.length) return false;
  const i = rows.indexOf(document.activeElement as HTMLElement);
  const next = rows[clamp(i < 0 ? 0 : i + d, 0, rows.length - 1)];
  next.focus({ preventScroll: true });
  next.scrollIntoView({ block: 'nearest' });
}

function artifactBack() {
  const back = $('.artifacts [data-hotkey="h"]');
  if (!back) return false;
  back.click();
}

/** One artifact is open, as opposed to the list. Asked of the state, so the key bar can ask while it draws. */
function viewing(): boolean {
  const s = useStore.getState();
  return !!s.activeId && !!s.shown[s.activeId];
}

function closeArtifacts() {
  useStore.getState().setPrefs(onlyPanel(null));
  focusNow('chat');
}

// ---- without the mouse ----------------------------------------------------

/** The experiment that stands in for the mouse (Settings): hints, the list of commands, Tab kept inside a dialog. */
const mouseless = () => useStore.getState().mouseless;

/**
 * Label every control on screen, to press one by typing its label. The
 * shortest labels go where the next press is likeliest: a menu that is open,
 * else the dialog or the pane the keyboard is in.
 */
function hint() {
  const home = $('.menu, .slash-menu, .archive-menu') ?? document.activeElement?.closest('.modal, .palette') ?? $(ROOT[useStore.getState().pane]);
  startHints(home, () =>
    later(() => {
      // What was pressed may be gone, and the keyboard with it.
      if (document.activeElement === document.body && !useStore.getState().dialog) focusNow(useStore.getState().pane);
    }),
  );
}

const openCommands = () => useStore.getState().setDialog({ type: 'search', commands: true });

/** Whether a plain key is a key right now, not text for a field or something a dialog keeps. Then `f` is the hints' and the bar need not offer Ctrl+F. */
function plainKeys(): boolean {
  const s = useStore.getState();
  return !s.insert && !s.dialog;
}

// ---- the table ------------------------------------------------------------

const openSearch = () => useStore.getState().setDialog({ type: 'search' });
const openKeys = () => useStore.getState().setDialog({ type: 'keys' });
const HINTS = 'Hints: label every control on screen, and type a label to press it';

function activeStatus() {
  const s = useStore.getState();
  return s.activeId ? s.statuses[s.activeId] : undefined;
}
/** A request of the agent waits, or the question of trusting the folder does. */
const prompting = () => {
  const s = useStore.getState();
  return (activeStatus()?.pending.length ?? 0) > 0 || (!!s.activeId && s.views[s.activeId]?.trust?.state === 'asked');
};
const working = () => ['running', 'awaiting'].includes(activeStatus()?.state ?? '');

export const BINDS: Bind[] = [
  { keys: ['Escape'], when: 'typing', label: 'Stop typing and navigate', bar: 'navigate' },
  // The composer handles it. While a turn runs, its send key queues the message instead.
  {
    keys: ['A-Enter'],
    caps: ['Alt', 'Enter'],
    when: 'typing',
    label: 'While the agent works: steer its running turn with the message, instead of queueing it',
    bar: 'steer',
    show: working,
  },
  // The composer handles these as well. They are there once something is queued.
  {
    keys: ['A-Enter'],
    caps: ['Alt', 'Enter'],
    when: 'typing',
    label: 'With nothing typed: send the next queued message now, into the running turn if there is one',
    bar: 'send next',
    show: queued,
  },
  { keys: ['ArrowUp'], when: 'typing', label: 'With nothing typed: go to the queued messages', bar: 'queue', show: queued },

  { keys: ['C-p'], when: 'global', label: 'Search sessions and conversations', bar: 'search', run: [openSearch] },
  { keys: ['C-h', 'C-l'], when: 'global', label: 'Go to the pane on the left / right', bar: 'panes', run: [() => movePane(-1), () => movePane(1)] },
  { keys: ['C-b'], when: 'global', label: 'Show or hide the sidebar', bar: 'sidebar', run: [toggleSidebar], show: conversing },
  // The diff view has no sidebar: there the key is for the column on its left, the files.
  { keys: ['C-b'], when: 'global', label: 'In the diff view: show or hide the files', bar: 'files', run: [toggleFiles], show: paged },
  { keys: ['C-j', 'C-k'], when: 'global', label: 'Next / previous session', bar: 'sessions', run: [() => cycle(1), () => cycle(-1)] },
  { keys: ['C-t'], when: 'global', label: 'New tab: another conversation in this session', bar: 'new tab', run: [newTab], show: () => tabsNow().list.length > 0 },
  {
    keys: ['1', '2', '3', '4', '5', '6', '7', '8', '9'].map((n) => `C-${n}`),
    caps: ['Ctrl', '1…9'],
    when: 'global',
    label: 'Go to that tab of the session',
    run: [0, 1, 2, 3, 4, 5, 6, 7, 8].map((n) => () => showTab(() => n)),
  },
  { keys: ['C-c'], when: 'global', label: 'Interrupt the running turn, unless text is selected', bar: 'interrupt', run: [interrupt], show: working },
  { keys: ['C-/'], when: 'global', label: 'Show every key', run: [openKeys] },
  // Heard ahead of the rest (`onHintKey`), so it works in a dialog and in an open menu too.
  { keys: ['C-f'], when: 'global', label: HINTS, bar: 'hints', run: [hint], on: mouseless, show: () => !plainKeys() },

  { keys: ['j', 'k'], when: 'nav', label: 'Move down / up', bar: 'move', run: [() => scroll(1), () => scroll(-1)] },
  { keys: ['C-d', 'C-u'], when: 'nav', label: 'Half a page down / up', run: [() => scroll(0, 0.5), () => scroll(0, -0.5)] },
  { keys: ['g g', 'G'], when: 'nav', label: 'Top / bottom', run: [() => edge(false), () => edge(true)] },
  { keys: ['i'], when: 'nav', label: 'Type a message', bar: 'type', run: [compose] },
  { keys: ['?'], when: 'nav', label: 'Show every key', run: [openKeys] },
  { keys: ['Escape'], when: 'nav', label: 'Clear the find', run: [clearFind], each: [] },
  { keys: ['f'], when: 'nav', label: HINTS, bar: 'hints', run: [hint], on: mouseless },
  { keys: [':'], when: 'nav', label: 'Commands: run anything by its name', bar: 'commands', run: [openCommands], on: mouseless, each: [] },

  { keys: ['Enter'], when: 'sidebar', label: 'Open the session, or fold the project', bar: 'open', run: [rowOpen], each: [] },
  { keys: ['n'], when: 'sidebar', label: 'New session in this project', bar: 'new', run: [() => rowNew()] },
  {
    keys: ['N'],
    when: 'sidebar',
    label: 'New discovery session: in the repo directory, no worktree',
    run: [() => rowNew('discovery')],
  },
  {
    keys: ['o'],
    when: 'sidebar',
    label: 'One-shot: pick a model, describe the work, and it runs as a /goal on a new worktree',
    bar: 'one-shot',
    run: [() => rowNew('oneshot')],
  },
  { keys: ['r'], when: 'sidebar', label: 'Rename the session', run: [rowRename] },
  { keys: ['a'], when: 'sidebar', label: 'Archive the session', bar: 'archive', run: [rowArchive] },
  { keys: ['A'], when: 'sidebar', label: 'Show the archived sessions', button: true },
  {
    keys: ['h', 'l'],
    when: 'sidebar',
    label: 'Collapse / expand the project',
    run: [() => rowFold(true), () => rowFold(false)],
    each: ['Collapse the project', 'Expand the project'],
  },

  // Listed before find, so with a request waiting "n" answers it.
  {
    keys: ['y', 'n'],
    when: 'chat',
    label: 'Allow / deny the request that is waiting, or trust the folder or not',
    bar: 'allow / deny',
    button: true,
    show: prompting,
    dock: true,
    each: ['Allow the request that is waiting, or trust the folder', 'Deny the request that is waiting, or leave the folder untrusted'],
  },
  { keys: ['H', 'L'], when: 'chat', label: 'Previous / next tab', bar: 'tabs', run: [() => stepTab(-1), () => stepTab(1)], show: manyTabs },
  { keys: ['x'], when: 'chat', label: 'Close this tab: archive it, keeping everything', button: true },
  { keys: ['A'], when: 'chat', label: "Show the session's archived tabs", button: true },
  // Listed before the scroll and turn keys, which they stand in for while the Subagents tab is up.
  { keys: ['j', 'k'], when: 'chat', label: 'In the list of subagents: next / previous subagent', run: [() => agentRow(1), () => agentRow(-1)] },
  { keys: ['Enter'], when: 'chat', label: 'In the list of subagents: open the subagent', bar: 'open', show: () => agentsTab() === 'list' },
  { keys: ['h'], when: 'chat', label: 'With a subagent open: back to the list', bar: 'list', button: true, show: () => agentsTab() === 'one' },
  { keys: ['Escape'], when: 'chat', label: 'With a subagent open: back to the list', run: [agentBack], each: [] },
  {
    keys: ['[', ']'],
    when: 'chat',
    label: 'With a subagent open: previous / next subagent',
    bar: 'subagent',
    button: true,
    show: () => agentsTab() === 'one',
  },
  { keys: ['m'], when: 'chat', label: 'With a subagent open: go to where it was started', bar: 'message', button: true, show: () => agentsTab() === 'one' },
  { keys: ['[', ']'], when: 'chat', label: 'Previous / next turn', bar: 'turns', run: [() => turn(-1), () => turn(1)] },
  { keys: ['/'], when: 'chat', label: 'Find in this conversation', bar: 'find', run: [openFind] },
  { keys: ['n', 'N'], when: 'chat', label: 'Next / previous match', run: [() => findStep(1), () => findStep(-1)] },
  { keys: ['t'], when: 'chat', label: 'Switch between the conversation and its trace', bar: 'trace', button: true },
  { keys: ['s'], when: 'chat', label: 'Switch between the conversation and its summary (experimental, on in Settings)', button: true },
  { keys: ['u'], when: 'chat', label: 'Switch between the conversation and its subagents, once it has started one', bar: 'subagents', button: true, show: hasAgents },
  {
    keys: ['1', '2', '3'],
    when: 'chat',
    label: 'In the trace: turns only / outline / full',
    button: true,
    each: ['Trace: turns only', 'Trace: outline', 'Trace: full'],
  },
  { keys: ['p'], when: 'chat', label: 'Show the prompt the session started from', button: true },
  { keys: ['c'], when: 'chat', label: 'Show or hide the changes panel', bar: 'changes', button: true },
  {
    keys: ['d'],
    when: 'chat',
    label: 'Diff view: the changes across the whole window, with the composer under them. Again, back beside the conversation',
    run: [diffPage],
    dock: true,
    each: ['Diff view: the changes across the whole window, or back beside the conversation'],
  },
  { keys: ['b'], when: 'chat', label: 'Show or hide the project brain', button: true },
  { keys: ['a'], when: 'chat', label: "Show or hide the session's artifacts", bar: 'artifacts', button: true },
  {
    keys: ['q'],
    when: 'chat',
    label: 'Go to the queued messages, to send, edit, reorder or remove one',
    bar: 'queue',
    run: [() => queueEnter()],
    show: queued,
    dock: true,
  },

  // The keyboard is on a queued message. The keys press its buttons, or the queue's own.
  { keys: ['j', 'k'], when: 'queue', label: 'Next / previous queued message', bar: 'message', run: [() => queueStep(1), () => queueStep(-1)] },
  {
    keys: ['ArrowDown', 'ArrowUp'],
    when: 'queue',
    label: 'The same. Down from the last one goes back to typing',
    run: [() => queueStep(1, true), () => queueStep(-1)],
  },
  {
    keys: ['Enter'],
    when: 'queue',
    label: 'Send it now: into the running turn if there is one, else as a prompt',
    bar: 'send now',
    button: true,
    once: true,
    each: ['Send the queued message now'],
  },
  {
    keys: ['!'],
    when: 'queue',
    label: 'Interrupt the running turn and send it instead',
    bar: 'send instead',
    button: true,
    once: true,
    show: working,
    each: ['Interrupt the turn and send the queued message instead'],
  },
  { keys: ['e'], when: 'queue', label: 'Edit it', bar: 'edit', button: true, once: true, each: ['Edit the queued message'] },
  { keys: ['x'], when: 'queue', label: 'Remove it from the queue', bar: 'remove', button: true, once: true, each: ['Remove the queued message'] },
  {
    keys: ['J', 'K'],
    when: 'queue',
    label: 'Move it down / up in the queue',
    bar: 'reorder',
    run: [() => queueMove(1), () => queueMove(-1)],
    each: ['Move the queued message down', 'Move the queued message up'],
  },
  {
    keys: ['p'],
    when: 'queue',
    label: 'Pause the queue, or resume it. Resumed with no turn running, the next message goes now',
    bar: 'pause',
    button: true,
    once: true,
    each: ['Pause or resume the queue'],
  },
  { keys: ['X'], when: 'queue', label: 'Clear the queue. It asks first, and the key again says yes', button: true, once: true, each: ['Clear the queue'] },
  { keys: ['Escape', 'q'], when: 'queue', label: 'Back to the conversation', bar: 'back', run: [() => queueLeave(), () => queueLeave()], each: [] },

  { keys: ['J', 'K'], when: 'changes', label: 'Next / previous file', bar: 'file', run: [() => file(1), () => file(-1)] },
  { keys: ['[', ']'], when: 'changes', label: 'Previous / next change', bar: 'change', run: [() => change(-1), () => change(1)] },
  { keys: ['o'], when: 'changes', label: 'Fold or unfold the file', bar: 'fold', run: [fold] },
  { keys: ['/'], when: 'changes', label: 'Find in the changes shown, folded files included', bar: 'find', run: [openChangesFind] },
  { keys: ['n', 'N'], when: 'changes', label: 'Next / previous match', run: [() => changesFindStep(1), () => changesFindStep(-1)] },
  { keys: ['H', 'L'], when: 'changes', label: 'Previous / next turn with changes', bar: 'turn', button: true },
  // With the hints on, `f` is theirs in every pane, and following moves to `F`.
  { keys: ['f'], when: 'changes', label: 'Follow the latest turn', button: true, on: () => !mouseless() },
  { keys: ['F'], when: 'changes', label: 'Follow the latest turn', button: true, on: mouseless },
  {
    keys: ['1', '2', '3'],
    when: 'changes',
    label: 'This turn / whole session / uncommitted',
    button: true,
    each: ['Changes: this turn', 'Changes: whole session', 'Changes: uncommitted'],
  },
  { keys: ['s'], when: 'changes', label: 'Side by side or unified', button: true },
  {
    keys: ['r'],
    when: 'changes',
    label: 'Reference the change in view in your message: its lines go with what you send. With the mouse, the + beside a line',
    bar: 'reference',
    run: [refer],
    each: ['Reference the change in view in your message'],
  },
  {
    keys: ['d'],
    when: 'changes',
    label: 'Diff view: the changes across the whole window, or back beside the conversation',
    bar: 'diff view',
    button: true,
    each: ['Diff view: the changes across the whole window, or back beside the conversation'],
  },
  { keys: ['q'], when: 'changes', label: 'Close the panel, and the diff view with it', bar: 'close', run: [closeChanges] },

  // The review queue in the brain panel handles its own keys; they are here to be listed.
  { keys: ['j', 'k'], when: 'brain', label: 'Next / previous entry to review', bar: 'entry' },
  { keys: ['a', 'x'], when: 'brain', label: 'Approve / reject the entry', bar: 'approve / reject' },
  { keys: ['e', 'r'], when: 'brain', label: 'Edit the entry / ask for a reword', bar: 'edit / reword' },
  { keys: ['t'], when: 'brain', label: 'Take the entry up with the agent that proposed it', bar: 'take up' },
  { keys: ['q'], when: 'brain', label: 'Close the panel', bar: 'close', run: [closeBrain] },

  { keys: ['j', 'k'], when: 'artifacts', label: 'Next / previous artifact in the list', run: [() => artifactRow(1), () => artifactRow(-1)] },
  { keys: ['Enter'], when: 'artifacts', label: 'Open the artifact', bar: 'open', show: () => !viewing() },
  { keys: ['h'], when: 'artifacts', label: 'Back to the list', bar: 'list', button: true, show: viewing },
  { keys: ['Escape'], when: 'artifacts', label: 'Back to the list', run: [artifactBack], each: [] },
  { keys: ['[', ']'], when: 'artifacts', label: 'Previous / next artifact', bar: 'artifact', button: true, show: viewing },
  { keys: ['m'], when: 'artifacts', label: 'Go to where it was made', bar: 'message', button: true, show: viewing },
  { keys: ['o'], when: 'artifacts', label: "Open Oak's copy in the program for it", bar: 'open', button: true, show: viewing },
  { keys: ['s'], when: 'artifacts', label: 'Rendered or source', button: true },
  { keys: ['q'], when: 'artifacts', label: 'Close the panel', bar: 'close', run: [closeArtifacts] },

  // The search box handles these itself; they are here to be listed.
  { keys: ['C-n', 'C-p'], when: 'search', label: 'Next / previous result', bar: 'results' },
  { keys: ['Enter'], when: 'search', label: 'Open the session, at the message if one is picked', bar: 'open' },
  { keys: ['>'], when: 'search', label: 'As the first character: commands instead of sessions', bar: 'commands', on: mouseless },
  { keys: ['Escape'], when: 'search', label: 'Close', bar: 'close' },

  // The hints handle these themselves; they are here to be listed.
  {
    keys: ['a'],
    caps: ['a…z'],
    when: 'hints',
    label: 'Type a label to press what it is on. A label with a name is on a crowded area, and goes into it',
    bar: 'press',
    on: mouseless,
  },
  { keys: ['Backspace'], when: 'hints', label: 'Take back a letter, or step back out of an area', bar: 'back', on: mouseless },
  { keys: ['Escape'], when: 'hints', label: 'Leave without pressing anything', bar: 'leave', on: mouseless },

  // A dialog handles this itself (`Modal`); it is here to be listed.
  {
    keys: ['Tab'],
    when: 'dialog',
    label: 'Next control, and with Shift the one before. The keyboard stays in the dialog',
    bar: 'next',
    on: mouseless,
  },
];

/** Whether a bind is there: not held back by an experiment that is off. */
export function bound(bind: Bind): boolean {
  return !bind.on || bind.on();
}

/** Whether a bind's key does anything right now. In the diff view the conversation's keys do not, but for those of the dock. */
function live(bind: Bind): boolean {
  return bound(bind) && (bind.when !== 'chat' || !!bind.dock || !paged());
}

export const GROUPS: { when: When; title: string }[] = [
  { when: 'global', title: 'Anywhere' },
  { when: 'typing', title: 'Typing' },
  { when: 'nav', title: 'Navigating' },
  { when: 'sidebar', title: 'Sidebar' },
  { when: 'chat', title: 'Conversation' },
  { when: 'queue', title: 'Queue' },
  { when: 'changes', title: 'Changes' },
  { when: 'brain', title: 'Brain' },
  { when: 'artifacts', title: 'Artifacts' },
  { when: 'search', title: 'Search' },
  { when: 'hints', title: 'Hints' },
  { when: 'dialog', title: 'Dialogs' },
];

const NAMES: Record<string, string> = { Escape: 'Esc', Enter: 'Enter', ' ': 'Space', Backspace: '⌫', ArrowUp: '↑', ArrowDown: '↓' };

/** Key caps for a bind: ["j", "k"], ["gg", "G"], ["Ctrl", "H", "L"]. With `only`, for that one of its keys. */
export function keycaps(bind: Bind, only?: number): string[] {
  if (bind.caps && only === undefined) return bind.caps;
  const keys = only === undefined ? bind.keys : [bind.keys[only]];
  const name = (key: string) => NAMES[key] ?? key.replace(/ /g, '');
  return keys.every((k) => k.startsWith('C-')) ? ['Ctrl', ...keys.map((k) => name(k.slice(2)).toUpperCase())] : keys.map(name);
}

/** What the key bar offers for where the keyboard is. The hints and a dialog take the keys for themselves. */
export function barBinds(place: When, insert: boolean, dialog?: string, hints = false): Bind[] {
  const of = (when: When) => BINDS.filter((b) => b.when === when && live(b) && b.bar && (!b.show || b.show()));
  if (hints) return of('hints');
  if (dialog === 'search') return of('search');
  // In a dialog: its own keys, the hints, which reach into it, and the key that closes it.
  if (dialog) return [...of('dialog'), ...of('global').filter((b) => b.run?.[0] === hint), ...of('search').filter((b) => b.keys[0] === 'Escape')];
  const scopes: When[] = insert ? ['typing', 'global'] : [place, 'nav', 'global'];
  const shown = scopes.flatMap(of);
  // A pane's own meaning for a key hides the general one.
  return shown.filter((b, i) => shown.findIndex((other) => other.keys[0] === b.keys[0]) === i);
}

// ---- dispatch -------------------------------------------------------------

let pending: { key: string; timer: ReturnType<typeof setTimeout> } | null = null;

function comboOf(e: KeyboardEvent): string | null {
  if (e.altKey || ['Shift', 'Control', 'Alt', 'Meta'].includes(e.key)) return null;
  // Cmd+P on a Mac is the same search.
  const mod = e.ctrlKey || (e.metaKey && e.key.toLowerCase() === 'p') ? 'C-' : e.metaKey ? 'M-' : '';
  // Ctrl+Shift+C is some other program's copy, not this interrupt.
  if (mod && e.shiftKey && /^[a-z]$/i.test(e.key)) return null;
  return mod + (mod && e.key.length === 1 ? e.key.toLowerCase() : e.key);
}

/** The button on screen a bind's key presses, if it is there to be pressed. */
function buttonOf(bind: Bind, key: string): HTMLButtonElement | null {
  const marked = `[data-hotkey=${JSON.stringify(key)}]`;
  // The queue's keys press the buttons of the message under the cursor, or the queue's own.
  if (bind.when === 'queue') {
    const button = queueRow()?.querySelector<HTMLButtonElement>(marked) ?? $('.queue-head')?.querySelector<HTMLButtonElement>(marked);
    return button && !button.disabled ? button : null;
  }
  // A panel's keys press the buttons of that panel, wherever else the same letter is used.
  const root = bind.when in ROOT ? $(ROOT[bind.when as Pane]) : bind.when === 'artifacts' ? $('.artifacts') : document.body;
  // Under the diff view the conversation's own buttons cannot be seen, so they are not pressed either.
  const within = bind.when === 'chat' && paged() ? '.dock ' : '';
  // The queue sits in the conversation's pane and keeps its buttons to its own keys.
  const button = root?.querySelector<HTMLButtonElement>(`${within}${marked}:not(.queue *)`);
  return button && !button.disabled ? button : null;
}

function fire(bind: Bind, i: number, key: string): boolean {
  if (bind.button) {
    // A button that has the keyboard keeps its own Enter.
    if (key === 'Enter' && document.activeElement instanceof HTMLButtonElement) return false;
    const button = buttonOf(bind, key);
    button?.click();
    return !!button;
  }
  return !!bind.run?.[i] && bind.run[i]() !== false;
}

/** Something the list of commands can run: one key of a bind, or a thing no key does. */
export interface Command {
  name: string;
  /** Where it belongs: the title of its keys' group. */
  where: string;
  /** The key that does the same, if one does. */
  caps: string[];
  run: () => void;
}

/**
 * The keys as commands, for the list that runs them by name: the ones that
 * work in a pane on screen and do something there. Those of the place the
 * keyboard is in come first.
 */
export function bindCommands(): Command[] {
  const s = useStore.getState();
  const panel = s.activeId ? panelOf(s) : null;
  // The sidebar's keys act on its rows, so they go with it when it is put away.
  const sidebar: When[] = sidebarShown(s) ? ['sidebar'] : [];
  const scopes = [...new Set<When>([placeOf(s), 'nav', 'global', ...sidebar, 'chat', ...(panel ? [panel] : [])])];
  const out: Command[] = [];
  for (const when of scopes) {
    const where = GROUPS.find((g) => g.when === when)?.title ?? '';
    for (const bind of BINDS) {
      if (bind.when !== when || !live(bind) || (bind.show && !bind.show()) || !(bind.run || bind.button)) continue;
      bind.keys.forEach((key, i) => {
        const name = bind.each ? bind.each[i] : bind.keys.length === 1 ? bind.label : undefined;
        // The same thing can be on two keys, and a button that is not there cannot be pressed.
        if (!name || out.some((c) => c.name === name) || (bind.button && !buttonOf(bind, key))) return;
        out.push({ name, where, caps: keycaps(bind, i), run: () => runBind(bind, i) });
      });
    }
  }
  return out;
}

function runBind(bind: Bind, i: number) {
  const from = useStore.getState().pane;
  // A key of the sidebar acts on the row under the cursor. Run from elsewhere, that is the session on screen.
  const visit = bind.when === 'sidebar' && !!bind.run && !cursorRow();
  if (visit) $('.sidebar .session.active')?.focus({ preventScroll: true });
  fire(bind, i, bind.keys[i]);
  if (!visit) return;
  later(() => {
    // The keyboard goes back where it was, unless the command took it: to a title being edited, or a form.
    if (cursorRow() === document.activeElement && !useStore.getState().dialog) focusNow(from);
  });
}

/**
 * Ahead of every other key handler: the hints' own keys while they are up,
 * and the keys that bring them up. From here those work in a dialog and in a
 * menu that keeps plain keys to itself.
 */
function onHintKey(e: KeyboardEvent) {
  if (hinting()) return hintKey(e);
  if (!mouseless() || e.defaultPrevented || e.isComposing || e.repeat) return;
  const combo = comboOf(e);
  if (combo !== 'C-f' && (combo !== 'f' || isEditable(document.activeElement))) return;
  e.preventDefault();
  e.stopPropagation();
  hint();
}

/** The hints are for pressing without the mouse. Using it, or the window changing under them, ends them. */
function endHints(e: Event) {
  // A press the hints made themselves is not the mouse, and a field losing the keyboard is not the window losing it.
  if (e.isTrusted && (e.type !== 'blur' || e.target === window)) stopHints();
}

function onKey(e: KeyboardEvent) {
  if (e.defaultPrevented || e.isComposing) return;
  const s = useStore.getState();
  // Dialogs and the search box own the keyboard while they are up.
  if (s.dialog) return;
  const combo = comboOf(e);
  if (!combo) return;
  const insert = isEditable(document.activeElement);
  if (insert !== s.insert) useStore.setState({ insert });
  if (insert && combo === 'Escape') {
    e.preventDefault();
    const field = document.activeElement as HTMLElement;
    field.blur();
    // From the composer under the diff view, back to the diffs: there is no conversation on screen to go to.
    focusNow(paged() && field.closest('.composer') ? 'changes' : (paneOf(field) ?? s.pane));
    return;
  }
  const scopes: When[] = insert ? ['global'] : [placeOf(s), 'nav', 'global'];
  let key = combo;
  if (pending) {
    key = `${pending.key} ${combo}`;
    clearTimeout(pending.timer);
    pending = null;
  }
  for (const when of scopes) {
    for (const bind of BINDS) {
      const i = bind.when === when && live(bind) ? bind.keys.indexOf(key) : -1;
      if (i < 0) continue;
      // The key is still this bind's while it is held: it neither repeats nor falls through to another.
      if ((bind.once && e.repeat) || fire(bind, i, key)) {
        e.preventDefault();
        return;
      }
    }
  }
  // The first key of a sequence such as "g g" waits a moment for the second.
  const opens = BINDS.some((b) => scopes.includes(b.when) && live(b) && b.keys.some((k) => k.startsWith(`${key} `)));
  if (opens) {
    e.preventDefault();
    pending = { key, timer: setTimeout(() => (pending = null), 900) };
  }
}

function onFocusIn(e: FocusEvent) {
  const el = e.target as Element | null;
  const s = useStore.getState();
  const pane = paneOf(el) ?? s.pane;
  const insert = isEditable(el);
  // A dialog is in no pane: under it the keyboard is still where it was, on a queued message too.
  const queueAt = paneOf(el) ? (el?.closest<HTMLElement>('.queue-item')?.dataset.queued ?? null) : s.queueAt;
  if (pane !== s.pane || insert !== s.insert || queueAt !== s.queueAt) useStore.setState({ pane, insert, queueAt });
}

function onFocusOut(e: FocusEvent) {
  if (!e.relatedTarget && useStore.getState().insert) useStore.setState({ insert: false });
}

/** A click anywhere in a pane moves the keyboard there, even when nothing takes focus. */
function onPointerDown(e: PointerEvent) {
  const el = e.target as Element | null;
  const pane = paneOf(el);
  const s = useStore.getState();
  if (!pane) return;
  // A press off the queued message the keyboard was on takes the keys off it too.
  const queueAt = el?.closest('.queue-item') ? s.queueAt : null;
  if (pane !== s.pane || queueAt !== s.queueAt) useStore.setState({ pane, queueAt });
}

/** Start listening. Returns the function that stops. */
export function installKeys(): () => void {
  window.addEventListener('keydown', onHintKey, true);
  for (const type of ['pointerdown', 'wheel', 'resize', 'blur']) window.addEventListener(type, endHints, { capture: true, passive: true });
  window.addEventListener('keydown', onKey);
  window.addEventListener('focusin', onFocusIn);
  window.addEventListener('focusout', onFocusOut);
  window.addEventListener('pointerdown', onPointerDown, true);
  // Ahead of `onKey`, so that a key starting a search does not end it.
  for (const type of ['keydown', 'wheel', 'pointerdown']) window.addEventListener(type, stopSeek, { capture: true, passive: true });
  // A dialog takes focus; give it back to where it was when the dialog closes.
  let before: Element | null = null;
  const stop = useStore.subscribe((s, prev) => {
    // The sidebar going away, by its key or by a conversation opening while it is hidden, cannot keep the keyboard.
    if (s.pane === 'sidebar' && !sidebarShown(s) && sidebarShown(prev)) {
      later(() => {
        // Whatever came up may already have taken it.
        if (useStore.getState().pane === 'sidebar') focusNow('chat');
      });
    }
    if (s.dialog && !prev.dialog) before = document.activeElement;
    if (!s.dialog && prev.dialog) {
      const back = before;
      before = null;
      later(() => {
        // Whatever closed the dialog may already have put the keyboard somewhere.
        if (document.activeElement && document.activeElement !== document.body) return;
        if (back instanceof HTMLElement && back.isConnected && back !== document.body) back.focus({ preventScroll: true });
        else focusNow(useStore.getState().pane);
      });
    }
  });
  return () => {
    stopHints();
    window.removeEventListener('keydown', onHintKey, true);
    for (const type of ['pointerdown', 'wheel', 'resize', 'blur']) window.removeEventListener(type, endHints, true);
    window.removeEventListener('keydown', onKey);
    window.removeEventListener('focusin', onFocusIn);
    window.removeEventListener('focusout', onFocusOut);
    window.removeEventListener('pointerdown', onPointerDown, true);
    for (const type of ['keydown', 'wheel', 'pointerdown']) window.removeEventListener(type, stopSeek, true);
    stop();
  };
}
