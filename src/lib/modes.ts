import type { HarnessInfo, ModelInfo, Session } from '../types';

export interface Choice {
  value: string;
  label: string;
  hint?: string;
}

/** Permission modes each harness understands, first one being its default. */
export const MODES: Record<string, Choice[]> = {
  claude: [
    { value: 'default', label: 'Ask', hint: 'Ask before edits and commands' },
    { value: 'acceptEdits', label: 'Accept edits', hint: 'Edit files without asking' },
    { value: 'plan', label: 'Plan', hint: 'Research and plan, change nothing' },
    { value: 'auto', label: 'Auto', hint: 'Let the harness judge what is safe' },
  ],
  codex: [
    { value: 'on-request', label: 'Auto', hint: 'Work in the sandbox, ask to leave it' },
    { value: 'untrusted', label: 'Ask', hint: 'Ask before anything that is not read-only' },
    { value: 'never', label: 'Never ask', hint: 'Stay in the sandbox, never prompt' },
    { value: 'read-only', label: 'Read only', hint: 'Look, but change nothing' },
  ],
};

export const KIND_NAMES: Record<string, string> = { claude: 'Claude Code', codex: 'Codex' };

/** Effort levels a harness offers, for when its model list is not known yet. */
const EFFORTS: Record<string, string[]> = {
  claude: ['low', 'medium', 'high', 'xhigh', 'max'],
  codex: ['low', 'medium', 'high', 'xhigh'],
};

const EFFORT_LABELS: Record<string, string> = {
  none: 'None',
  minimal: 'Minimal',
  low: 'Low',
  medium: 'Medium',
  high: 'High',
  xhigh: 'Extra high',
  max: 'Max',
  ultra: 'Ultra',
};

export function effortLabel(effort: string): string {
  return EFFORT_LABELS[effort] ?? effort;
}

/** Effort levels of one model, or of all of a harness's `models` taken together. */
export function effortChoices(kind: string, model?: ModelInfo, models: ModelInfo[] = []): Choice[] {
  const listed = model ? (model.supportedEffortLevels ?? []) : [...new Set(models.flatMap((m) => m.supportedEffortLevels ?? []))];
  const levels = listed.length ? listed : (EFFORTS[kind] ?? EFFORTS.claude);
  return levels.map((value) => ({ value, label: effortLabel(value) }));
}

export function modelLabel(model: ModelInfo): string {
  return model.displayName ?? model.value;
}

/**
 * The entry of the harness's model list a session is running. The harness
 * reports a resolved id; this finds it under the name the user would pick.
 */
export function findModel(info: HarnessInfo | undefined, session: Session, live?: string): ModelInfo | undefined {
  const all = info?.models ?? [];
  const model = session.model ?? live;
  return (
    all.find((m) => m.value === session.model) ??
    all.find((m) => m.value !== 'default' && m.resolvedModel === model) ??
    all.find((m) => m.value === model) ??
    (model ? undefined : all.find((m) => m.value === 'default'))
  );
}
