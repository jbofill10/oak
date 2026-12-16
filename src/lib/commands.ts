// The list of commands: what Oak can be told to do by name, for the search
// box to offer after a ">". It holds the keys that do something where the
// keyboard is, and what has no key at all, such as a setting, a project to
// start a session in, or the model of the session on screen.

import { api } from '../api';
import { bindCommands, type Command } from '../keys';
import { useStore } from '../store';
import { hostOf } from './hosts';
import { MODES, effortChoices, findModel, modelLabel } from './modes';
import { rootOf } from './tabs';

const SETTINGS = [
  ['sessions', 'Sessions'],
  ['clients', 'Clients'],
  ['hosts', 'Hosts'],
] as const;

/** Every command there is right now. The keys come first, those of the place the keyboard is in ahead of the rest. */
export function commands(): Command[] {
  const s = useStore.getState();
  const app = s.app;
  const out = bindCommands();
  const add = (where: string, name: string, run: () => void) => {
    if (!out.some((c) => c.name === name)) out.push({ name, where, caps: [], run });
  };

  // The conversation on screen, and the session it is a tab of.
  const sessions = app?.sessions ?? [];
  const tab = sessions.find((x) => x.id === s.activeId);
  const session = rootOf(sessions, s.activeId);
  if (tab && session) {
    const info = s.infos[tab.client_id];
    const kind = app?.clients.find((c) => c.id === tab.client_id)?.kind ?? 'claude';
    for (const m of info?.models ?? []) add('Session', `Model: ${modelLabel(m)}`, () => void api.setModel(tab.id, m.value).catch(s.fail));
    // A model the harness lists without effort support has nothing to pick.
    const model = findModel(info, tab, tab.model ?? s.views[tab.id]?.meta.model ?? undefined);
    if (info?.models?.length && (!model || model.supportsEffort)) {
      for (const e of effortChoices(kind, model)) add('Session', `Effort: ${e.label}`, () => void api.setEffort(tab.id, e.value).catch(s.fail));
    }
    for (const m of MODES[kind] ?? MODES.claude) {
      add('Session', `Permission mode: ${m.label}`, () => void api.setPermissionMode(tab.id, m.value).catch(s.fail));
    }
    if (kind === 'claude') add('Session', 'MCP servers', () => s.setDialog({ type: 'mcp', sessionId: tab.id }));
    add('Session', 'Delete this session', () => void s.deleteSession(session));
  }

  for (const p of app?.projects ?? []) {
    const host = hostOf(app, p);
    const name = host ? `${p.name} on ${host.name}` : p.name;
    add('Projects', `New session in ${name}`, () => s.newSession(p.id));
    // Where there are worktrees to give; elsewhere every session works in place.
    if (p.is_git && !p.home) {
      add('Projects', `New discovery session in ${name}`, () => s.newDiscovery(p.id));
      add('Projects', `One-shot in ${name}`, () => s.newOneShot(p.id));
    }
  }

  add('Oak', 'Settings', () => s.setDialog({ type: 'settings' }));
  for (const [id, label] of SETTINGS) add('Oak', `Settings: ${label}`, () => s.setDialog({ type: 'settings', tab: id }));
  add('Oak', 'Add a project', () => s.setDialog({ type: 'add-project' }));
  for (const theme of ['system', 'light', 'dark'] as const) add('Oak', `Appearance: ${theme}`, () => s.setPrefs({ theme }));
  return out;
}
