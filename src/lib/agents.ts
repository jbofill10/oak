// A session's subagents, as the Subagents tab lists and shows them.
//
// A subagent is the tool call that started it (`ToolItem.agent`): what it said
// and did are that call's children, so this only orders and words what the
// reducer already holds.

import type { AgentRun, Item, TextItem, ToolItem } from '../types';
import { describe } from './tools';

/** A subagent in the list, and how many agents deep it was started. */
export interface AgentRow {
  tool: ToolItem;
  depth: number;
}

/** Subagents started in one turn, each followed by the ones it started itself. */
export interface AgentGroup {
  /** 0 for those started outside any turn. */
  turn: number;
  rows: AgentRow[];
}

/**
 * The subagents by turn, latest turn first, so the ones at work are on top. In
 * a turn they keep the order they were started in, and a subagent's own
 * subagents come right under it.
 */
export function agentGroups(agents: ToolItem[]): AgentGroup[] {
  const ids = new Set(agents.map((a) => a.id));
  const under = new Map<string, ToolItem[]>();
  const roots: ToolItem[] = [];
  for (const tool of agents) {
    const parent = tool.agent?.parent;
    if (parent && ids.has(parent)) under.set(parent, [...(under.get(parent) ?? []), tool]);
    else roots.push(tool);
  }
  const groups = new Map<number, AgentRow[]>();
  const add = (rows: AgentRow[], tool: ToolItem, depth: number) => {
    rows.push({ tool, depth });
    for (const child of under.get(tool.id) ?? []) add(rows, child, depth + 1);
  };
  for (const root of roots) {
    const turn = root.agent?.turn ?? 0;
    if (!groups.has(turn)) groups.set(turn, []);
    add(groups.get(turn)!, root, 0);
  }
  return [...groups].sort((a, b) => b[0] - a[0]).map(([turn, rows]) => ({ turn, rows }));
}

function firstLine(text: unknown, max = 140): string {
  if (typeof text !== 'string') return '';
  const line = text.trim().split('\n')[0] ?? '';
  return line.length > max ? line.slice(0, max) + '…' : line;
}

/** What a subagent is for: the few words it was started with, else how its prompt begins. */
export function agentTitle(tool: ToolItem): string {
  const i = tool.input ?? {};
  return firstLine(tool.agent?.description || i.description) || firstLine(agentRuns(tool)[0]?.prompt) || firstLine(i.skill) || 'Subagent';
}

/**
 * Each time the subagent was set to work. A harness that does not report its
 * subagents as tasks still gave the first one its prompt in the call.
 */
export function agentRuns(tool: ToolItem): AgentRun[] {
  const runs = tool.agent?.runs ?? [];
  if (runs.length) return runs;
  const prompt = tool.input?.prompt;
  return typeof prompt === 'string' && prompt ? [{ ts: tool.ts, prompt, at: 0 }] : [];
}

/** How long the subagent has worked, over every time it was set to work. */
export function agentWorked(tool: ToolItem, now: number): number {
  const runs = tool.agent?.runs ?? [];
  if (!runs.length) return (tool.agent?.endTs ?? (tool.agent?.status === 'running' ? now : tool.ts)) - tool.ts;
  return runs.reduce((sum, run) => sum + Math.max(0, (run.endTs ?? now) - run.ts), 0);
}

/** How many tool calls the subagent has made itself. */
export function agentSteps(tool: ToolItem): number {
  let n = 0;
  for (const child of tool.children) if (child.kind === 'tool' && !isReport(child)) n++;
  return n;
}

/** What a running subagent is on right now, from the last thing it did. */
export function agentDoing(tool: ToolItem, cwd?: string, home?: string): string {
  for (let i = tool.children.length - 1; i >= 0; i--) {
    const child = tool.children[i];
    if (child.kind === 'tool') {
      if (isReport(child)) return 'Reporting back';
      const look = describe(child, cwd, home);
      return [look.verb, look.target].filter(Boolean).join(' ');
    }
    if (child.kind === 'thinking' && child.streaming) return 'Thinking';
    if (child.kind === 'text' && child.text.trim()) return firstLine(child.text);
  }
  return 'Starting';
}

/** "claude-sonnet-5-5" reads as "sonnet-5-5": every model here is a Claude. */
export function modelName(model: string | undefined): string {
  return (model ?? '').replace(/^claude-/, '');
}

/** The call a subagent hands its report back with, where the harness has it do so. */
const REPORT_TOOL = 'SubagentHandback';

export function isReport(item: Item): item is ToolItem {
  return item.kind === 'tool' && item.name === REPORT_TOOL;
}

/**
 * A subagent's items for reading. A report it handed back through a tool call
 * is its answer, so it reads as a message rather than as a call.
 */
export function agentItems(items: Item[]): Item[] {
  return items.map((item) => {
    if (!isReport(item) || typeof item.input?.message !== 'string') return item;
    const said: TextItem = { kind: 'text', key: item.key, ts: item.ts, text: item.input.message, streaming: false };
    return said;
  });
}
