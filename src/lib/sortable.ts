// Putting the rows of a list in another order by dragging them.

/** How far the pointer moves before a press on a row becomes a drag. */
const SLOP = 4;
/** How near a scrolling view's edge the pointer scrolls it, and the most it scrolls in a frame. */
const EDGE = 28;
const SPEED = 12;
/** How long rows take to glide into place. Matches the transitions in styles.css. */
const SETTLE_MS = 150;

/** A drag under way, from the press until its rows are back in the list's own layout. */
let sorting = false;

/**
 * Start dragging a row from a press on it. Its siblings carrying `attr` are
 * the rows it moves among. The row follows the pointer without leaving the
 * list, the rows it passes make way, and a view scrolling the list scrolls
 * near its edges. Let go and `drop` gets the rows' `attr` values in their new
 * order; Escape puts everything back. A press that does not move stays a click,
 * and one on a button or field inside the row is left to it.
 */
export function startSort(e: React.PointerEvent<HTMLElement>, attr: string, drop: (ids: string[]) => void) {
  if (sorting || !e.isPrimary || e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
  if ((e.target as Element).closest('button, input, textarea, select, a')) return;
  const row = e.currentTarget;
  const list = row.parentElement;
  if (!list) return;
  const rows = Array.from(list.children).filter((el): el is HTMLElement => el instanceof HTMLElement && el.hasAttribute(attr));
  const from = rows.indexOf(row);
  if (rows.length < 2 || from < 0) return;
  const view = scroller(list);
  const pointer = e.pointerId;
  const startX = e.clientX;
  const startY = e.clientY;
  let y = startY;
  let dragging = false;
  // Where each row sits in the list, from its top, when the drag starts.
  const tops: number[] = [];
  const heights: number[] = [];
  // Where the press was in the list, which scrolls with it.
  let pressed = 0;
  let to = from;
  let frame = 0;
  sorting = true;

  /** The rows with the dragged one at `at`, and where each would start. */
  const layout = (at: number) => {
    const order = rows.filter((r) => r !== row);
    order.splice(at, 0, row);
    const starts = new Map<HTMLElement, number>();
    let top = tops[0];
    for (const r of order) {
      starts.set(r, top);
      top += heights[rows.indexOf(r)];
    }
    return { order, starts };
  };

  const place = () => {
    const h = heights[from];
    const end = tops[rows.length - 1] + heights[rows.length - 1];
    const dy = clamp(y - list.getBoundingClientRect().top - pressed, tops[0] - tops[from], end - h - tops[from]);
    // Its place is after every other row whose middle it has passed. Held at
    // the end of the list, its middle is on the last row's, which counts.
    const middle = tops[from] + dy + h / 2;
    const passed = (i: number) => (i < from ? tops[i] + heights[i] / 2 < middle : i > from && tops[i] + heights[i] / 2 <= middle);
    to = rows.filter((_, i) => passed(i)).length;
    const { starts } = layout(to);
    rows.forEach((r, i) => {
      r.style.transform = `translateY(${r === row ? dy : (starts.get(r) ?? tops[i]) - tops[i]}px)`;
    });
  };

  const begin = () => {
    dragging = true;
    const top = list.getBoundingClientRect().top;
    for (const r of rows) {
      const box = r.getBoundingClientRect();
      tops.push(box.top - top);
      heights.push(box.height);
    }
    pressed = startY - top;
    list.classList.add('is-sorting');
    row.classList.add('is-dragged');
    document.body.classList.add('sorting');
    window.getSelection()?.removeAllRanges();
    try {
      row.setPointerCapture(pointer);
    } catch {
      // A pointer the platform does not know (a synthetic one) cannot be captured; the window still hears it.
    }
    view?.addEventListener('scroll', place);
    frame = requestAnimationFrame(scroll);
  };

  /** Near an edge of the view, scroll it while the list goes on past that edge. */
  const scroll = () => {
    frame = requestAnimationFrame(scroll);
    if (!view) return;
    const edges = view.getBoundingClientRect();
    const box = list.getBoundingClientRect();
    const step =
      y < edges.top + EDGE && box.top < edges.top
        ? y - edges.top - EDGE
        : y > edges.bottom - EDGE && box.bottom > edges.bottom
          ? y - edges.bottom + EDGE
          : 0;
    if (step) view.scrollTop += clamp((step / EDGE) * SPEED, -SPEED, SPEED);
  };

  const unlisten = () => {
    window.removeEventListener('pointermove', move);
    window.removeEventListener('pointerup', up);
    window.removeEventListener('pointercancel', cancel);
    window.removeEventListener('blur', cancel);
    window.removeEventListener('keydown', key, true);
    view?.removeEventListener('scroll', place);
    cancelAnimationFrame(frame);
  };

  /**
   * Glide the rows to where they go, then hand the list back: in its new
   * order if `keep`, else as it was. `held` says the button is still down,
   * so the click its release makes is still to come.
   */
  const finish = (keep: boolean, held = false) => {
    unlisten();
    if (!dragging) {
      sorting = false;
      return;
    }
    // The click that ends a drag is not a click on the row.
    if (held) window.addEventListener('pointerup', swallowClick, { capture: true, once: true });
    else swallowClick();
    const { order, starts } = layout(keep ? to : from);
    row.classList.add('is-settling');
    rows.forEach((r, i) => {
      r.style.transform = `translateY(${(starts.get(r) ?? tops[i]) - tops[i]}px)`;
    });
    setTimeout(() => {
      // The new order renders before the next paint, so the rows never show in the old one.
      if (keep && to !== from) drop(order.map((r) => r.getAttribute(attr) ?? ''));
      for (const r of rows) r.style.transform = '';
      list.classList.remove('is-sorting');
      row.classList.remove('is-dragged', 'is-settling');
      document.body.classList.remove('sorting');
      sorting = false;
    }, SETTLE_MS);
  };

  function move(ev: PointerEvent) {
    if (ev.pointerId !== pointer) return;
    y = ev.clientY;
    if (!dragging) {
      if (Math.hypot(ev.clientX - startX, ev.clientY - startY) < SLOP) return;
      begin();
    }
    ev.preventDefault();
    place();
  }

  function up(ev: PointerEvent) {
    if (ev.pointerId === pointer) finish(true);
  }

  function cancel() {
    finish(false);
  }

  function key(ev: KeyboardEvent) {
    if (ev.key !== 'Escape' || !dragging) return;
    // Escape is the drag's alone: it does not also leave the pane.
    ev.preventDefault();
    ev.stopPropagation();
    finish(false, true);
  }

  window.addEventListener('pointermove', move);
  window.addEventListener('pointerup', up);
  window.addEventListener('pointercancel', cancel);
  window.addEventListener('blur', cancel);
  window.addEventListener('keydown', key, true);
}

/** Keep the click about to come, the one a release makes, from reaching the page. */
function swallowClick() {
  const eat = (ev: MouseEvent) => {
    ev.stopPropagation();
    ev.preventDefault();
  };
  window.addEventListener('click', eat, { capture: true, once: true });
  setTimeout(() => window.removeEventListener('click', eat, true), 0);
}

/** The nearest element above `el` that scrolls up and down. */
function scroller(el: HTMLElement): HTMLElement | null {
  for (let p = el.parentElement; p; p = p.parentElement) {
    if (/auto|scroll/.test(getComputedStyle(p).overflowY)) return p;
  }
  return null;
}

function clamp(n: number, lo: number, hi: number) {
  return Math.min(Math.max(n, lo), hi);
}
