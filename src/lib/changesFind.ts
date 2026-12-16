// Find in the changes panel. The diffs draw only the lines near the view, so
// matches are looked for in the diffs' own lines, not on the page: the count
// covers every file, folded ones included, and going to a match scrolls to
// where its line belongs and waits for the diff to draw it. Highlights go on
// whatever is drawn, and are painted again each time the diffs draw.

import type { FileDiffMetadata, Virtualizer } from '@pierre/diffs';
import { useStore } from '../store';
import { collect, painted, pattern } from './find';

type Side = 'additions' | 'deletions';

/** One file of the panel, top to bottom: its path as the header shows it, and the diffs drawn under it. */
export interface FindSection {
  path: string;
  diffs: FileDiffMetadata[];
}

interface Hit {
  section: number;
  path: string;
  /** Which of the file's diffs the line is in, or -1 for a match in its path. */
  diff: number;
  /** The row the line is drawn on in a unified and in a split diff: the two numbers of its `data-line-index`. */
  unified: number;
  split: number;
  /** The side of a changed line. A line that did not change is on both. */
  side: Side | null;
  /** Its number in the old file for a deleted line, in the new file for any other. */
  line: number;
  /** Which of the line's matches this one is. */
  nth: number;
}

/** The part of a diff this needs: where it would draw one of its lines, drawn or not. */
interface Placed {
  getLinePosition?: (line: number, side?: Side) => { top: number; height: number } | undefined;
}

let sections: FindSection[] = [];
let split = false;
/** Matches in the order the panel shows them. */
let hits: Hit[] = [];
/** Each diff on the page, by the element it draws in. */
const placed = new WeakMap<Element, Placed>();
/** What scrolls each list of diffs, by the list's element. */
const scrollers = new WeakMap<Element, Virtualizer>();

/** A scrolling list of diffs came on the page. */
export function diffScroller(view: HTMLElement, scroller: Virtualizer) {
  scrollers.set(view, scroller);
}

function search(query: string): Hit[] {
  const out: Hit[] = [];
  if (!query) return out;
  const re = pattern(query);
  const add = (text: string | undefined, at: Omit<Hit, 'nth'>) => {
    const count = text?.match(re)?.length ?? 0;
    for (let nth = 0; nth < count; nth++) out.push({ ...at, nth });
  };
  sections.forEach(({ path, diffs }, section) => {
    add(path, { section, path, diff: -1, unified: -1, split: -1, side: null, line: 0 });
    diffs.forEach((file, diff) => {
      const at = { section, path, diff };
      for (const hunk of file.hunks) {
        let unified = hunk.unifiedLineStart;
        let row = hunk.splitLineStart;
        let before = hunk.deletionStart;
        let after = hunk.additionStart;
        for (const block of hunk.hunkContent) {
          if (block.type === 'context') {
            for (let i = 0; i < block.lines; i++) {
              add(file.additionLines[block.additionLineIndex + i], { ...at, unified: unified + i, split: row + i, side: null, line: after + i });
            }
            unified += block.lines;
            row += block.lines;
            before += block.lines;
            after += block.lines;
            continue;
          }
          const { deletions, additions } = block;
          const gone = (i: number) =>
            add(file.deletionLines[block.deletionLineIndex + i], { ...at, unified: unified + i, split: row + i, side: 'deletions', line: before + i });
          const come = (i: number) =>
            add(file.additionLines[block.additionLineIndex + i], { ...at, unified: unified + deletions + i, split: row + i, side: 'additions', line: after + i });
          if (split) {
            // Side by side, a removed line and the one that replaced it share a row.
            for (let i = 0; i < Math.max(deletions, additions); i++) {
              if (i < deletions) gone(i);
              if (i < additions) come(i);
            }
          } else {
            for (let i = 0; i < deletions; i++) gone(i);
            for (let i = 0; i < additions; i++) come(i);
          }
          unified += deletions + additions;
          row += Math.max(deletions, additions);
          before += deletions;
          after += additions;
        }
      }
    });
  });
  return out;
}

const body = () => document.querySelector<HTMLElement>('.changes-body');
const files = (view: HTMLElement) => Array.from(view.querySelectorAll<HTMLElement>('.file'));

/** Where `el` starts inside the scroller. */
function offset(view: HTMLElement, el: HTMLElement): number {
  return el.getBoundingClientRect().top - view.getBoundingClientRect().top + view.scrollTop;
}

/** Whether `row`, a drawn line in the column of `side` (none in a unified diff), is the line of `hit`. */
function onRow(row: HTMLElement, side: Side | null, hit: Hit): boolean {
  const [unified, pair] = (row.dataset.lineIndex ?? '').split(',').map(Number);
  return side ? pair === hit.split && (!hit.side || hit.side === side) : unified === hit.unified;
}

function show(name: string, ranges: Range[], priority: number) {
  if (!painted) return;
  if (!ranges.length) {
    CSS.highlights.delete(name);
    return;
  }
  const highlight = new Highlight();
  highlight.priority = priority;
  for (const range of ranges) highlight.add(range);
  CSS.highlights.set(name, highlight);
}

/**
 * Paint the matches on the lines that are drawn. Returns where the match the
 * view is on is drawn: nowhere while its line is not, and twice for a line
 * that shows on both sides.
 */
function paint(): Range[] {
  const state = useStore.getState().changesFind;
  const view = body();
  const all: Range[] = [];
  const at: Range[] = [];
  if (view && state?.terms.length) {
    const current = hits[state.index];
    files(view).forEach((file, section) => {
      const mine = current?.section === section ? current : undefined;
      const path = file.querySelector<HTMLElement>('.file-head .file-path');
      const named = path ? collect(path, state.terms) : [];
      all.push(...named);
      if (mine?.diff === -1 && named[mine.nth]) at.push(named[mine.nth]);
      file.querySelectorAll('diffs-container').forEach((host, diff) => {
        for (const column of host.shadowRoot?.querySelectorAll<HTMLElement>('[data-content]') ?? []) {
          const code = column.closest('[data-code]');
          const side = code?.hasAttribute('data-deletions') ? 'deletions' : code?.hasAttribute('data-additions') ? 'additions' : null;
          let row: HTMLElement | null = null;
          let nth = 0;
          for (const range of collect(column, state.terms)) {
            // Only lines of the diff: what stands between hunks is not searched.
            const line = range.startContainer.parentElement?.closest<HTMLElement>('[data-line]');
            if (!line) continue;
            nth = line === row ? nth + 1 : 0;
            row = line;
            all.push(range);
            if (mine?.diff === diff && nth === mine.nth && onRow(line, side, mine)) at.push(range);
          }
        }
      });
    });
  }
  show('oak-changes-find', all, 0);
  show('oak-changes-find-at', at, 1);
  return at;
}

let frame = 0;
/** When a diff last drew. */
let drewAt = 0;

/** Paint on the next frame, once however many diffs drew in this one. */
function repaint() {
  if (frame) return;
  frame = requestAnimationFrame(() => {
    frame = 0;
    paint();
  });
}

/** A diff drew lines, or went away: the matches on them need painting. Every diff calls this after it draws. */
export function diffDrawn(host: HTMLElement, diff: object) {
  placed.set(host, diff);
  drewAt = performance.now();
  if (useStore.getState().changesFind?.terms.length) repaint();
}

/**
 * Where the line of a match starts in the scroller, as far as can be told: a
 * file's header (`head`) for a match in its path or in a folded file, and the
 * start of the diff for one that has not drawn yet.
 */
function place(view: HTMLElement, hit: Hit): { top: number; head: boolean } | undefined {
  const file = files(view)[hit.section];
  if (!file) return;
  const host = hit.diff < 0 ? undefined : file.querySelectorAll<HTMLElement>('diffs-container')[hit.diff];
  if (!host) return { top: offset(view, file), head: true };
  const line = placed.get(host)?.getLinePosition?.(hit.line, hit.side ?? 'additions');
  return { top: offset(view, host) + (line?.top ?? 0), head: false };
}

/** The match to start from when the view is not on one: the first at or below the top of the view, or the last above it. */
function fromView(d: number): number {
  const view = body();
  if (!view || !hits.length) return -1;
  const top = view.scrollTop;
  // A file's header covers the top of the view, so a line just under the edge does not show.
  const above = (hit: Hit) => {
    const at = place(view, hit);
    return !at || at.top < (at.head ? top - 1 : top + 24);
  };
  // Matches are in the order they are drawn, so the first one below the edge is found by halving.
  let below = 0;
  let end = hits.length;
  while (below < end) {
    const mid = (below + end) >> 1;
    if (above(hits[mid])) below = mid + 1;
    else end = mid;
  }
  if (d > 0) return below % hits.length;
  return (below || hits.length) - 1;
}

/** Long lines scroll sideways inside their diff: bring the match into the part of its column that shows. */
function sideways(range: Range) {
  const code = range.startContainer.parentElement?.closest<HTMLElement>('[data-code]');
  if (!code || code.scrollWidth <= code.clientWidth) return;
  const box = range.getBoundingClientRect();
  const frame = code.getBoundingClientRect();
  const left = code.querySelector(':scope > [data-gutter]')?.getBoundingClientRect().right ?? frame.left;
  const right = frame.left + code.clientLeft + code.clientWidth;
  if (box.left < left || box.right > right) code.scrollLeft += box.left - left - 48;
}

/** Whether a drawn match sits in the comfortable part of the view. */
function shows(view: HTMLElement, range: Range, hit: Hit): boolean {
  const frame = view.getBoundingClientRect();
  if (hit.diff < 0) {
    // A file's header stays at the top of the view while its diff is under it, so go by where the file starts.
    const top = files(view)[hit.section]?.getBoundingClientRect().top ?? 0;
    return top >= frame.top - 1 && top <= frame.bottom - 56;
  }
  const box = range.getBoundingClientRect();
  return box.top >= frame.top + 56 && box.bottom <= frame.bottom - 56;
}

/** The trip to a match that is under way. A newer one, or the user moving the view, ends it. */
let trip = 0;
/** The last trip that had the list scroll. */
let scrolling = 0;

/**
 * Go to the match the find is on. Its line may not be drawn, and the list
 * changes height as its diffs draw, so the scrolling is left to the list: it
 * asks where the line belongs on every pass until that holds still.
 *
 * The engine's own scroll anchoring is off meanwhile, and until the diffs near
 * the new place have drawn. A diff that has not drawn is one tall spacer;
 * WebKit anchors to it, and moves the view by thousands of pixels when lines
 * take its place. It is back on afterwards, because it is what holds the view
 * while a running turn's diff grows.
 */
function go() {
  const id = ++trip;
  const view = body();
  const state = useStore.getState().changesFind;
  const hit = state ? hits[state.index] : undefined;
  const at = paint();
  if (!view || !hit) return;
  if (at.length && shows(view, at[0], hit)) {
    sideways(at[0]);
    return;
  }
  const list = scrollers.get(view);
  if (!list) return;
  const head = files(view)[hit.section]?.querySelector<HTMLElement>('.file-head');
  if (head?.getAttribute('aria-expanded') === 'false') head.click();
  scrolling = id;
  view.style.overflowAnchor = 'none';
  list.scrollSpanIntoView({
    align: 'start',
    resolveSpan: () => {
      const to = id === trip && view.isConnected ? place(view, hit) : undefined;
      // A third of the way down the view, or at its top for a file's header.
      return to && { top: to.top - (to.head ? 0 : view.clientHeight / 3), height: view.clientHeight };
    },
    // Also when a newer trip, or the user, cut this one short.
    onDone: () => {
      const arrived = performance.now();
      const anchor = () => {
        // A newer trip has the list scrolling: the anchoring is its to put back.
        if (id !== scrolling) return;
        const now = performance.now();
        if (now - drewAt < 150 && now - arrived < 2000) requestAnimationFrame(anchor);
        else view.style.overflowAnchor = '';
      };
      anchor();
      if (id !== trip) return;
      const drawn = paint();
      if (drawn.length) sideways(drawn[0]);
    },
  });
}

function publish(query: string, index: number) {
  const s = useStore.getState();
  useStore.setState({
    changesFind: { sessionId: s.activeId, query, terms: query ? [query] : [], count: hits.length, index, focus: s.changesFind?.focus ?? 0 },
  });
}

/** Look for `query` in the diffs the panel shows and go to the first match at or below the top of the view. */
export function changesFind(query: string) {
  hits = search(query);
  publish(query, fromView(1));
  go();
}

/** Go to the next (1) or previous (-1) match, wrapping around. */
export function changesFindStep(d: number) {
  const state = useStore.getState().changesFind;
  if (!state || !state.terms.length) return false;
  const index = hits[state.index] ? (state.index + d + hits.length) % hits.length : fromView(d);
  publish(state.query, index);
  go();
}

/** What the panel shows changed: another turn or scope, new edits, the other layout. Search again without moving the view. */
export function changesFindSource(next: FindSection[], layout: 'unified' | 'split') {
  sections = next;
  split = layout === 'split';
  const state = useStore.getState().changesFind;
  if (!state || !state.terms.length) return;
  const was = hits[state.index];
  hits = search(state.query);
  // Stay on the match the view was on, if it is still there.
  const index = was
    ? hits.findIndex((h) => h.path === was.path && h.diff === was.diff && h.side === was.side && h.line === was.line && h.nth === was.nth)
    : -1;
  if (index !== state.index || hits.length !== state.count) publish(state.query, index);
  repaint();
}

/** Stop travelling to a match: the user moved the view. */
export function changesFindStop() {
  trip++;
}

export function changesFindClear() {
  trip++;
  hits = [];
  if (useStore.getState().changesFind) useStore.setState({ changesFind: null });
  paint();
}
