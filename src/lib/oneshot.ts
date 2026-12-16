import type { AppState, Client, HarnessInfo, ModelInfo } from '../types';
import { clientsFor } from './hosts';

/**
 * A one-shot session's first prompt: the user's description handed to the
 * harness's `/goal`, which keeps the agent at it until the goal is met.
 * A description that already starts with `/goal` is sent as it is.
 */
export function goalPrompt(text: string): string {
  const trimmed = text.trim();
  return /^\/goal(\s|$)/.test(trimmed) ? trimmed : `/goal ${trimmed}`;
}

/**
 * Whether a client's harness takes `/goal`: the commands it listed say so,
 * and before it has listed any, Claude Code is taken to.
 */
export function takesGoal(client: Client, info: HarnessInfo | undefined): boolean {
  const commands = info?.commands;
  if (commands?.length) return commands.some((c) => c.name === 'goal' || c.aliases?.includes('goal'));
  return client.kind === 'claude';
}

/** The clients a one-shot session in the project can run on. */
export function oneShotClients(app: AppState | null | undefined, projectId: string, infos: Record<string, HarnessInfo>): Client[] {
  return clientsFor(app, projectId).filter((c) => takesGoal(c, infos[c.id]));
}

/**
 * The models to offer for a client: what its harness listed, else what other
 * clients of the same harness did. The harness's "default" entry is left out;
 * not picking a model already means the user's default, then the harness's.
 */
export function modelsFor(app: AppState | null | undefined, client: Client | undefined, infos: Record<string, HarnessInfo>): ModelInfo[] {
  if (!app || !client) return [];
  const own = infos[client.id]?.models;
  const from = own?.length ? [client] : app.clients.filter((c) => c.kind === client.kind);
  const seen = new Map<string, ModelInfo>();
  for (const c of from) for (const m of infos[c.id]?.models ?? []) if (m.value !== 'default' && !seen.has(m.value)) seen.set(m.value, m);
  return [...seen.values()];
}
