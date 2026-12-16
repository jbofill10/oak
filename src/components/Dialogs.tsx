import { useEffect, useState } from 'react';
import { Telescope, Zap } from 'lucide-react';
import { api } from '../api';
import { useStore } from '../store';
import type { RepoInfo } from '../types';
import { relPath } from '../lib/format';
import { clientsFor, defaultClientFor, hostOf } from '../lib/hosts';
import { freeWorktrees } from '../lib/tabs';
import { modelLabel } from '../lib/modes';
import { modelsFor, oneShotClients } from '../lib/oneshot';
import { KeysDialog } from './KeyBar';
import { McpDialog } from './Mcp';
import { AddProject } from './AddProject';
import { SearchBox } from './Search';
import { SettingsDialog } from './Settings';
import { EnterMark, Modal } from './ui';

/**
 * Where a session in a git project works: a new worktree on a branch of its
 * own, one that is already there, or, as a discovery session, the repository
 * directory itself.
 */
type Where = 'worktree' | 'existing' | 'discovery';

function NewSession({ projectId, discovery }: { projectId: string; discovery?: boolean }) {
  const app = useStore((s) => s.app);
  const close = () => useStore.getState().setDialog(null);
  const createSession = useStore((s) => s.createSession);
  const project = app?.projects.find((p) => p.id === projectId);
  // A session runs on its project's machine, so on a client installed there.
  const clients = clientsFor(app, projectId);
  const host = hostOf(app, project);
  const [clientId, setClientId] = useState(() => defaultClientFor(app, projectId));
  const [where, setWhere] = useState<Where>(discovery ? 'discovery' : 'worktree');
  const [existing, setExisting] = useState('');
  const [title, setTitle] = useState('');
  // Home sessions work in the home directory, whatever git says of it, so
  // their form has nothing to ask the machine and can be sent at once.
  const home = !!project?.home;
  // undefined while loading, so the choice below is never sent before it applies.
  const [repo, setRepo] = useState<RepoInfo | null | undefined>(home ? null : undefined);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (home) return;
    api.repoInfo(projectId).then((r) => {
      setRepo(r);
      setExisting(freeWorktrees(r, useStore.getState().app?.sessions ?? [])[0]?.path ?? '');
    }, () => setRepo(null));
  }, [projectId, home]);

  if (!project) return null;
  const git = !!repo?.is_git;
  const others = freeWorktrees(repo, app?.sessions ?? []);
  const valid = !!clientId && repo !== undefined && (where !== 'existing' || !!existing);

  const create = async () => {
    if (!valid || busy) return;
    setBusy(true);
    const session = await createSession({
      project_id: projectId,
      client_id: clientId,
      title: title.trim() || undefined,
      // Without one named here the session gets a new worktree: the model picks
      // its branch, and what it branches off, from the first message.
      existing_worktree: git && where === 'existing' ? existing : undefined,
      discovery: git && where === 'discovery' ? true : undefined,
    });
    setBusy(false);
    if (session) close();
  };

  return (
    <Modal title={`New session in ${project.name}${host ? ` on ${host.name}` : ''}`} onClose={close} onEnter={() => void create()}>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void create();
        }}
      >
        {host && clients.length === 0 && (
          <div className="field-hint">
            Oak found no harness on {host.name}. Install Claude Code there, then check the host again in Settings.
          </div>
        )}
        {clients.length > 1 && (
          <div className="field">
            <label>Client</label>
            <div className="choices">
              {clients.map((c) => (
                <button
                  type="button"
                  key={c.id}
                  className={`choice ${c.id === clientId ? 'on' : ''}`}
                  onClick={() => setClientId(c.id)}
                >
                  {c.name}
                </button>
              ))}
            </div>
          </div>
        )}
        {git && repo && (
          <div className="field">
            <label>Where</label>
            <div className="choices">
              <button type="button" className={`choice ${where === 'worktree' ? 'on' : ''}`} onClick={() => setWhere('worktree')}>
                New work branch
              </button>
              {/* Offered once the repository has a worktree no session is using. */}
              {others.length > 0 && (
                <button type="button" className={`choice ${where === 'existing' ? 'on' : ''}`} onClick={() => setWhere('existing')}>
                  Existing worktree
                </button>
              )}
              <button type="button" className={`choice ${where === 'discovery' ? 'on' : ''}`} onClick={() => setWhere('discovery')}>
                <Telescope size={12} /> Discovery
              </button>
            </div>
            {where === 'worktree' && (
              <div className="field-hint">
                Its own checkout on a new branch, so the repo directory is left alone. Your first message names the
                branch and decides what it starts from{repo.default_branch ? `, normally ${repo.default_branch}` : ''}.
                More agents on the same work are tabs of the session.
              </div>
            )}
            {where === 'discovery' && (
              <div className="field-hint">
                Works in {relPath(project.path, undefined, app?.home)} itself, on {repo.branch ?? 'the current branch'}, with
                no worktree: for looking around, research and plans. What it changes is changed in the repo directory.
              </div>
            )}
            {where === 'existing' && (
              <select className="input" value={existing} onChange={(e) => setExisting(e.target.value)}>
                {others.map((w) => (
                  <option key={w.path} value={w.path}>
                    {w.branch ?? 'detached'} · {relPath(w.path, undefined, app?.home)}
                  </option>
                ))}
              </select>
            )}
          </div>
        )}
        <div className="field">
          <label>Title</label>
          <input
            className="input"
            placeholder="Optional. Named from your first message otherwise."
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            spellCheck={false}
          />
        </div>
        <div className="modal-actions">
          <button type="button" className="btn" onClick={close}>
            Cancel
          </button>
          <button type="submit" className="btn primary" disabled={!valid || busy}>
            {busy ? 'Creating…' : 'Create'}
            <EnterMark />
          </button>
        </div>
      </form>
    </Modal>
  );
}

/**
 * One form for work that should just start: the model and what to build.
 * The session gets a worktree of its own and the description goes to the
 * harness as a `/goal`, so it keeps at it without being asked again.
 */
function OneShot({ projectId }: { projectId: string }) {
  const app = useStore((s) => s.app);
  const infos = useStore((s) => s.infos);
  const sendKey = useStore((s) => s.sendKey);
  const oneShot = useStore((s) => s.oneShot);
  const close = () => useStore.getState().setDialog(null);
  const project = app?.projects.find((p) => p.id === projectId);
  const host = hostOf(app, project);
  const clients = oneShotClients(app, projectId, infos);
  const [clientId, setClientId] = useState(() => {
    const preferred = defaultClientFor(app, projectId);
    return clients.some((c) => c.id === preferred) ? preferred : (clients[0]?.id ?? '');
  });
  const client = clients.find((c) => c.id === clientId);
  const models = modelsFor(app, client, infos);
  // What a new session starts on anyway, so picking nothing changes nothing.
  const preset = client ? (app?.settings.defaults[client.kind]?.model ?? '') : '';
  const [model, setModel] = useState(preset);
  // Moving to a client of another harness starts from that harness's default.
  useEffect(() => setModel(preset), [client?.kind]);
  const [prompt, setPrompt] = useState('');
  const [busy, setBusy] = useState(false);

  if (!project) return null;
  const valid = !!client && !!prompt.trim();

  const fire = async () => {
    if (!valid || busy) return;
    setBusy(true);
    const session = await oneShot({ projectId, clientId, model: model || undefined, prompt });
    setBusy(false);
    if (session) close();
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    // As in the composer: with "mod-enter" a plain Enter is a new line.
    const sends = sendKey === 'mod-enter' ? e.ctrlKey || e.metaKey : !e.shiftKey;
    if (e.key === 'Enter' && sends && !e.nativeEvent.isComposing) {
      e.preventDefault();
      void fire();
    }
  };

  // A saved default the harness no longer lists is still offered as it is.
  const listed = !model || models.some((m) => m.value === model);

  return (
    <Modal title={`One-shot in ${project.name}${host ? ` on ${host.name}` : ''}`} onClose={close} onEnter={() => void fire()} width={540}>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void fire();
        }}
      >
        {clients.length === 0 && (
          <div className="field-hint">
            {host ? `No client on ${host.name}` : 'No client here'} takes /goal. One-shot sessions need Claude Code.
          </div>
        )}
        {clients.length > 1 && (
          <div className="field">
            <label>Client</label>
            <div className="choices">
              {clients.map((c) => (
                <button
                  type="button"
                  key={c.id}
                  className={`choice ${c.id === clientId ? 'on' : ''}`}
                  onClick={() => setClientId(c.id)}
                >
                  {c.name}
                </button>
              ))}
            </div>
          </div>
        )}
        {client && (
          <div className="field">
            <label>Model</label>
            <select className="input" aria-label="Model" value={model} onChange={(e) => setModel(e.target.value)}>
              {!preset && <option value="">Harness default</option>}
              {!listed && <option value={model}>{model}</option>}
              {models.map((m) => (
                <option key={m.value} value={m.value}>
                  {modelLabel(m)}
                </option>
              ))}
            </select>
          </div>
        )}
        <div className="field">
          <label>What to build</label>
          <textarea
            className="input"
            rows={6}
            placeholder="Describe the feature. It runs as a /goal on a new worktree, whose branch is named from it."
            value={prompt}
            onChange={(e) => setPrompt(e.target.value)}
            onKeyDown={onKeyDown}
            spellCheck={false}
            autoFocus
          />
          <div className="field-hint">
            {sendKey === 'mod-enter' ? 'Ctrl+Enter' : 'Enter'} starts it. The agent works until the goal is met; the session's
            permission mode is your default for {client ? client.name : 'the client'}.
          </div>
        </div>
        <div className="modal-actions">
          <button type="button" className="btn" onClick={close}>
            Cancel
          </button>
          <button type="submit" className="btn primary" disabled={!valid || busy}>
            <Zap size={13} />
            {busy ? 'Starting…' : 'Start'}
            <EnterMark />
          </button>
        </div>
      </form>
    </Modal>
  );
}

export function Dialogs() {
  const dialog = useStore((s) => s.dialog);
  const setDialog = useStore((s) => s.setDialog);
  if (!dialog) return null;
  if (dialog.type === 'new-session') return <NewSession projectId={dialog.projectId} discovery={dialog.discovery} />;
  if (dialog.type === 'oneshot') return <OneShot projectId={dialog.projectId} />;
  if (dialog.type === 'settings') return <SettingsDialog start={dialog.tab} />;
  if (dialog.type === 'add-project') return <AddProject hostId={dialog.hostId} />;
  if (dialog.type === 'search') return <SearchBox commands={dialog.commands} />;
  if (dialog.type === 'keys') return <KeysDialog />;
  if (dialog.type === 'mcp') return <McpDialog sessionId={dialog.sessionId} />;
  return (
    <Modal title={dialog.title} onClose={() => setDialog(null)} width={400}>
      <p className="modal-text">{dialog.body}</p>
      <div className="modal-actions">
        <button type="button" className="btn" onClick={() => setDialog(null)}>
          Cancel
        </button>
        <button
          type="button"
          className={`btn ${dialog.danger ? 'danger' : 'primary'}`}
          autoFocus
          onClick={() => {
            setDialog(null);
            void dialog.onConfirm();
          }}
        >
          {dialog.action}
        </button>
      </div>
    </Modal>
  );
}
