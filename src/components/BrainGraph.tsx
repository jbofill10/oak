import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { forceCollide, forceLink, forceManyBody, forceSimulation, forceX, forceY, type Simulation } from 'd3-force';
import { useStore } from '../store';
import type { BrainEntry, BrainKind, BrainSubject } from '../types';
import {
  buildGraph,
  inForce,
  neighbours,
  type Graph,
  type GraphLink,
  type GraphNode,
  type GraphOptions,
  type LinkKind,
} from '../lib/brainGraph';

interface View {
  x: number;
  y: number;
  k: number;
}

/** What the user would call each kind, in the order the legend lists them. */
const KINDS: [BrainKind, string][] = [
  ['decision', 'Decision'],
  ['constraint', 'Constraint'],
  ['finding', 'Finding'],
  ['fact', 'Fact'],
];

const STATUS: Record<string, string> = {
  pending: 'waits for you',
  accepted: 'in force',
  rejected: 'rejected',
  superseded: 'replaced',
  retracted: 'retracted',
};

const AFFECTS: Record<string, string> = {
  behavior: 'what you see',
  data: 'your data',
  process: 'how work is done',
  internals: 'detail',
};

/** How far apart a link holds its ends, and how hard it pulls. */
const LINKS: Record<LinkKind, [number, number]> = {
  project: [124, 0.5],
  subject: [66, 0.7],
  replaces: [48, 0.5],
  mentions: [84, 0.08],
  file: [56, 0.25],
  session: [62, 0.15],
};

const CHARGE: Record<GraphNode['kind'], number> = { project: -700, subject: -420, entry: -170, file: -130, session: -130 };

/** Half the size of an entry's mark. */
const R = 7;

const pillWidth = (node: GraphNode) => node.label.length * (node.kind === 'project' ? 7.4 : 6.7) + 22;

/** How far a node's mark reaches from its centre, sideways and down. */
function reach(node: GraphNode): [number, number] {
  if (node.kind === 'project') return [pillWidth(node) / 2, 13];
  if (node.kind === 'subject') return [pillWidth(node) / 2, 11];
  return node.kind === 'entry' ? [R, R] : [5, 5];
}

/** Room a node keeps clear around itself, label included. */
const room = (node: GraphNode) =>
  node.kind === 'project' || node.kind === 'subject' ? reach(node)[0] * 0.72 + 8 : Math.max(18, node.label.length * 2.6);

/**
 * Place the nodes. Nodes that were on screen before start where they were and
 * new ones beside what they are tied to, so a change to the brain moves the
 * picture as little as it has to. Runs to rest before anything is drawn.
 */
function settle(graph: Graph, known: Map<string, { x: number; y: number }>): Simulation<GraphNode, GraphLink> {
  let placed = 0;
  for (const node of graph.nodes) {
    const at = known.get(node.id);
    if (!at) continue;
    node.x = at.x;
    node.y = at.y;
    placed++;
  }
  graph.links.forEach((link, i) => {
    for (const [fresh, anchor] of [
      [link.target, link.source],
      [link.source, link.target],
    ]) {
      if (fresh.x !== undefined || anchor.x === undefined || anchor.y === undefined) continue;
      fresh.x = anchor.x + 30 * Math.cos(i * 2.4);
      fresh.y = anchor.y + 30 * Math.sin(i * 2.4);
    }
  });
  const project = graph.nodes.find((n) => n.kind === 'project');
  if (project) {
    project.fx = 0;
    project.fy = 0;
  }
  const simulation = forceSimulation<GraphNode, GraphLink>(graph.nodes)
    .force(
      'link',
      forceLink<GraphNode, GraphLink>(graph.links)
        // A loose entry sits closer to the project than a subject does.
        .distance((l) => (l.kind === 'project' && l.target.kind === 'entry' ? 82 : LINKS[l.kind][0]))
        .strength((l) => LINKS[l.kind][1]),
    )
    .force('charge', forceManyBody<GraphNode>().strength((n) => CHARGE[n.kind]).distanceMax(440))
    .force('collide', forceCollide<GraphNode>(room))
    .force('x', forceX<GraphNode>(0).strength(0.045))
    .force('y', forceY<GraphNode>(0).strength(0.045))
    .stop();
  const familiar = placed > graph.nodes.length * 0.8;
  if (familiar) simulation.alpha(0.25);
  for (let i = 0; i < (familiar ? 90 : 320); i++) simulation.tick();
  return simulation;
}

/** Where a link is drawn: an arrow stops short of the node it points at. */
function ends(link: GraphLink): [number, number, number, number] {
  const { source: a, target: b } = link;
  const [x1, y1, x2, y2] = [a.x ?? 0, a.y ?? 0, b.x ?? 0, b.y ?? 0];
  if (link.kind !== 'replaces' && link.kind !== 'mentions') return [x1, y1, x2, y2];
  const length = Math.hypot(x2 - x1, y2 - y1) || 1;
  const short = Math.min(length / 2, R + 5);
  return [x1, y1, x2 - ((x2 - x1) / length) * short, y2 - ((y2 - y1) / length) * short];
}

/** An entry's mark. Its shape says the kind, so the colour never has to alone. */
function Shape({ kind }: { kind: BrainKind }) {
  switch (kind) {
    case 'constraint':
      return <rect className="graph-shape" x={-6} y={-6} width={12} height={12} rx={2} />;
    case 'finding':
      return <polygon className="graph-shape" points="0,-7.5 7.5,5.5 -7.5,5.5" />;
    case 'fact':
      return <polygon className="graph-shape" points="0,-8 8,0 0,8 -8,0" />;
    default:
      return <circle className="graph-shape" r={6.5} />;
  }
}

function Mark({ node }: { node: GraphNode }) {
  if (node.kind === 'project' || node.kind === 'subject') {
    const [w, h] = reach(node);
    return (
      <>
        <rect className="graph-pill" x={-w} y={-h} width={w * 2} height={h * 2} rx={h} />
        <text className="graph-pill-text" dy="0.35em" textAnchor="middle">
          {node.label}
        </text>
      </>
    );
  }
  if (node.kind === 'file') return <rect className="graph-dot" x={-4} y={-4} width={8} height={8} rx={1.5} />;
  if (node.kind === 'session') return <circle className="graph-dot" r={4.5} />;
  return <Shape kind={node.entry!.kind} />;
}

const count = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** What a node is about, for the card that follows the pointer. */
function Card({ node }: { node: GraphNode }) {
  const waiting = node.entries.filter((e) => e.status === 'pending').length;
  const tally = `${count(node.entries.length, 'entry', 'entries')}${waiting ? `, ${waiting} waiting for you` : ''}`;
  if (node.kind === 'entry') {
    const e = node.entry!;
    const auto = e.status === 'accepted' && e.authority === 'auto';
    return (
      <>
        <div className="graph-tip-head">
          <span className="entry-id">{e.id}</span>
          <span>{e.kind}</span>
          <span>{auto ? 'let in without review' : STATUS[e.status]}</span>
          {e.affects && <span>{AFFECTS[e.affects]}</span>}
        </div>
        <div className="graph-tip-lead">{e.brief || e.statement}</div>
        {e.brief && e.instead && (
          <div className="graph-tip-more">
            <span className="entry-label">Instead of</span> {e.instead}
          </div>
        )}
        {!e.brief && e.why && <div className="graph-tip-more">{e.why}</div>}
        {(e.subjects.length > 0 || e.scope.length > 0) && (
          <div className="graph-tip-foot">
            {[...e.subjects, e.scope.length ? count(e.scope.length, 'file', 'files') : ''].filter(Boolean).join(' · ')}
          </div>
        )}
      </>
    );
  }
  if (node.kind === 'subject') {
    const s = node.subject!;
    return (
      <>
        <div className="graph-tip-head">
          <span>subject</span>
          {s.external && <span>its code is not in this project</span>}
        </div>
        <div className="graph-tip-lead">{s.description}</div>
        {node.overview && <div className="graph-tip-more">{node.overview.statement}</div>}
        <div className="graph-tip-foot">{tally}</div>
      </>
    );
  }
  const head = { project: 'project', file: 'file these entries govern', session: 'session these entries came out of' }[node.kind];
  return (
    <>
      <div className="graph-tip-head">
        <span>{head}</span>
      </div>
      <div className={`graph-tip-lead ${node.kind === 'file' ? 'mono' : ''}`}>{node.path ?? node.label}</div>
      <div className="graph-tip-foot">{tally}</div>
    </>
  );
}

function Legend({ graph }: { graph: Graph }) {
  const has = (test: (n: GraphNode) => boolean) => graph.nodes.some(test);
  const tied = (kind: LinkKind) => graph.links.some((l) => l.kind === kind);
  const swatch = (className: string, mark: React.ReactNode) => (
    <svg className={className} width={16} height={16} viewBox="-8 -8 16 16" aria-hidden>
      {mark}
    </svg>
  );
  return (
    <div className="graph-legend">
      {KINDS.map(([kind, label]) => (
        <span key={kind}>
          {swatch(`graph-entry graph-kind-${kind}`, <Shape kind={kind} />)}
          {label}
        </span>
      ))}
      {has((n) => n.entry?.status === 'pending') && (
        <span>
          {swatch('graph-entry graph-waiting graph-kind-fact', <circle className="graph-shape" r={6.5} />)}
          Hollow: waits for you
        </span>
      )}
      {has((n) => n.kind === 'file') && (
        <span>
          {swatch('', <rect className="graph-dot" x={-4} y={-4} width={8} height={8} rx={1.5} />)}
          File
        </span>
      )}
      {has((n) => n.kind === 'session') && (
        <span>
          {swatch('', <circle className="graph-dot" r={4.5} />)}
          Session
        </span>
      )}
      {(['replaces', 'mentions'] as const).filter(tied).map((kind) => (
        <span key={kind}>
          <svg width={22} height={16} viewBox="0 -8 22 16" aria-hidden>
            <line className={`graph-link graph-link-${kind}`} x1={1} x2={21} y1={0} y2={0} />
          </svg>
          {kind === 'replaces' ? 'Replaces' : 'Mentions'}
        </span>
      ))}
    </div>
  );
}

/**
 * The brain as a graph: entries around their subjects, subjects around the
 * project, with the ties that cross between them. Hovering a node reads it,
 * clicking one opens it below.
 */
export function BrainGraph(props: {
  entries: BrainEntry[];
  subjects: BrainSubject[];
  projectName: string;
  selected: string | null;
  onSelect: (id: string | null) => void;
}) {
  const { entries, subjects, projectName, selected, onSelect } = props;
  const sessions = useStore((s) => s.app?.sessions);
  const [options, setOptions] = useState<GraphOptions>({ files: true, sessions: false, retired: false });
  const [size, setSize] = useState({ w: 0, h: 0 });
  const [view, setView] = useState<View>({ x: 0, y: 0, k: 1 });
  const [hover, setHover] = useState<string | null>(null);
  const frame = useRef<HTMLDivElement>(null);
  const svg = useRef<SVGSVGElement>(null);
  const nodeEls = useRef(new Map<string, SVGGElement>());
  const linkEls = useRef<(SVGLineElement | null)[]>([]);
  const known = useRef(new Map<string, { x: number; y: number }>());
  const last = useRef<Graph | null>(null);
  const at = useRef(view);
  at.current = view;

  // Session titles only matter while sessions are drawn; the list itself changes with every status.
  const titles = options.sessions ? (sessions ?? []).map((s) => `${s.id}:${s.title}`).join('|') : '';
  const { graph, simulation } = useMemo(() => {
    for (const node of last.current?.nodes ?? []) {
      if (node.x !== undefined && node.y !== undefined) known.current.set(node.id, { x: node.x, y: node.y });
    }
    const graph = buildGraph(entries, subjects, projectName, options.sessions ? (sessions ?? []) : [], options);
    last.current = graph;
    return { graph, simulation: settle(graph, known.current) };
  }, [entries, subjects, projectName, options, titles]);
  const near = useMemo(() => neighbours(graph), [graph]);
  const shape = graph.nodes.map((n) => n.id).join('|');

  /** Move what is drawn to where the simulation has it, without a render. */
  const paint = () => {
    for (const node of graph.nodes) {
      nodeEls.current.get(node.id)?.setAttribute('transform', `translate(${node.x},${node.y})`);
    }
    graph.links.forEach((link, i) => {
      const el = linkEls.current[i];
      if (!el) return;
      const [x1, y1, x2, y2] = ends(link);
      el.setAttribute('x1', String(x1));
      el.setAttribute('y1', String(y1));
      el.setAttribute('x2', String(x2));
      el.setAttribute('y2', String(y2));
    });
  };
  useEffect(() => {
    simulation.on('tick', paint);
    return () => {
      simulation.stop();
    };
  }, [simulation]);

  useLayoutEffect(() => {
    const el = frame.current;
    if (!el) return;
    const measure = () => setSize({ w: el.clientWidth, h: el.clientHeight });
    measure();
    const watch = new ResizeObserver(measure);
    watch.observe(el);
    return () => watch.disconnect();
  }, []);

  const fit = () => {
    if (!size.w || !size.h || !graph.nodes.length) return;
    let [x0, y0, x1, y1] = [Infinity, Infinity, -Infinity, -Infinity];
    for (const node of graph.nodes) {
      const [w, h] = reach(node);
      const [x, y] = [node.x ?? 0, node.y ?? 0];
      // Room for the label under a mark.
      const label = node.kind === 'project' || node.kind === 'subject' ? 0 : 14;
      const side = Math.max(w, node.label.length * 3);
      x0 = Math.min(x0, x - side);
      x1 = Math.max(x1, x + side);
      y0 = Math.min(y0, y - h);
      y1 = Math.max(y1, y + h + label);
    }
    const pad = 22;
    const k = Math.max(0.3, Math.min(1.5, (size.w - pad * 2) / (x1 - x0 || 1), (size.h - pad * 2) / (y1 - y0 || 1)));
    setView({ k, x: size.w / 2 - (k * (x0 + x1)) / 2, y: size.h / 2 - (k * (y0 + y1)) / 2 });
  };
  // Show all of it whenever what is drawn, or the room for it, changes.
  useLayoutEffect(fit, [shape, size.w, size.h]);

  // The wheel zooms on the pointer. Registered by hand: React's wheel listener cannot stop the panel scrolling.
  useEffect(() => {
    const el = svg.current;
    if (!el) return;
    const wheel = (e: WheelEvent) => {
      e.preventDefault();
      const box = el.getBoundingClientRect();
      const [px, py] = [e.clientX - box.left, e.clientY - box.top];
      const { x, y, k } = at.current;
      const next = Math.max(0.25, Math.min(3, k * Math.exp(-e.deltaY * 0.0015)));
      setView({ k: next, x: px - ((px - x) * next) / k, y: py - ((py - y) * next) / k });
    };
    el.addEventListener('wheel', wheel, { passive: false });
    return () => el.removeEventListener('wheel', wheel);
  }, []);

  /** A press that may become a drag: of one node, or of the whole picture. */
  const press = useRef<{ node: GraphNode | null; el: Element; x: number; y: number; view: View; moved: boolean } | null>(null);
  const down = (e: React.PointerEvent, node: GraphNode | null) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    // Captured, so the drag goes on when the pointer outruns the node or leaves the picture.
    // Without capture the moves still bubble to the picture, so a refusal is no reason to give up.
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      /* not a pointer that can be captured */
    }
    press.current = { node, el: e.currentTarget, x: e.clientX, y: e.clientY, view: at.current, moved: false };
  };
  const move = (e: React.PointerEvent) => {
    const p = press.current;
    if (!p) return;
    const [dx, dy] = [e.clientX - p.x, e.clientY - p.y];
    if (!p.moved && Math.hypot(dx, dy) < 4) return;
    p.moved = true;
    if (!p.node) {
      setView({ ...p.view, x: p.view.x + dx, y: p.view.y + dy });
      return;
    }
    const box = svg.current!.getBoundingClientRect();
    const { x, y, k } = at.current;
    p.node.fx = (e.clientX - box.left - x) / k;
    p.node.fy = (e.clientY - box.top - y) / k;
    if (hover) setHover(null);
    simulation.alphaTarget(0.25).restart();
  };
  const up = (e: React.PointerEvent) => {
    const p = press.current;
    press.current = null;
    if (!p) return;
    if (p.el.hasPointerCapture(e.pointerId)) p.el.releasePointerCapture(e.pointerId);
    if (!p.moved) {
      onSelect(p.node && p.node.id !== selected ? p.node.id : null);
      return;
    }
    if (!p.node) return;
    // Let go, and it finds its place again. The project stays in the middle.
    if (p.node.kind !== 'project') {
      p.node.fx = null;
      p.node.fy = null;
    }
    simulation.alphaTarget(0);
  };

  // Pointing at a node sets it and what it is tied to apart from the rest. The
  // picked node only keeps its ties drawn strong, so the picture stays readable.
  const lit = (id: string) => !hover || id === hover || !!near.get(hover)?.has(id);
  const strong = hover ?? selected;
  const shown = hover ? graph.nodes.find((n) => n.id === hover) : undefined;
  const toggle = (key: keyof GraphOptions, label: string, title: string) => (
    <button
      type="button"
      className={`graph-toggle ${options[key] ? 'on' : ''}`}
      aria-pressed={options[key]}
      title={title}
      onClick={() => setOptions((now) => ({ ...now, [key]: !now[key] }))}
    >
      {label}
    </button>
  );
  // Few enough to name them all; past that an ID shows when you come close or point at it.
  const named = view.k >= 1.15 || graph.nodes.length <= 70;

  // The card goes beside the node on the side with more room, far enough off
  // to leave what the node is tied to in view. Where the picture is too narrow
  // for that, it goes under or over the node.
  let tip: React.CSSProperties | undefined;
  if (shown) {
    const [sx, sy] = [(shown.x ?? 0) * view.k + view.x, (shown.y ?? 0) * view.k + view.y];
    const [w, h] = [reach(shown)[0] * view.k, reach(shown)[1] * view.k];
    const width = Math.min(340, size.w - 16);
    const clear = 150 * view.k;
    const left = sx >= size.w / 2 ? Math.max(8, sx - clear - width) : Math.min(size.w - width - 8, sx + clear);
    const beside = left + width < sx - w - 12 || left > sx + w + 12;
    const upper = sy < size.h / 2;
    tip = beside
      ? { left, width, ...(upper ? { top: Math.max(8, sy - 30) } : { bottom: Math.max(8, size.h - sy - 30) }) }
      : { left: Math.max(8, Math.min(size.w - width - 8, sx - width / 2)), width, ...(upper ? { top: sy + h + 22 } : { bottom: size.h - sy + h + 12 }) };
  }

  return (
    <div className="brain-graph">
      <div className="graph-bar">
        {toggle('files', 'Files', 'Files that two or more entries govern')}
        {toggle('sessions', 'Sessions', 'Sessions that two or more entries came out of')}
        {toggle('retired', 'Retired', 'Entries that were rejected, replaced or retracted')}
        <span className="spacer" />
        <button type="button" className="graph-toggle" title="Show all of it" onClick={fit}>
          Fit
        </button>
      </div>
      <div className="graph-frame" ref={frame} data-hints="graph">
        <svg
          ref={svg}
          className={`graph-svg ${named ? 'graph-named' : ''} ${hover ? 'graph-focused' : ''}`}
          width={size.w}
          height={size.h}
          onPointerDown={(e) => down(e, null)}
          onPointerMove={move}
          onPointerUp={up}
        >
          <defs>
            <marker id="graph-arrow" viewBox="0 0 8 8" refX={7} refY={4} markerWidth={7} markerHeight={7} orient="auto">
              <path className="graph-arrow" d="M0,0.5 L7.5,4 L0,7.5 z" />
            </marker>
          </defs>
          <g transform={`translate(${view.x},${view.y}) scale(${view.k})`}>
            {graph.links.map((link, i) => {
              const [x1, y1, x2, y2] = ends(link);
              const on = strong && (link.source.id === strong || link.target.id === strong);
              return (
                <line
                  key={`${link.source.id}>${link.target.id}:${link.kind}`}
                  ref={(el) => {
                    linkEls.current[i] = el;
                  }}
                  className={`graph-link graph-link-${link.kind} ${on ? 'graph-lit' : ''}`}
                  x1={x1}
                  y1={y1}
                  x2={x2}
                  y2={y2}
                />
              );
            })}
            {graph.nodes.map((node) => {
              const e = node.entry;
              const state = e ? `graph-kind-${e.kind} ${e.status === 'pending' ? 'graph-waiting' : ''} ${inForce(e) ? '' : 'graph-retired'}` : '';
              const label = node.kind === 'project' || node.kind === 'subject' ? null : node.label;
              return (
                <g
                  key={node.id}
                  ref={(el) => {
                    if (el) nodeEls.current.set(node.id, el);
                    else nodeEls.current.delete(node.id);
                  }}
                  className={`graph-node graph-${node.kind} ${state} ${lit(node.id) ? '' : 'graph-dim'} ${node.id === selected ? 'graph-selected' : ''} ${node.id === hover ? 'graph-at' : ''}`}
                  data-node={node.id}
                  transform={`translate(${node.x},${node.y})`}
                  tabIndex={0}
                  role="button"
                  aria-label={e ? `${e.id}: ${e.brief || e.statement}` : node.label}
                  onPointerDown={(ev) => down(ev, node)}
                  onPointerEnter={() => !press.current && setHover(node.id)}
                  onPointerLeave={() => setHover((h) => (h === node.id ? null : h))}
                  onFocus={() => setHover(node.id)}
                  onBlur={() => setHover((h) => (h === node.id ? null : h))}
                  onKeyDown={(ev) => {
                    if (ev.key !== 'Enter' && ev.key !== ' ') return;
                    ev.preventDefault();
                    onSelect(node.id === selected ? null : node.id);
                  }}
                >
                  {/* Easier to point at than the mark itself. */}
                  <circle className="graph-hit" r={Math.max(14, reach(node)[0])} />
                  {node.id === selected && label && <circle className="graph-ring" r={R + 5} />}
                  <Mark node={node} />
                  {label && (
                    <text className="graph-label" y={reach(node)[1] + 12} textAnchor="middle">
                      {label}
                    </text>
                  )}
                </g>
              );
            })}
          </g>
        </svg>
        {shown && tip && (
          <div className="graph-tip" style={tip}>
            <Card node={shown} />
          </div>
        )}
      </div>
      <Legend graph={graph} />
    </div>
  );
}
