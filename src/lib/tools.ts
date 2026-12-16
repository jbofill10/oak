// How each tool call reads in the timeline: a verb, a target, and optional stats.

import type { FileChange, ToolItem } from '../types';
import { changePatch, countDiff, countHunks, countLines, relPath } from './format';

export type ToolIcon =
  | 'terminal'
  | 'read'
  | 'edit'
  | 'create'
  | 'search'
  | 'web'
  | 'agent'
  | 'todo'
  | 'question'
  | 'plan'
  | 'skill'
  | 'brain'
  | 'plug'
  | 'tool';

export interface ToolLook {
  icon: ToolIcon;
  verb: string;
  target: string;
  /** Render the target in monospace. */
  mono: boolean;
  stats?: { add: number; del: number };
}

/** `Patch` is how Oak names a Codex file change. */
export const EDIT_TOOLS = new Set(['Edit', 'Write', 'MultiEdit', 'NotebookEdit', 'Patch']);

/** Oak's own tools, which read and write the project brain. */
export const BRAIN_TOOLS = 'mcp__oak__brain_';

function oneLine(text: unknown, max = 140): string {
  if (typeof text !== 'string') return '';
  const line = text.trim().split('\n')[0] ?? '';
  return line.length > max ? line.slice(0, max) + '…' : line;
}

function editStats(tool: ToolItem): { add: number; del: number } | undefined {
  const r = tool.structured;
  if (r && Array.isArray(r.structuredPatch) && r.structuredPatch.length) return countHunks(r.structuredPatch);
  const i = tool.input ?? {};
  if (tool.name === 'Write' && typeof i.content === 'string') return { add: countLines(i.content), del: 0 };
  if (tool.name === 'Edit' && typeof i.new_string === 'string') {
    return { add: countLines(i.new_string), del: countLines(i.old_string) };
  }
  if (tool.name === 'MultiEdit' && Array.isArray(i.edits)) {
    let add = 0;
    let del = 0;
    for (const e of i.edits) {
      add += countLines(e.new_string);
      del += countLines(e.old_string);
    }
    return { add, del };
  }
  return undefined;
}

export function describe(tool: ToolItem, cwd?: string, home?: string): ToolLook {
  const i = tool.input ?? {};
  const path = (p: unknown) => relPath(typeof p === 'string' ? p : '', cwd, home);
  switch (tool.name) {
    case 'Bash':
      return { icon: 'terminal', verb: oneLine(i.description, 80) || 'Run', target: oneLine(i.command, 200), mono: true };
    case 'Read': {
      let target = path(i.file_path);
      if (i.offset || i.limit) {
        const start = i.offset ?? 1;
        target += i.limit ? `:${start}-${start + i.limit - 1}` : `:${start}`;
      }
      return { icon: 'read', verb: 'Read', target, mono: true };
    }
    case 'Edit':
    case 'MultiEdit':
      return { icon: 'edit', verb: 'Edit', target: path(i.file_path), mono: true, stats: editStats(tool) };
    case 'Write': {
      const created = tool.structured?.type === 'create';
      return {
        icon: created ? 'create' : 'edit',
        verb: created ? 'Create' : 'Write',
        target: path(i.file_path),
        mono: true,
        stats: editStats(tool),
      };
    }
    case 'NotebookEdit':
      return { icon: 'edit', verb: 'Edit notebook', target: path(i.notebook_path), mono: true };
    case 'Patch': {
      const changes: FileChange[] = Array.isArray(i.changes) ? i.changes : [];
      const stats = { add: 0, del: 0 };
      for (const c of changes) {
        const n = countDiff(changePatch(c, 'f'));
        stats.add += n.add;
        stats.del += n.del;
      }
      const created = changes.length > 0 && changes.every((c) => c.kind?.type === 'add');
      const removed = changes.length > 0 && changes.every((c) => c.kind?.type === 'delete');
      return {
        icon: created ? 'create' : 'edit',
        verb: created ? 'Create' : removed ? 'Delete' : 'Edit',
        target: changes.map((c) => path(c.path)).join(', '),
        mono: true,
        stats,
      };
    }
    case 'Glob':
      return { icon: 'search', verb: 'Find files', target: oneLine(i.pattern), mono: true };
    case 'Grep': {
      const where = i.path ? ` in ${path(i.path)}` : i.glob ? ` in ${i.glob}` : '';
      return { icon: 'search', verb: 'Search', target: oneLine(i.pattern) + where, mono: true };
    }
    case 'WebFetch':
      return { icon: 'web', verb: 'Fetch', target: oneLine(i.url), mono: false };
    case 'WebSearch':
      return { icon: 'web', verb: 'Search the web', target: oneLine(i.query), mono: false };
    case 'Task':
    case 'Agent':
      return {
        icon: 'agent',
        verb: i.subagent_type ? `Agent · ${i.subagent_type}` : 'Agent',
        target: oneLine(i.description || i.prompt),
        mono: false,
      };
    case 'SubagentHandback':
      return { icon: 'agent', verb: 'Report back', target: oneLine(i.message), mono: false };
    case 'TodoWrite':
      return { icon: 'todo', verb: 'Update todos', target: '', mono: false };
    case 'AskUserQuestion':
      return { icon: 'question', verb: 'Question', target: oneLine(i.questions?.[0]?.question), mono: false };
    case 'ExitPlanMode':
      return { icon: 'plan', verb: 'Plan', target: oneLine(i.plan), mono: false };
    case 'EnterPlanMode':
      return { icon: 'plan', verb: 'Enter plan mode', target: '', mono: false };
    case 'Skill':
      return { icon: 'skill', verb: 'Skill', target: oneLine(i.skill) + (i.args ? ` ${oneLine(i.args, 60)}` : ''), mono: true };
    case 'ToolSearch':
      return { icon: 'search', verb: 'Find tools', target: oneLine(i.query), mono: true };
  }
  if (tool.name.startsWith(BRAIN_TOOLS)) {
    const brain = (verb: string, target: unknown, mono = false): ToolLook => ({ icon: 'brain', verb, target: oneLine(target), mono });
    switch (tool.name.slice(BRAIN_TOOLS.length)) {
      case 'record':
        return brain('Propose to brain', i.statement);
      case 'search':
        return brain('Search brain', i.query || i.path || i.subject);
      case 'subject':
        return brain('Read brain', i.name || 'subjects');
      case 'get':
        return brain('Read brain', i.id, true);
      case 'define_subject':
        return brain('Define subject', i.name);
      case 'revise':
        return brain('Reword brain entry', i.id, true);
      case 'retract':
        return brain('Retract from brain', i.id, true);
    }
  }
  if (tool.name.startsWith('mcp__')) {
    const [, server, ...rest] = tool.name.split('__');
    return { icon: 'plug', verb: server.replace(/_/g, ' '), target: rest.join('__'), mono: true };
  }
  // Unknown tool: show the first short string argument.
  const first = Object.values(i).find((v) => typeof v === 'string' && v.length > 0);
  return { icon: 'tool', verb: tool.name, target: oneLine(first, 120), mono: false };
}
