// Hints: every control on screen gets a label of a letter or two, and typing
// a label presses the control as a click on it would. It is how the keyboard
// reaches what has no key of its own.
//
// What counts as a control is read off the page when the hints come up: a
// button, link or field, anything with a role that is pressed, and anything
// styled with a pointer cursor. A new control needs nothing to be reached.
//
// A label on every one of them would bury a list or a picture of many small
// things. So an area that says what it is (`data-hints="sessions"`) and holds
// a crowd gets one label for all of it, and typing that label goes into the
// area: the hints start over on what is in it alone.

import { useStore } from '../store';

/** The letters labels are made of: the home row first, then the short reaches. */
const LETTERS = 'sadfjklewcmpgh';

const CONTROLS =
  'a[href], button, input:not([type="hidden"]), select, textarea, summary, [contenteditable=""], [contenteditable="true"], ' +
  '[role="button"], [role="link"], [role="tab"], [role="option"], [role="menuitem"], [role="checkbox"], [role="switch"]';
const OFF = ':disabled, [aria-disabled="true"]';
/** What a press of the mouse would leave the keyboard on. */
const FOCUSABLE = 'a[href], button, input, select, textarea, [tabindex], [contenteditable=""], [contenteditable="true"]';
/** More controls than this in one area are a crowd, and share a label. */
const CROWD = 6;

interface Box {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

interface Found {
  el: Element;
  /** The window, cut down by every scrolling view the control sits in. */
  clip: Box;
  /** The part of the control that shows. */
  seen: Box;
  /** On an area standing for the crowd in it: what the area is called. */
  area?: string;
}

interface Hint extends Found {
  label: string;
  tag: HTMLElement;
  /** Around an area, the line that shows how far it reaches. */
  edge?: HTMLElement;
  width: number;
  height: number;
  /** Where the label and the line were last put, so a frame in which nothing moved writes nothing. */
  at: string;
  around: string;
}

let hints: Hint[] = [];
let typed = '';
let layer: HTMLElement | null = null;
let frame = 0;
let after: (() => void) | undefined;
let home: Element | null = null;
/** Where the hints are: the window or the dialog over it first, then each area gone into, with what it shows through. */
let path: { el: Element; clip: Box }[] = [];

/**
 * `count` labels, none of them the start of another, as short as they come:
 * each pass trades one label for a longer one per letter, until there are enough.
 */
export function hintLabels(count: number): string[] {
  const out = [''];
  let at = 0;
  while (out.length - at < count || out.length === 1) {
    const stem = out[at++];
    for (const letter of LETTERS) out.push(stem + letter);
  }
  return out.slice(at, at + count);
}

function meet(a: Box, b: Box): Box | null {
  const box = { left: Math.max(a.left, b.left), top: Math.max(a.top, b.top), right: Math.min(a.right, b.right), bottom: Math.min(a.bottom, b.bottom) };
  return box.right - box.left >= 1 && box.bottom - box.top >= 1 ? box : null;
}

const windowBox = (): Box => ({ left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight });

/** What a click at a point would land on, through the shadow roots the diffs draw into. */
function under(x: number, y: number): Element | null {
  let el = document.elementFromPoint(x, y);
  while (el?.shadowRoot) {
    const inner = el.shadowRoot.elementFromPoint(x, y);
    if (!inner || inner === el) break;
    el = inner;
  }
  return el;
}

function holds(el: Element, node: Node | null): boolean {
  for (let n = node; n; n = n.parentNode ?? (n instanceof ShadowRoot ? n.host : null)) if (n === el) return true;
  return false;
}

/**
 * Whether a click could land on the control: the middle of what shows of it,
 * or two points near its edges, are not under something else. A sliver
 * showing beside a menu that covers the rest does not count.
 */
function reachable(el: Element, seen: Box): boolean {
  const x = (seen.left + seen.right) / 2;
  const y = (seen.top + seen.bottom) / 2;
  if (holds(el, under(x, y))) return true;
  const edges = [
    [seen.left + 2, y],
    [seen.right - 2, y],
    [x, seen.top + 2],
    [x, seen.bottom - 2],
  ];
  return edges.filter(([px, py]) => holds(el, under(px, py))).length >= 2;
}

/**
 * Gather the controls under `el` that show. `lit` says the pointer cursor is
 * already on above `el`: what inherits it is part of the control that set it.
 * An area other than `root`, the one the hints are in, stands for its
 * controls when they are a crowd.
 */
function scan(el: Element, clip: Box, lit: boolean, out: Found[], root: Element) {
  // An icon is a picture of its control, not one itself.
  if (el === layer || el.matches('svg[aria-hidden="true"]')) return;
  const style = getComputedStyle(el);
  if (style.display === 'none') return;
  const rect = el.getBoundingClientRect();
  const sized = rect.width > 0 || rect.height > 0;
  if (style.position === 'fixed') clip = windowBox();
  const seen = sized ? meet(rect, clip) : null;
  // Out of view, and so is what is in it. An element with no box of its own says nothing of its children.
  if (sized && !seen) return;
  const pointer = style.cursor === 'pointer';
  if (seen && (el.matches(CONTROLS) || (pointer && !lit)) && !el.matches(OFF) && style.visibility !== 'hidden' && reachable(el, seen)) {
    out.push({ el, clip, seen });
  }
  const inner = seen && (style.overflowX !== 'visible' || style.overflowY !== 'visible') ? seen : clip;
  const area = el === root ? null : el.getAttribute('data-hints');
  const into = area && seen ? [] : out;
  for (const child of el.children) scan(child, inner, pointer, into, root);
  if (el.shadowRoot) for (const child of el.shadowRoot.children) scan(child, inner, pointer, into, root);
  if (into === out || !area || !seen) return;
  // The control under the cursor, a row of a list, is what the next press is likeliest for: it and
  // what is on it keep labels of their own. A view that merely holds the keyboard is not such a control.
  const cursor = document.activeElement;
  const row = cursor && into.some((f) => f.el === cursor) ? cursor : null;
  const near = (f: Found) => !!row && row.contains(f.el);
  // An area inside this one answers for itself, crowd or not.
  const own = into.filter((f) => !f.area && !near(f));
  if (own.length <= CROWD) out.push(...into);
  else out.push({ el, clip, seen, area }, ...into.filter((f) => f.area || near(f)));
}

/** Put each label at the corner of what shows of its control, and hide the ones that are out of the running. */
function place(): number {
  // Measure everything, then move everything: a label moved in between would have the page laid out again for the next one.
  const spots = hints.map((h) => {
    const seen = h.label.startsWith(typed) && h.el.isConnected ? meet(h.el.getBoundingClientRect(), h.clip) : null;
    if (!seen) return null;
    // A control's label hangs on its corner, so the control still reads under it. An area's sits in its middle, as the one label for all of it.
    const [left, top] = h.area ? [(seen.left + seen.right - h.width) / 2, (seen.top + seen.bottom - h.height) / 2] : [seen.left - 4, seen.top - 7];
    const x = Math.max(0, Math.min(left, window.innerWidth - h.width));
    const y = Math.max(0, Math.min(top, window.innerHeight - h.height));
    return { at: `translate(${Math.round(x)}px, ${Math.round(y)}px)`, around: h.edge ? outline(seen) : '' };
  });
  hints.forEach((h, i) => {
    const at = spots[i]?.at ?? '';
    const around = spots[i]?.around ?? '';
    if (h.edge && around !== h.around) {
      h.around = around;
      h.edge.hidden = !around;
      h.edge.style.cssText = around;
    }
    if (at === h.at) return;
    h.at = at;
    h.tag.hidden = !at;
    h.tag.style.transform = at;
  });
  return spots.filter(Boolean).length;
}

/** The style that puts an area's line around what shows of it. */
function outline(seen: Box): string {
  return `transform: translate(${Math.round(seen.left)}px, ${Math.round(seen.top)}px); width: ${Math.round(seen.right - seen.left)}px; height: ${Math.round(seen.bottom - seen.top)}px`;
}

/** Show what has been typed of each label apart from what is still to type. */
function draw() {
  for (const h of hints) {
    const done = document.createElement('b');
    done.textContent = h.label.slice(0, typed.length);
    const name = document.createElement('i');
    name.textContent = h.area ?? '';
    h.tag.replaceChildren(done, h.label.slice(typed.length), ...(h.area ? [name] : []));
  }
  place();
}

/** The page moves under the labels: a conversation scrolls as the agent writes. They follow. */
function follow() {
  // With nothing left to press, the hints are over.
  if (!place()) return stopHints();
  frame = requestAnimationFrame(follow);
}

/**
 * Press a control as the mouse would: down, the keyboard to it, up, click.
 * Handlers on any of those hear it, and a field or a row takes the keyboard.
 */
function press(h: Hint) {
  const { el } = h;
  const seen = (el.isConnected && meet(el.getBoundingClientRect(), h.clip)) || h.seen;
  const at = { bubbles: true, cancelable: true, composed: true, view: window, clientX: (seen.left + seen.right) / 2, clientY: (seen.top + seen.bottom) / 2, button: 0 };
  const pointer = { ...at, pointerId: 1, pointerType: 'mouse', isPrimary: true };
  el.dispatchEvent(new PointerEvent('pointerdown', { ...pointer, buttons: 1 }));
  const kept = el.dispatchEvent(new MouseEvent('mousedown', { ...at, buttons: 1, detail: 1 }));
  // A handler that refused the press wants the keyboard left where it is.
  if (kept && el.isConnected && el.matches(FOCUSABLE)) (el as HTMLElement | SVGElement).focus({ preventScroll: true });
  // What the press did may have taken the control away; then there is nothing to let go of.
  if (el.isConnected) el.dispatchEvent(new PointerEvent('pointerup', pointer));
  if (el.isConnected) el.dispatchEvent(new MouseEvent('mouseup', { ...at, detail: 1 }));
  if (el.isConnected) el.dispatchEvent(new MouseEvent('click', { ...at, detail: 1 }));
}

/**
 * Label what shows in the innermost place the hints have gone into. The
 * shortest labels go to the areas, each the way to many controls, then to
 * where the keyboard is. False when there is nothing there to label.
 */
function build(): boolean {
  const here = path[path.length - 1];
  if (!layer || !here?.el.isConnected) return false;
  const root = here.el;
  const found: Found[] = [];
  scan(root, here.clip, false, found, root);
  if (!found.length) return false;
  const far = (f: Found) => Number(!home?.contains(f.el));
  found.sort((a, b) => Number(!a.area) - Number(!b.area) || far(a) - far(b) || a.seen.top - b.seen.top || a.seen.left - b.seen.left);
  const labels = hintLabels(found.length);
  layer.replaceChildren();
  // Gone into an area, its line stays up: it says where these labels are.
  if (path.length > 1) {
    const box = meet(root.getBoundingClientRect(), here.clip);
    const around = document.createElement('div');
    around.className = 'hint-area is-open';
    if (box) around.style.cssText = outline(box);
    layer.append(around);
  }
  hints = found.map((f, i) => {
    const tag = document.createElement('span');
    tag.className = f.area ? 'hint is-area' : 'hint';
    let edge: HTMLElement | undefined;
    if (f.area) {
      edge = document.createElement('div');
      edge.className = 'hint-area';
      layer!.append(edge);
    }
    layer!.append(tag);
    return { ...f, label: labels[i], tag, edge, width: 0, height: 0, at: '?', around: '?' };
  });
  typed = '';
  draw();
  // Once they have their text: how much room each takes, to keep it inside the window.
  for (const h of hints) [h.width, h.height] = [h.tag.offsetWidth, h.tag.offsetHeight];
  place();
  return true;
}

export function hinting(): boolean {
  return layer !== null;
}

/**
 * Label every control that shows and wait for a label to be typed. The
 * controls inside `where`, where the keyboard is, get the shortest labels.
 * `done` runs after a control was pressed.
 */
export function startHints(where: Element | null, done?: () => void) {
  stopHints();
  // What only shows under the pointer has to show without one, before anything is measured.
  document.body.classList.add('hinting');
  // A dialog covers everything else, so only what is in it can be pressed.
  const overlays = document.querySelectorAll('.overlay');
  layer = document.createElement('div');
  layer.className = 'hints';
  layer.setAttribute('aria-hidden', 'true');
  document.body.append(layer);
  home = where;
  path = [{ el: overlays[overlays.length - 1] ?? document.body, clip: windowBox() }];
  if (!build()) return stopHints();
  after = done;
  frame = requestAnimationFrame(follow);
  useStore.setState({ hinting: true });
}

export function stopHints() {
  if (!layer) return;
  cancelAnimationFrame(frame);
  layer.remove();
  layer = null;
  hints = [];
  path = [];
  home = null;
  typed = '';
  after = undefined;
  document.body.classList.remove('hinting');
  if (useStore.getState().hinting) useStore.setState({ hinting: false });
}

/**
 * A key while the hints are up. Every key is theirs: a slip must not land on
 * whatever is underneath. A letter narrows the labels down, and the last
 * letter of one presses its control, or goes into its area. Backspace takes a
 * letter back, and with none typed steps out of the area again.
 */
export function hintKey(e: KeyboardEvent) {
  e.preventDefault();
  e.stopImmediatePropagation();
  if (e.key === 'Escape' || (e.ctrlKey && e.key.toLowerCase() === 'f')) return stopHints();
  if (e.key === 'Backspace') {
    if (typed) {
      typed = typed.slice(0, -1);
      return draw();
    }
    if (path.length < 2) return;
    path.pop();
    if (!build()) stopHints();
    return;
  }
  if (e.ctrlKey || e.altKey || e.metaKey || e.key.length !== 1) return;
  const next = typed + e.key.toLowerCase();
  const left = hints.filter((h) => !h.tag.hidden && h.label.startsWith(next));
  // A letter no label goes on with is a slip, and changes nothing.
  if (!left.length) return;
  typed = next;
  const hit = left.find((h) => h.label === next);
  if (!hit) return draw();
  if (hit.area) {
    path.push({ el: hit.el, clip: hit.clip });
    // An area that emptied in the meantime leaves the hints where they were.
    if (!build()) {
      path.pop();
      if (!build()) stopHints();
    }
    return;
  }
  const done = after;
  stopHints();
  press(hit);
  done?.();
}
