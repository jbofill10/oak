// The brain as a graph: what its entries have in common, as nodes and links.
//
// Entries hang off their subjects, and subjects off the project. Four more
// ties cross that tree: an entry that replaces another, an entry that names
// another in its text, entries that govern the same file, and entries that
// came out of the same session.

import type { BrainEntry, BrainSubject, Session } from '../types';

export type NodeKind = 'project' | 'subject' | 'entry' | 'file' | 'session';
export type LinkKind = 'project' | 'subject' | 'replaces' | 'mentions' | 'file' | 'session';

export interface GraphNode {
  /** `project`, `subject:<name>`, an entry ID, `file:<scope>` or `session:<id>`. */
  id: string;
  kind: NodeKind;
  label: string;
  entry?: BrainEntry;
  subject?: BrainSubject;
  /** The subject's overview entry, read with the subject instead of as a node. */
  overview?: BrainEntry;
  /** The scope a file node stands for, as entries write it. */
  path?: string;
  sessionId?: string;
  /** Entries tied to this node, for nodes that group entries. */
  entries: BrainEntry[];
  // Set by the layout.
  x?: number;
  y?: number;
  vx?: number;
  vy?: number;
  fx?: number | null;
  fy?: number | null;
}

export interface GraphLink {
  source: GraphNode;
  target: GraphNode;
  kind: LinkKind;
}

export interface GraphOptions {
  /** Files that two or more entries govern. */
  files: boolean;
  /** Sessions that two or more entries came out of. */
  sessions: boolean;
  /** Entries no longer in force: rejected, replaced or retracted. */
  retired: boolean;
}

export interface Graph {
  nodes: GraphNode[];
  links: GraphLink[];
}

export const inForce = (entry: BrainEntry) => entry.status === 'pending' || entry.status === 'accepted';

/** A scope as a short label: the file's name, or the last directory of a glob. */
function fileLabel(scope: string): string {
  const parts = scope.split('/').filter(Boolean);
  const last = parts[parts.length - 1] ?? scope;
  return last.includes('*') && parts.length > 1 ? `${parts[parts.length - 2]}/${last}` : last;
}

const clip = (text: string, max: number) => (text.length > max ? `${text.slice(0, max - 1)}…` : text);

/** Entry IDs a text names, such as `B-12`. */
function mentioned(entry: BrainEntry): string[] {
  const text = [entry.statement, entry.brief, entry.instead, entry.why, entry.evidence ?? '', ...entry.rejected].join(' ');
  return [...new Set(Array.from(text.matchAll(/\bB-\d+\b/g), (m) => m[0]))].filter((id) => id !== entry.id);
}

export function buildGraph(
  entries: BrainEntry[],
  subjects: BrainSubject[],
  projectName: string,
  sessions: Session[],
  options: GraphOptions,
): Graph {
  const nodes: GraphNode[] = [];
  const links: GraphLink[] = [];
  const byId = new Map<string, GraphNode>();
  const add = (node: GraphNode) => {
    nodes.push(node);
    byId.set(node.id, node);
    return node;
  };
  const tie = (a: GraphNode, b: GraphNode, kind: LinkKind) => links.push({ source: a, target: b, kind });

  const project = add({ id: 'project', kind: 'project', label: projectName, entries: [] });
  for (const subject of subjects) {
    const node = add({ id: `subject:${subject.name}`, kind: 'subject', label: subject.name, subject, entries: [] });
    tie(project, node, 'project');
  }

  const shown = entries.filter((e) => options.retired || inForce(e));
  for (const entry of shown) {
    const own = entry.subjects.map((name) => byId.get(`subject:${name}`)).filter((n): n is GraphNode => !!n);
    // A subject's overview is what its node says, not a node of its own.
    if (entry.kind === 'overview') {
      if (inForce(entry)) for (const subject of own) subject.overview = entry;
      continue;
    }
    const node = add({ id: entry.id, kind: 'entry', label: entry.id, entry, entries: [entry] });
    for (const subject of own) {
      subject.entries.push(entry);
      tie(subject, node, 'subject');
    }
    // What belongs to no subject applies to the whole project.
    if (!own.length) tie(project, node, 'project');
    project.entries.push(entry);
  }

  const entryNodes = nodes.filter((n) => n.kind === 'entry');
  const tied = new Set<string>();
  for (const node of entryNodes) {
    const old = node.entry!.supersedes ? byId.get(node.entry!.supersedes) : undefined;
    if (old?.kind === 'entry') {
      tie(node, old, 'replaces');
      tied.add(`${node.id}>${old.id}`);
    }
  }
  for (const node of entryNodes) {
    for (const id of mentioned(node.entry!)) {
      const other = byId.get(id);
      if (other?.kind !== 'entry' || tied.has(`${node.id}>${id}`) || tied.has(`${id}>${node.id}`)) continue;
      tie(node, other, 'mentions');
      tied.add(`${node.id}>${id}`);
    }
  }

  // A file or a session is worth a node only when it ties entries together.
  const group = (key: (entry: BrainEntry) => string[]) => {
    const groups = new Map<string, GraphNode[]>();
    for (const node of entryNodes) {
      for (const k of new Set(key(node.entry!))) groups.set(k, [...(groups.get(k) ?? []), node]);
    }
    return [...groups].filter(([, members]) => members.length > 1);
  };
  if (options.files) {
    for (const [scope, members] of group((e) => e.scope)) {
      const file = add({
        id: `file:${scope}`,
        kind: 'file',
        label: fileLabel(scope),
        path: scope,
        entries: members.map((m) => m.entry!),
      });
      for (const member of members) tie(member, file, 'file');
    }
  }
  if (options.sessions) {
    for (const [id, members] of group((e) => (e.provenance.session_id ? [e.provenance.session_id] : []))) {
      const title = sessions.find((s) => s.id === id)?.title ?? 'A deleted session';
      const session = add({
        id: `session:${id}`,
        kind: 'session',
        label: clip(title, 22),
        sessionId: id,
        entries: members.map((m) => m.entry!),
      });
      for (const member of members) tie(member, session, 'session');
    }
  }
  return { nodes, links };
}

/** The nodes one link away from each node. */
export function neighbours(graph: Graph): Map<string, Set<string>> {
  const near = new Map<string, Set<string>>(graph.nodes.map((n) => [n.id, new Set<string>()]));
  for (const { source, target } of graph.links) {
    near.get(source.id)?.add(target.id);
    near.get(target.id)?.add(source.id);
  }
  return near;
}
