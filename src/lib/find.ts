// Find in conversation: highlights matches in the rendered timeline and walks
// between them. It works on the DOM that is on screen, so what is folded away
// (tool output, thoughts) is not searched.

import { useStore } from '../store';

/** Matches in document order. Ranges are live, so they follow small edits to the page. */
let ranges: Range[] = [];

export const painted = typeof CSS !== 'undefined' && 'highlights' in CSS && typeof Highlight !== 'undefined';

const INLINE = new Set(['SPAN', 'A', 'B', 'STRONG', 'EM', 'I', 'CODE', 'KBD', 'MARK', 'S', 'DEL', 'SUB', 'SUP', 'U', 'SMALL']);

/** Text nodes of one block read as one string, so a phrase can cross bold or code. */
function blockOf(node: Node): Element | null {
  let el = node.parentElement;
  while (el && INLINE.has(el.tagName)) el = el.parentElement;
  return el;
}

/** A term as typed, matched in any case. */
export const pattern = (term: string) => new RegExp(term.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), 'gi');

/** Every match of `terms` in the text under `root`, in document order. */
export function collect(root: HTMLElement, terms: string[]): Range[] {
  const patterns = terms.filter(Boolean).map(pattern);
  if (!patterns.length) return [];
  const out: Range[] = [];
  let block: Element | null = null;
  let nodes: Text[] = [];
  const flush = () => {
    if (!nodes.length) return;
    const text = nodes.map((n) => n.data).join('');
    const spans: [number, number][] = [];
    for (const re of patterns) for (const m of text.matchAll(re)) spans.push([m.index, m.index + m[0].length]);
    spans.sort((a, b) => a[0] - b[0]);
    // Both cursors only move forward, because the spans are sorted by start.
    let first = 0;
    let before = 0;
    for (const [start, end] of spans) {
      while (first < nodes.length - 1 && before + nodes[first].length <= start) before += nodes[first++].length;
      let last = first;
      let upTo = before;
      while (last < nodes.length - 1 && upTo + nodes[last].length < end) upTo += nodes[last++].length;
      const range = document.createRange();
      range.setStart(nodes[first], start - before);
      range.setEnd(nodes[last], end - upTo);
      out.push(range);
    }
    nodes = [];
  };
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const owner = blockOf(node);
    if (owner !== block) {
      flush();
      block = owner;
    }
    nodes.push(node as Text);
  }
  flush();
  return out;
}

function paint(index: number) {
  const at = ranges[index];
  if (painted) {
    if (ranges.length) CSS.highlights.set('oak-find', new Highlight(...ranges));
    else CSS.highlights.delete('oak-find');
    if (at) {
      const current = new Highlight(at);
      current.priority = 1;
      CSS.highlights.set('oak-find-at', current);
    } else CSS.highlights.delete('oak-find-at');
  } else {
    // Without the highlight API the selection marks the match the view is on.
    const selection = window.getSelection();
    selection?.removeAllRanges();
    if (at) selection?.addRange(at.cloneRange());
  }
}

const scroller = () => document.querySelector<HTMLElement>('.timeline');
const content = () => document.querySelector<HTMLElement>('.timeline-inner');

/** Bring a match into the comfortable part of the view. */
function reveal(target: Range | Element) {
  const view = scroller();
  if (!view) return;
  const box = target.getBoundingClientRect();
  const frame = view.getBoundingClientRect();
  if (box.top < frame.top + 56 || box.bottom > frame.bottom - 56) view.scrollTop += box.top - frame.top - frame.height / 3;
}

/** The match to start from when the view is not on one: the first below the top edge, or the last above it. */
function fromView(d: number): number {
  if (!ranges.length) return -1;
  const top = scroller()?.getBoundingClientRect().top ?? 0;
  const below = ranges.findIndex((r) => r.getBoundingClientRect().bottom > top);
  if (d > 0) return Math.max(0, below);
  return below <= 0 ? ranges.length - 1 : below - 1;
}

function publish(query: string, terms: string[], index: number, focus?: boolean) {
  const prev = useStore.getState().find;
  const sessionId = useStore.getState().activeId;
  useStore.setState({
    find: { sessionId, query, terms, count: ranges.length, index, focus: focus ? Date.now() : (prev?.focus ?? 0) },
  });
}

/**
 * Look for `terms` (the query as one phrase unless given) and go to the first
 * match at or below the top of the view, or the first one inside `within`.
 */
export function find(query: string, opts: { terms?: string[]; within?: Element[]; focus?: boolean } = {}) {
  const terms = opts.terms ?? (query ? [query] : []);
  const root = content();
  ranges = root ? collect(root, terms) : [];
  let index = -1;
  if (opts.within) {
    index = ranges.findIndex((r) => opts.within!.some((el) => el.contains(r.startContainer)));
  } else index = fromView(1);
  paint(index);
  if (ranges[index]) reveal(ranges[index]);
  publish(query, terms, index, opts.focus);
  return index >= 0;
}

/** Search again after the conversation changed. Returns the match the view was on, or -1 if it is gone. */
function recollect(): number {
  const state = useStore.getState().find;
  const root = content();
  if (!state || !root) return -1;
  const was = ranges[state.index];
  ranges = collect(root, state.terms);
  if (!ranges.length || !was || !was.startContainer.isConnected) return -1;
  const same = ranges.findIndex((r) => r.compareBoundaryPoints(Range.START_TO_START, was) >= 0);
  return same < 0 ? ranges.length - 1 : same;
}

/** Go to the next (1) or previous (-1) match, wrapping around. */
export function findStep(d: number) {
  const state = useStore.getState().find;
  if (!state || !state.terms.length) return false;
  const was = recollect();
  const index = was >= 0 ? (was + d + ranges.length) % ranges.length : fromView(d);
  paint(index);
  if (ranges[index]) reveal(ranges[index]);
  publish(state.query, state.terms, index);
}

/** Repaint after new output arrived, without moving the view. */
export function findRefresh() {
  const state = useStore.getState().find;
  if (!state || !state.terms.length) return;
  const index = recollect();
  paint(index);
  if (index !== state.index || ranges.length !== state.count) publish(state.query, state.terms, index);
}

export function findClear() {
  ranges = [];
  paint(-1);
  if (useStore.getState().find) useStore.setState({ find: null });
}

/** Scroll to a message, lighting up the words a search matched in it when there are any. */
export function findAt(anchors: HTMLElement[], terms: string[]) {
  if (!anchors.length) return;
  const hit = terms.length > 0 && find(terms.join(' '), { terms, within: anchors });
  const state = useStore.getState().find;
  const el = (hit && state && anchors.find((a) => a.contains(ranges[state.index].startContainer))) || anchors[0];
  if (!hit) reveal(el);
  flash(el);
}

function flash(el: HTMLElement) {
  el.classList.remove('flash');
  // Restart the animation when the same message is found twice in a row.
  void el.offsetWidth;
  el.classList.add('flash');
  setTimeout(() => el.classList.remove('flash'), 1600);
}
