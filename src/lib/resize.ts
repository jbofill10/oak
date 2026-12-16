/** The edge a drag sizes something by, and how narrow and wide that may get. */
export interface Edge {
  side: 'left' | 'right';
  min: number;
  max: () => number;
}

/** A side panel: sized by its left edge, and it leaves the conversation room. */
const PANEL: Edge = { side: 'left', min: 340, max: () => window.innerWidth - 560 };

/** Drag handler for the edge of something sized by dragging: a side panel's left edge, unless `edge` says otherwise. */
export function startResize(e: React.MouseEvent, width: number, setWidth: (width: number) => void, edge: Edge = PANEL) {
  e.preventDefault();
  const startX = e.clientX;
  const move = (ev: MouseEvent) => {
    const moved = edge.side === 'left' ? startX - ev.clientX : ev.clientX - startX;
    setWidth(Math.min(Math.max(width + moved, edge.min), edge.max()));
  };
  const up = () => {
    window.removeEventListener('mousemove', move);
    window.removeEventListener('mouseup', up);
    document.body.classList.remove('resizing');
  };
  document.body.classList.add('resizing');
  window.addEventListener('mousemove', move);
  window.addEventListener('mouseup', up);
}
