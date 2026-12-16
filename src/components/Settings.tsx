import { useEffect, useState } from 'react';
import { Plus, RefreshCw, Star, Trash2, X } from 'lucide-react';
import { api } from '../api';
import { useStore } from '../store';
import type { Client, Defaults, HarnessInfo, Host, ModelInfo } from '../types';
import { HERE, clientsOn, machineDefault } from '../lib/hosts';
import { relPath } from '../lib/format';
import { planName, usageLine } from '../lib/usage';
import { KIND_NAMES, MODES, effortChoices, effortLabel, modelLabel, type Choice } from '../lib/modes';
import { IconButton, Keys, Modal } from './ui';

const BLANK: Client = { id: '', name: '', kind: 'claude', command: 'claude', args: [], env: {} };

function envText(env: Record<string, string>): string {
  return Object.entries(env)
    .map(([k, v]) => `${k}=${v}`)
    .join('\n');
}

function parseEnv(text: string): Record<string, string> {
  const env: Record<string, string> = {};
  for (const line of text.split('\n')) {
    const i = line.indexOf('=');
    if (i > 0) env[line.slice(0, i).trim()] = line.slice(i + 1).trim();
  }
  return env;
}

function ClientForm({ client, onDone }: { client: Client; onDone: () => void }) {
  const fail = useStore((s) => s.fail);
  const hosts = useStore((s) => s.app?.hosts ?? []);
  const [name, setName] = useState(client.name);
  const [command, setCommand] = useState(client.command);
  const [args, setArgs] = useState(client.args.join(' '));
  const [env, setEnv] = useState(envText(client.env));
  const [hostId, setHostId] = useState(client.host_id ?? '');
  const save = () =>
    api
      .saveClient({ ...client, name, command, args: args.split(/\s+/).filter(Boolean), env: parseEnv(env), host_id: hostId || null })
      .then(onDone, fail);
  return (
    <div className="client-form">
      {/* Where the harness is installed. One already in use stays where its sessions run. */}
      {hosts.length > 0 && !client.id && (
        <select className="input" aria-label="Installed on" value={hostId} onChange={(e) => setHostId(e.target.value)}>
          <option value="">On {HERE}</option>
          {hosts.map((h) => (
            <option key={h.id} value={h.id}>
              On {h.name}
            </option>
          ))}
        </select>
      )}
      <div className="row">
        <input className="input" placeholder="Name" value={name} onChange={(e) => setName(e.target.value)} autoFocus />
        <input className="input mono" placeholder="Command" value={command} onChange={(e) => setCommand(e.target.value)} />
      </div>
      <input
        className="input mono"
        placeholder="Extra arguments (optional)"
        value={args}
        onChange={(e) => setArgs(e.target.value)}
      />
      <textarea
        className="input mono"
        rows={2}
        placeholder={'Environment, one per line\nCLAUDE_CONFIG_DIR=/home/me/.claude-work'}
        value={env}
        onChange={(e) => setEnv(e.target.value)}
        spellCheck={false}
      />
      <div className="modal-actions">
        <button type="button" className="btn" onClick={onDone}>
          Cancel
        </button>
        <button type="button" className="btn primary" disabled={!name.trim() || !command.trim()} onClick={save}>
          Save
        </button>
      </div>
    </div>
  );
}

function Clients() {
  const app = useStore((s) => s.app);
  const infos = useStore((s) => s.infos);
  const usages = useStore((s) => s.usages);
  const fail = useStore((s) => s.fail);
  const [editing, setEditing] = useState<Client | null>(null);
  const [found, setFound] = useState<Client[]>([]);
  useEffect(() => {
    api.discover().then(setFound, () => setFound([]));
  }, [app?.clients.length]);

  return (
    <>
      <p className="modal-text">
        A client is a harness Oak can start, with its own account and settings. Add one per Claude Code config
        directory to keep work and personal sessions apart. New sessions start on the starred client of their
        machine unless you pick another.
      </p>
      <div className="clients">
        {(app?.clients ?? []).map((c) => {
          const account = infos[c.id]?.account;
          const usage = usages[c.id];
          const limits = usageLine(usage);
          const used = app?.sessions.some((s) => s.client_id === c.id);
          // Each machine has its own default, which only matters where there is a choice.
          const hostId = c.host_id ?? null;
          const choice = clientsOn(app, hostId).length > 1;
          const isDefault = machineDefault(app, hostId)?.id === c.id;
          const host = hostId ? app?.hosts.find((h) => h.id === hostId) : undefined;
          const machine = host ? host.name : HERE;
          return editing?.id === c.id ? (
            <ClientForm key={c.id} client={c} onDone={() => setEditing(null)} />
          ) : (
            <div className="client" key={c.id} onClick={() => setEditing(c)}>
              <div className="client-main">
                <div className="client-name">
                  {c.name}
                  {choice && isDefault && <span className="badge">default</span>}
                </div>
                <div className="client-detail mono">
                  {[...Object.entries(c.env).map(([k, v]) => `${k}=${relPath(v, undefined, app?.home)}`), c.command, ...c.args].join(' ')}
                </div>
                {account?.email && (
                  <div className="client-detail">
                    {account.email}
                    {account.subscriptionType ? ` · ${account.subscriptionType}` : ''}
                  </div>
                )}
                {limits && (
                  <div className="client-detail" title="How much of the plan's limits this account has used, and what it has been billed for use this month">
                    {/* The account line names the plan when the harness tells who is signed in. */}
                    {usage?.plan && !account?.subscriptionType ? `${planName(usage.plan)} · ` : ''}
                    {limits}
                  </div>
                )}
              </div>
              {choice && (
                <IconButton
                  title={isDefault ? `New sessions on ${machine} start here` : `Make default on ${machine}`}
                  active={isDefault}
                  onClick={(e) => {
                    e.stopPropagation();
                    if (!isDefault) api.setDefaultClient(c.id).catch(fail);
                  }}
                >
                  <Star size={13} fill={isDefault ? 'currentColor' : 'none'} />
                </IconButton>
              )}
              <IconButton
                title={used ? 'In use by sessions' : 'Remove client'}
                disabled={used}
                onClick={(e) => {
                  e.stopPropagation();
                  api.deleteClient(c.id).catch(fail);
                }}
              >
                <Trash2 size={13} />
              </IconButton>
            </div>
          );
        })}
        {editing && !editing.id && <ClientForm client={editing} onDone={() => setEditing(null)} />}
      </div>
      <div className="found">
        {found.map((c) => (
          <button type="button" className="btn" key={c.id} onClick={() => api.saveClient({ ...c, id: '' }).catch(fail)}>
            <Plus size={12} /> {c.name}
          </button>
        ))}
        <button type="button" className="btn" onClick={() => setEditing(BLANK)} disabled={!!editing}>
          <Plus size={12} /> Add client
        </button>
      </div>
    </>
  );
}

// ---- hosts ------------------------------------------------------------------

function HostForm({ host, onDone }: { host: Partial<Host>; onDone: () => void }) {
  const fail = useStore((s) => s.fail);
  const [name, setName] = useState(host.name ?? '');
  const [destination, setDestination] = useState(host.destination ?? '');
  const [busy, setBusy] = useState(false);
  const save = () => {
    setBusy(true);
    api.saveHost({ id: host.id, name, destination }).then(onDone, (e) => {
      setBusy(false);
      fail(e);
    });
  };
  return (
    <form
      className="client-form"
      onSubmit={(e) => {
        e.preventDefault();
        if (destination.trim() && !busy) save();
      }}
    >
      <div className="row">
        <input className="input" placeholder="Name, such as server" value={name} onChange={(e) => setName(e.target.value)} autoFocus />
        <input
          className="input mono"
          placeholder="me@server"
          value={destination}
          onChange={(e) => setDestination(e.target.value)}
          spellCheck={false}
        />
      </div>
      <div className="field-hint">
        What you would type after ssh: user@host, a name from ~/.ssh/config, or ssh://user@host:port.
      </div>
      <div className="modal-actions">
        <button type="button" className="btn" onClick={onDone} disabled={busy}>
          Cancel
        </button>
        <button type="submit" className="btn primary" disabled={!destination.trim() || busy}>
          {busy ? 'Connecting…' : host.id ? 'Save and check' : 'Connect and add'}
        </button>
      </div>
    </form>
  );
}

/**
 * Where a host's sessions are kept, in its row. Every host gets a daemon of
 * its own, which Oak installs there by itself: its sessions then carry on
 * while this computer is off. Until it has one, or where it cannot run one,
 * they run from this computer.
 */
function HostDaemonLine({ host }: { host: Host }) {
  const daemon = useStore((s) => s.daemon);
  const fail = useStore((s) => s.fail);
  const [asked, setAsked] = useState(false);
  const step = daemon?.busy?.host === host.id ? daemon.busy.step : null;
  const run = (e: React.MouseEvent, what: Promise<void>) => {
    e.stopPropagation();
    setAsked(true);
    what.catch(fail).finally(() => setAsked(false));
  };
  if (step) return <div className="client-detail host-daemon">{step}…</div>;
  if (!host.daemon) {
    const why = daemon?.failed[host.id];
    return (
      <div className="client-detail host-daemon">
        <span>
          {host.ceding
            ? 'Its sessions are being handed to its own daemon, and take no changes until that is done.'
            : 'Its sessions run from this computer, which has to be on with Oak open for them to be looked after.'}
          {why
            ? ` It has no daemon of its own yet: ${why}.`
            : daemon?.automatic
              ? ' Oak is giving it a daemon of its own.'
              : ' With a daemon of its own they carry on without it.'}
        </span>
        <button type="button" className="btn" disabled={asked || !!daemon?.busy} onClick={(e) => run(e, api.daemonAdopt(host.id))}>
          {asked ? 'Setting it up…' : daemon?.automatic ? 'Try now' : 'Give it its own daemon'}
        </button>
      </div>
    );
  }
  const link = daemon?.hosts[host.id];
  const old = link?.outdated || link?.stale;
  return (
    <div className="client-detail host-daemon">
      <span>
        Keeps its own sessions: they carry on while this computer is off or Oak is closed.
        {link && !link.connected && !link.outdated && (link.error ? ` Out of reach now: ${link.error}.` : ' Connecting…')}
        {link?.outdated && ' Its daemon runs another version of Oak, which this app cannot talk to.'}
        {link?.stale && !link.outdated && " Its daemon runs another build than this app's."}
      </span>
      {old && (
        <button
          type="button"
          className="btn"
          disabled={asked || !!daemon?.busy || !daemon?.installable}
          onClick={(e) => run(e, api.daemonUpdate(host.id))}
        >
          {asked ? 'Updating…' : 'Update its daemon'}
        </button>
      )}
    </div>
  );
}

function Hosts() {
  const app = useStore((s) => s.app);
  const fail = useStore((s) => s.fail);
  const confirm = useStore((s) => s.setDialog);
  const [editing, setEditing] = useState<Partial<Host> | null>(null);
  const [checking, setChecking] = useState<string | null>(null);
  const hosts = app?.hosts ?? [];
  const check = (host: Host) => {
    setChecking(host.id);
    api
      .saveHost(host)
      .catch(fail)
      .finally(() => setChecking(null));
  };
  // A host that keeps its own sessions is only forgotten here: they stay on it, with its daemon.
  const forget = (host: Host) =>
    confirm({
      type: 'confirm',
      title: `Remove ${host.name}?`,
      body: `${host.name} keeps its own sessions, and goes on keeping them: they are no longer shown here until you add the host again.`,
      action: 'Remove host',
      onConfirm: () => api.removeHost(host.id).catch(fail),
    });
  return (
    <>
      <p className="modal-text">
        A host is another machine you reach with ssh, such as a server. Add a project there and its sessions run on
        it: the harness, git and the session's worktree are on the host, and the conversation, diffs and brain show
        here as for any session. Each host keeps its own sessions, with an Oak daemon that Oak installs there, so they
        carry on while this computer is off or Oak is closed; another computer that adds the host shows the same
        sessions. Oak signs in the way ssh does in a terminal, with your keys, agent and ~/.ssh/config, and never asks
        for a password.
      </p>
      <div className="clients">
        {hosts.map((h) => {
          const clients = (app?.clients ?? []).filter((c) => c.host_id === h.id);
          // Its Home goes with it; other projects have to be removed first, unless the host keeps them itself.
          const projects = (app?.projects ?? []).filter((p) => p.host_id === h.id && !p.home).length;
          const held = projects > 0 && !h.daemon;
          return editing?.id === h.id ? (
            <HostForm key={h.id} host={h} onDone={() => setEditing(null)} />
          ) : (
            <div className="client" key={h.id} onClick={() => setEditing(h)}>
              <div className="client-main">
                <div className="client-name">{h.name}</div>
                <div className="client-detail mono">
                  {h.destination}
                  {h.home ? ` · ${h.home}` : ''}
                </div>
                <div className="client-detail">
                  {clients.length ? clients.map((c) => c.name).join(', ') : 'No harness found there'}
                  {projects ? ` · ${projects} ${projects === 1 ? 'project' : 'projects'}` : ''}
                </div>
                <HostDaemonLine host={h} />
              </div>
              <IconButton
                title="Connect again and look for harnesses installed since"
                disabled={checking === h.id}
                onClick={(e) => {
                  e.stopPropagation();
                  check(h);
                }}
              >
                <RefreshCw size={13} className={checking === h.id ? 'is-spinning' : ''} />
              </IconButton>
              <IconButton
                title={held ? 'Remove its projects first' : 'Remove host'}
                disabled={held}
                onClick={(e) => {
                  e.stopPropagation();
                  if (h.daemon) forget(h);
                  else api.removeHost(h.id).catch(fail);
                }}
              >
                <Trash2 size={13} />
              </IconButton>
            </div>
          );
        })}
        {editing && !editing.id && <HostForm host={editing} onDone={() => setEditing(null)} />}
      </div>
      <div className="found">
        <button type="button" className="btn" onClick={() => setEditing({})} disabled={!!editing}>
          <Plus size={12} /> Add host
        </button>
      </div>
    </>
  );
}

// ---- defaults ---------------------------------------------------------------

const NO_DEFAULTS: Defaults = { model: null, permission_mode: null, effort: null, model_effort: {} };

/**
 * Every model the clients of one harness kind have reported. The harness's
 * "default" entry is left out: leaving a setting unset already means that,
 * and it is an alias for a model that is listed under its own name.
 */
function modelsOf(kind: string, clients: Client[], infos: Record<string, HarnessInfo>): ModelInfo[] {
  const seen = new Map<string, ModelInfo>();
  for (const c of clients) {
    if (c.kind !== kind) continue;
    for (const m of infos[c.id]?.models ?? []) if (m.value !== 'default' && !seen.has(m.value)) seen.set(m.value, m);
  }
  return [...seen.values()];
}

/** A dropdown whose first entry means "leave it to the harness". */
function Select(props: {
  value: string | null;
  options: Choice[];
  onChange: (value: string | null) => void;
  unset?: string;
  label: string;
}) {
  const value = props.value ?? '';
  // A saved value the harness no longer lists is kept, not silently dropped.
  const known = !value || props.options.some((o) => o.value === value);
  return (
    <select
      className="input"
      aria-label={props.label}
      value={value}
      onChange={(e) => props.onChange(e.target.value || null)}
    >
      {props.unset && <option value="">{props.unset}</option>}
      {!known && <option value={value}>{value}</option>}
      {props.options.map((o) => (
        <option key={o.value} value={o.value}>
          {o.label}
        </option>
      ))}
    </select>
  );
}

function KindDefaults({ kind }: { kind: string }) {
  const app = useStore((s) => s.app);
  const infos = useStore((s) => s.infos);
  const saveSettings = useStore((s) => s.saveSettings);
  if (!app) return null;
  const defaults = { ...NO_DEFAULTS, ...app.settings.defaults[kind] };
  const save = (patch: Partial<Defaults>) =>
    saveSettings({ defaults: { ...app.settings.defaults, [kind]: { ...defaults, ...patch } } });

  const models = modelsOf(kind, app.clients, infos);
  const modelChoices = models.map((m) => ({ value: m.value, label: modelLabel(m) }));
  // In the harness's own order, so a row stays put when another is added.
  const order = (model: string) => {
    const i = models.findIndex((m) => m.value === model);
    return i < 0 ? models.length : i;
  };
  const perModel = Object.entries(defaults.model_effort).sort(([a], [b]) => order(a) - order(b) || a.localeCompare(b));
  const unused = models.filter((m) => m.supportsEffort && !(m.value in defaults.model_effort));
  const setPerModel = (model: string, effort: string | null, was?: string) => {
    const next = { ...defaults.model_effort };
    if (was !== undefined) delete next[was];
    if (effort) next[model] = effort;
    save({ model_effort: next });
  };
  /** A sensible starting effort for a newly added model row. */
  const startEffort = (model: ModelInfo) => {
    const levels = effortChoices(kind, model).map((c) => c.value);
    return defaults.effort && levels.includes(defaults.effort) ? defaults.effort : levels.includes('high') ? 'high' : levels[0];
  };

  return (
    <div className="group">
      <div className="group-title">{KIND_NAMES[kind] ?? kind}</div>
      <label className="setting">
        <span>Model</span>
        <Select
          label={`${kind} model`}
          value={defaults.model}
          options={modelChoices}
          unset="Harness default"
          onChange={(model) => save({ model })}
        />
      </label>
      <label className="setting">
        <span>Mode</span>
        <Select
          label={`${kind} mode`}
          value={defaults.permission_mode}
          options={MODES[kind] ?? []}
          unset="Harness default"
          onChange={(permission_mode) => save({ permission_mode })}
        />
      </label>
      <label className="setting">
        <span>Effort</span>
        <Select
          label={`${kind} effort`}
          value={defaults.effort}
          options={effortChoices(kind, undefined, models)}
          unset="Harness default"
          onChange={(effort) => save({ effort })}
        />
      </label>
      <div className="setting top">
        <span>Effort per model</span>
        <div className="per-model">
          {perModel.map(([model, effort]) => {
            const info = models.find((m) => m.value === model);
            const levels = effortChoices(kind, info);
            return (
              <div className="row" key={model}>
                <Select
                  label={`${kind} model with its own effort`}
                  value={model}
                  options={modelChoices.filter((m) => m.value === model || !(m.value in defaults.model_effort))}
                  onChange={(next) => next && setPerModel(next, effort, model)}
                />
                <Select
                  label={`${kind} effort on ${model}`}
                  value={effort}
                  options={levels.some((l) => l.value === effort) ? levels : [...levels, { value: effort, label: effortLabel(effort) }]}
                  onChange={(next) => setPerModel(model, next)}
                />
                <IconButton title="Remove" onClick={() => setPerModel(model, null)}>
                  <X size={13} />
                </IconButton>
              </div>
            );
          })}
          {unused.length > 0 ? (
            <button
              type="button"
              className="btn"
              onClick={() => setPerModel(unused[0].value, startEffort(unused[0]))}
            >
              <Plus size={12} /> Add model
            </button>
          ) : (
            models.length === 0 && (
              <span className="field-hint">Start a session with this harness once to load its models.</span>
            )
          )}
        </div>
      </div>
    </div>
  );
}

function Sessions() {
  const app = useStore((s) => s.app);
  const saveSettings = useStore((s) => s.saveSettings);
  const [prefix, setPrefix] = useState(app?.settings.branch_prefix ?? '');
  if (!app) return null;
  const settings = app.settings;
  const kinds = [...new Set(app.clients.map((c) => c.kind))];
  return (
    <>
      <div className="field">
        <label>Branch prefix</label>
        <input
          className="input mono"
          placeholder="none"
          value={prefix}
          spellCheck={false}
          onChange={(e) => setPrefix(e.target.value)}
          onBlur={() =>
            // The backend tidies the prefix; show what it kept.
            api.saveSettings({ ...settings, branch_prefix: prefix }).then(
              (saved) => setPrefix(saved.branch_prefix),
              useStore.getState().fail,
            )
          }
        />
        <div className="field-hint">
          A session in a git project works on a new branch in a worktree of its own; the model names the branch from
          your first message and picks what it branches off. The prefix goes in front of that name, for example me/. A
          discovery session gets no branch: it works in the repo directory itself.
        </div>
      </div>
      <div className="field">
        <label>Archive a session after</label>
        <div className="choices">
          {[...new Set([2, 5, 14, 30, settings.archive_after_days])]
            .filter((days) => days > 0)
            .sort((a, b) => a - b)
            .map((days) => (
              <button
                type="button"
                key={days}
                className={`choice ${settings.archive_after_days === days ? 'on' : ''}`}
                onClick={() => saveSettings({ archive_after_days: days })}
              >
                {days} days
              </button>
            ))}
          <button
            type="button"
            className={`choice ${settings.archive_after_days === 0 ? 'on' : ''}`}
            onClick={() => saveSettings({ archive_after_days: 0 })}
          >
            Never
          </button>
        </div>
        <div className="field-hint">
          Counted from its last turn. An archived session leaves the sidebar for the list behind the archive button at
          its top, and keeps its conversation, artifacts and worktree; a message brings it back. Only deleting a
          session removes them.
        </div>
      </div>
      <div className="field">
        <label>Defaults</label>
        <div className="field-hint">
          What a new session starts with. A model's own effort wins over the general one, and switching a session to
          that model switches its effort too.
        </div>
      </div>
      {kinds.map((kind) => (
        <KindDefaults key={kind} kind={kind} />
      ))}
    </>
  );
}

function General() {
  const theme = useStore((s) => s.theme);
  const sendKey = useStore((s) => s.sendKey);
  const setPrefs = useStore((s) => s.setPrefs);
  const autoTitle = useStore((s) => s.app?.settings.auto_title ?? true);
  const summaries = useStore((s) => !!s.app?.settings.summaries);
  const mouseless = useStore((s) => s.mouseless);
  const brain = useStore((s) => s.app?.settings.brain ?? true);
  const saveSettings = useStore((s) => s.saveSettings);
  return (
    <>
      <div className="field">
        <label>Appearance</label>
        <div className="choices">
          {(['system', 'light', 'dark'] as const).map((t) => (
            <button type="button" key={t} className={`choice ${theme === t ? 'on' : ''}`} onClick={() => setPrefs({ theme: t })}>
              {t[0].toUpperCase() + t.slice(1)}
            </button>
          ))}
        </div>
      </div>
      <div className="field">
        <label>Send with</label>
        <div className="choices">
          <button type="button" className={`choice ${sendKey === 'enter' ? 'on' : ''}`} onClick={() => setPrefs({ sendKey: 'enter' })}>
            Enter
          </button>
          <button
            type="button"
            className={`choice ${sendKey === 'mod-enter' ? 'on' : ''}`}
            onClick={() => setPrefs({ sendKey: 'mod-enter' })}
          >
            Ctrl+Enter
          </button>
        </div>
        <div className="field-hint">
          {sendKey === 'enter' ? 'Shift+Enter starts a new line.' : 'Enter starts a new line.'}
        </div>
      </div>
      <div className="field">
        <label>Session titles</label>
        <div className="choices">
          <button type="button" className={`choice ${autoTitle ? 'on' : ''}`} onClick={() => saveSettings({ auto_title: true })}>
            Written by the model
          </button>
          <button type="button" className={`choice ${autoTitle ? '' : 'on'}`} onClick={() => saveSettings({ auto_title: false })}>
            Start of the first message
          </button>
        </div>
        <div className="field-hint">
          {autoTitle
            ? 'A small, fast model reads your first message and titles the session. '
            : 'The session is titled with the first words you send. '}
          Click a title to rename the session.
        </div>
      </div>
      <div className="field">
        <label>Project brain</label>
        <div className="choices">
          <button type="button" className={`choice ${brain ? 'on' : ''}`} onClick={() => saveSettings({ brain: true })}>
            On
          </button>
          <button type="button" className={`choice ${brain ? '' : 'on'}`} onClick={() => saveSettings({ brain: false })}>
            Off
          </button>
        </div>
        <div className="field-hint">
          {brain
            ? 'Agents start with what the brain knows about the project, can search it and propose entries, and hear from it during a turn. '
            : 'Agents get no instructions about the brain and no tools for it. What it holds stays, and you can still read and review it. '}
          A running session switches before its next prompt.
        </div>
      </div>
      <div className="field">
        <label>Summaries (experimental)</label>
        <div className="choices">
          <button type="button" className={`choice ${summaries ? '' : 'on'}`} onClick={() => saveSettings({ summaries: false })}>
            Off
          </button>
          <button type="button" className={`choice ${summaries ? 'on' : ''}`} onClick={() => saveSettings({ summaries: true })}>
            Offer a summary
          </button>
        </div>
        <div className="field-hint">
          {summaries
            ? 'Each conversation gets a Summary view beside Chat and Trace (s). '
            : 'Adds a Summary view beside Chat and Trace. '}
          Your messages, the agent's questions and plans, and what matters stay word for word; a small, fast model sums up
          the work in between, as you scroll to it. While the agent works, the same model keeps a checklist of the turn's
          tasks and ticks them as they get done. The agent never sees either, so they cannot change how it works.
        </div>
      </div>
      <div className="field">
        <label>Without the mouse (experimental)</label>
        <div className="choices">
          <button type="button" className={`choice ${mouseless ? '' : 'on'}`} onClick={() => setPrefs({ mouseless: false })}>
            Off
          </button>
          <button type="button" className={`choice ${mouseless ? 'on' : ''}`} onClick={() => setPrefs({ mouseless: true })}>
            Hints and commands
          </button>
        </div>
        <div className="field-hint">
          Keys for what otherwise takes the mouse. <Keys caps={['f']} />, or <Keys caps={['Ctrl', 'F']} /> from a text field or a
          dialog, puts a label on every control on screen, and typing a label presses it. A crowded area, such as the
          sessions or the brain's graph, gets one label that goes into it. <Keys caps={[':']} />, or{' '}
          <Keys caps={['>']} /> in the search box, lists commands to run by name: the keys, and what has none, such as a
          setting or the model. <Keys caps={['Tab']} /> goes round a dialog's controls without leaving it.{' '}
          {mouseless
            ? 'In the changes panel, following the latest turn is on F while this is on.'
            : 'Off, none of these keys is there. On, following the latest turn in the changes panel moves from f to F.'}
        </div>
      </div>
    </>
  );
}

const TABS = [
  ['general', 'General'],
  ['sessions', 'Sessions'],
  ['clients', 'Clients'],
  ['hosts', 'Hosts'],
] as const;

export function SettingsDialog({ start }: { start?: (typeof TABS)[number][0] }) {
  const close = () => useStore.getState().setDialog(null);
  const [tab, setTab] = useState<(typeof TABS)[number][0]>(start ?? 'general');
  return (
    <Modal title="Settings" onClose={close} width={580}>
      <div className="tabs" role="tablist">
        {TABS.map(([id, label]) => (
          <button
            type="button"
            key={id}
            role="tab"
            aria-selected={tab === id}
            className={`tab ${tab === id ? 'on' : ''}`}
            onClick={() => setTab(id)}
          >
            {label}
          </button>
        ))}
      </div>
      {tab === 'general' && <General />}
      {tab === 'sessions' && <Sessions />}
      {tab === 'clients' && <Clients />}
      {tab === 'hosts' && <Hosts />}
      <div className="modal-actions">
        <button type="button" className="btn primary" onClick={close}>
          Done
        </button>
      </div>
    </Modal>
  );
}
