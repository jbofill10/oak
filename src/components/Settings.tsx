import { useEffect, useState } from 'react';
import { Plus, RefreshCw, Star, Trash2, X } from 'lucide-react';
import { api } from '../api';
import { useStore } from '../store';
import type { Client, DaemonCheck, Defaults, FoundDaemon, HarnessInfo, Host, JoinCheck, ModelInfo } from '../types';
import { clientsOn, hostName, localName, machineDefault } from '../lib/hosts';
import { relPath } from '../lib/format';
import { planName, usageLine } from '../lib/usage';
import { KIND_NAMES, MODES, effortChoices, effortLabel, modelLabel, type Choice } from '../lib/modes';
import { EnterMark, IconButton, Keys, Modal } from './ui';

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
  const daemon = useStore((s) => s.daemon);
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
          <option value="">On {localName(daemon)}</option>
          {hosts.map((h) => (
            <option key={h.id} value={h.id}>
              On {hostName(daemon, h)}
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
  const daemon = useStore((s) => s.daemon);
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
          const machine = host ? hostName(daemon, host) : localName(daemon);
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

/** How a daemon found on a host is named in a sentence. */
function daemonCalled(found: { name: string | null }): string {
  return found.name ? `the daemon ${found.name}` : 'a daemon with no name';
}

/**
 * The daemons living on each of `hosts`, by host id, looked for over ssh from
 * this computer when the list is first shown and whenever a host in it
 * changes. A host that does not answer has none to show.
 */
function useFoundDaemons(hosts: { id: string; destination: string }[]): [Record<string, FoundDaemon[]>, (id: string) => void] {
  const [found, setFound] = useState<Record<string, FoundDaemon[]>>({});
  const look = (id: string) => {
    api.daemonFound(id).then(
      (list) => setFound((f) => ({ ...f, [id]: list })),
      () => setFound((f) => ({ ...f, [id]: [] })),
    );
  };
  const key = hosts.map((h) => `${h.id} ${h.destination}`).join('\n');
  useEffect(() => {
    for (const host of hosts) look(host.id);
    // `key` says which hosts there are and how they are reached.
  }, [key]);
  return [found, look];
}

/**
 * Joining a daemon that lives on a host: this app becomes one of its clients.
 * What the app's own daemon holds until then goes along and is taken in by
 * that daemon, so every computer that joined shows the same sessions.
 */
function JoinForm(props: { hostId: string; where: string; found: FoundDaemon; onDone: () => void }) {
  const { hostId, where, found, onDone } = props;
  const daemon = useStore((s) => s.daemon);
  const fail = useStore((s) => s.fail);
  const [check, setCheck] = useState<JoinCheck | null>(null);
  const [called, setCalled] = useState('');
  const [name, setName] = useState('');
  const [destination, setDestination] = useState('');
  const [busy, setBusy] = useState<'check' | 'join' | null>(null);
  // An app that is a daemon's client already has nothing of its own to bring: it only changes daemons.
  const switching = !!daemon?.host;
  const look = (leftName?: string, leftDestination?: string) => {
    setBusy('check');
    setCheck(null);
    api
      .daemonJoinCheck(hostId, found.dir, called.trim() || undefined, leftName, leftDestination)
      .then((c) => {
        setCheck(c);
        setName(c.left_name);
        setDestination(c.left_destination);
      }, fail)
      .finally(() => setBusy(null));
  };
  useEffect(() => {
    look();
    // Asked once, when the form opens; "Check again" asks after that.
  }, []);
  const unnamed = check ? !check.daemon_name : !found.name;
  const blocked = !check || check.blockers.length > 0 || (unnamed && !called.trim());
  const join = () => {
    setBusy('join');
    const goesBy = check?.daemon_name ?? called.trim();
    api
      .daemonJoin(hostId, found.dir, unnamed ? called.trim() : undefined, name, destination)
      .then(() => {
        useStore.setState({ toast: `This app now uses the daemon ${goesBy} on ${where}.` });
        onDone();
      }, fail)
      .finally(() => setBusy(null));
  };
  return (
    <div className="client-form">
      <div className="field-hint">
        {switching
          ? `This app leaves the daemon it uses now and shows the sessions of ${daemonCalled(found)} on ${where} instead.`
          : `This app becomes a client of ${daemonCalled(found)} on ${where} and shows the sessions it keeps, as every computer that joins it does. It joins only while no session here is working.`}
      </div>
      {unnamed && (
        <>
          <input
            className="input"
            placeholder="A name for the daemon, such as home"
            aria-label="The daemon's name"
            value={called}
            onChange={(e) => setCalled(e.target.value)}
            autoFocus
          />
          <div className="field-hint">It has no name yet. A name tells it from another daemon on {where}.</div>
        </>
      )}
      {!switching && check && (
        <>
          <div className="row">
            <input
              className="input"
              placeholder="Name"
              aria-label="This computer, as the daemon will know it"
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
            <input
              className="input mono"
              placeholder="me@machine, or empty"
              aria-label={`How ${where} reaches this computer over ssh`}
              value={destination}
              spellCheck={false}
              onChange={(e) => setDestination(e.target.value)}
            />
          </div>
          <div className="field-hint">
            What the daemon will call this computer, and how {where} reaches it with ssh. Leave the second empty if it
            cannot: projects on this computer then stay listed, but their sessions cannot run until you set it under
            Hosts.
          </div>
        </>
      )}
      {busy === 'check' && <div className="field-hint">Asking the daemon on {where}…</div>}
      {check && (
        <ul className="daemon-checks">
          {check.blockers.map((b) => (
            <li key={b} className="daemon-blocker">
              {b}
            </li>
          ))}
          {check.warnings.map((w) => (
            <li key={w} className="daemon-warning">
              {w}
            </li>
          ))}
          {check.brings.map((b) => (
            <li key={b}>{b}</li>
          ))}
        </ul>
      )}
      {busy === 'join' && daemon?.moving && <div className="field-hint">{daemon.moving}…</div>}
      <div className="modal-actions">
        <button type="button" className="btn" onClick={onDone} disabled={busy === 'join'}>
          Cancel
        </button>
        <button type="button" className="btn" disabled={busy !== null} onClick={() => look(name, destination)}>
          Check again
        </button>
        <button type="button" className="btn primary" disabled={busy !== null || blocked} onClick={join}>
          {busy === 'join' ? 'Joining…' : check?.warnings.length ? 'Join anyway' : 'Join'}
        </button>
      </div>
    </div>
  );
}

/** The daemons found on a host, each with a way to join it. */
function FoundDaemons(props: { found: FoundDaemon[]; onJoin: (found: FoundDaemon) => void; disabled?: boolean }) {
  return (
    <>
      {props.found.map((d) => (
        <div className="client-detail daemon-found" key={d.dir}>
          <span>{d.name ? `Oak daemon ${d.name} lives here` : 'An Oak daemon with no name lives here'}</span>
          {d.current ? (
            <span>· this app uses it</span>
          ) : (
            <button
              type="button"
              className="btn"
              disabled={props.disabled}
              onClick={(e) => {
                e.stopPropagation();
                props.onJoin(d);
              }}
            >
              Join
            </button>
          )}
        </div>
      ))}
    </>
  );
}

function Hosts() {
  const app = useStore((s) => s.app);
  const daemon = useStore((s) => s.daemon);
  const fail = useStore((s) => s.fail);
  const [editing, setEditing] = useState<Partial<Host> | null>(null);
  const [checking, setChecking] = useState<string | null>(null);
  // The daemon picked to join, and the host it is on.
  const [joining, setJoining] = useState<{ host: Host; found: FoundDaemon } | null>(null);
  const hosts = app?.hosts ?? [];
  // This computer is not somewhere to look for a daemon to join.
  const [found, lookFor] = useFoundDaemons(hosts.filter((h) => h.id !== daemon?.self_id));
  const check = (host: Host) => {
    setChecking(host.id);
    api
      .saveHost(host)
      .then(() => lookFor(host.id))
      .catch(fail)
      .finally(() => setChecking(null));
  };
  return (
    <>
      <p className="modal-text">
        A host is another machine you reach with ssh, such as a server. Add a project there and its sessions run on
        it: the harness, git and the session's worktree are on the host, and the conversation, diffs and brain show
        here as for any session. Oak signs in the way ssh does in a terminal, with your keys, agent and ~/.ssh/config,
        and never asks for a password. Where an Oak daemon already lives on a host, this app can join it and show the
        same sessions as every other computer that did.
      </p>
      <div className="clients">
        {hosts.map((h) => {
          const clients = (app?.clients ?? []).filter((c) => c.host_id === h.id);
          // Its Home goes with it; other projects have to be removed first.
          const projects = (app?.projects ?? []).filter((p) => p.host_id === h.id && !p.home).length;
          if (joining?.host.id === h.id) {
            return <JoinForm key={h.id} hostId={h.id} where={h.name} found={joining.found} onDone={() => setJoining(null)} />;
          }
          return editing?.id === h.id ? (
            <HostForm key={h.id} host={h} onDone={() => setEditing(null)} />
          ) : (
            <div className="client" key={h.id} onClick={() => setEditing(h)}>
              <div className="client-main">
                <div className="client-name">{h.id === daemon?.self_id ? `${h.name} (this computer)` : h.name}</div>
                <div className="client-detail mono">
                  {h.destination || 'no ssh address: the daemon cannot reach it'}
                  {h.home ? ` · ${h.home}` : ''}
                </div>
                <div className="client-detail">
                  {clients.length ? clients.map((c) => c.name).join(', ') : 'No harness found there'}
                  {projects ? ` · ${projects} ${projects === 1 ? 'project' : 'projects'}` : ''}
                </div>
                <FoundDaemons found={found[h.id] ?? []} onJoin={(d) => setJoining({ host: h, found: d })} disabled={!!daemon?.moving} />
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
                title={projects ? 'Remove its projects first' : 'Remove host'}
                disabled={projects > 0}
                onClick={(e) => {
                  e.stopPropagation();
                  api.removeHost(h.id).catch(fail);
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

// ---- daemon -----------------------------------------------------------------

/**
 * Where Oak's daemon lives, and moving it. The daemon is what keeps the
 * sessions: on this computer it is this app; on a host it runs there by
 * itself and the app connects to it over ssh.
 */
function Daemon() {
  const app = useStore((s) => s.app);
  const daemon = useStore((s) => s.daemon);
  const fail = useStore((s) => s.fail);
  // The machine picked to move to: a host's id, null for this computer, undefined for none.
  const [target, setTarget] = useState<string | null | undefined>(undefined);
  const [check, setCheck] = useState<DaemonCheck | null>(null);
  const [name, setName] = useState('');
  const [destination, setDestination] = useState('');
  // What the daemon is called: as it is now, and as it would be once moved.
  const [called, setCalled] = useState(app?.daemon_name ?? '');
  const [moveCalled, setMoveCalled] = useState('');
  const [busy, setBusy] = useState<'check' | 'move' | 'update' | 'name' | null>(null);
  // Another daemon on the host this one lives on, picked to join instead.
  const [joining, setJoining] = useState<FoundDaemon | null>(null);
  const [found] = useFoundDaemons(daemon?.host && daemon.connected ? [daemon.host] : []);
  const known = app?.daemon_name ?? '';
  useEffect(() => setCalled(known), [known]);
  if (!app || !daemon) return null;

  // Where it lives now: a host's id, or null for this computer.
  const current = daemon.host?.id ?? null;
  const here = daemon.host ? daemon.host.name : 'this computer';
  const places: { id: string | null; name: string }[] = [
    { id: null, name: 'This computer' },
    ...(daemon.host ? [{ id: daemon.host.id, name: daemon.host.name }] : []),
    ...app.hosts.filter((h) => h.id !== daemon.self_id).map((h) => ({ id: h.id, name: h.name })),
  ];
  const targetName = places.find((p) => p.id === target)?.name ?? '';
  const there = target === null ? 'this computer' : targetName;

  const look = (to: string | null, leftName?: string, leftDestination?: string, daemonName?: string) => {
    setBusy('check');
    setCheck(null);
    api
      .daemonCheck(to, leftName, leftDestination, daemonName)
      .then((c) => {
        setCheck(c);
        setName(c.left_name);
        setDestination(c.left_destination);
        setMoveCalled(c.daemon_name ?? '');
      }, fail)
      .finally(() => setBusy(null));
  };
  const rename = () => {
    setBusy('name');
    api
      .nameDaemon(called.trim())
      .catch(fail)
      .finally(() => setBusy(null));
  };
  const pick = (to: string | null) => {
    if (to === current) {
      setTarget(undefined);
      setCheck(null);
      return;
    }
    setTarget(to);
    look(to);
  };
  const move = () => {
    if (target === undefined) return;
    setBusy('move');
    api
      .daemonMove(target, name, destination, moveCalled.trim() || undefined)
      .then(() => {
        setTarget(undefined);
        setCheck(null);
        useStore.setState({ toast: `Oak's daemon now lives on ${there}.` });
      }, fail)
      .finally(() => setBusy(null));
  };
  const update = () => {
    setBusy('update');
    api
      .daemonUpdate()
      .catch(fail)
      .finally(() => setBusy(null));
  };
  const blocked = !check || check.blockers.length > 0;

  return (
    <>
      <p className="modal-text">
        The daemon keeps your sessions: it runs their harnesses and keeps their conversations, artifacts and brains. On
        this computer it is this app; its harnesses keep working when Oak quits, and Oak reconnects to them when you
        open it again. On a host it runs there by itself, and Oak connects to it over ssh when you open it.
      </p>
      <div className="field">
        <label>The daemon lives on</label>
        <div className="choices">
          {places.map((p) => (
            <button
              type="button"
              key={p.id ?? 'here'}
              className={`choice ${(target === undefined ? current : target) === p.id ? 'on' : ''}`}
              disabled={busy === 'move'}
              onClick={() => pick(p.id)}
            >
              {p.name}
              {p.id === current && target !== undefined ? ' (now)' : ''}
            </button>
          ))}
        </div>
        <div className="field-hint">
          {daemon.host
            ? daemon.connected
              ? `Connected to the daemon${known ? ` ${known}` : ''} on ${daemon.host.name} (${daemon.host.destination}).`
              : `Not connected to the daemon on ${daemon.host.name}${daemon.error ? `: ${daemon.error}` : '.'}`
            : places.length > 1
              ? 'Pick a host to move the daemon there, or join a daemon that lives on one under Hosts.'
              : 'Add a host first, under Hosts, to move the daemon there or to join one that lives there.'}
        </div>
        {daemon.host && !joining && (
          <FoundDaemons found={(found[daemon.host.id] ?? []).filter((d) => !d.current)} onJoin={setJoining} disabled={busy !== null} />
        )}
        {daemon.host && joining && (
          <JoinForm hostId={daemon.host.id} where={daemon.host.name} found={joining} onDone={() => setJoining(null)} />
        )}
        {daemon.host && (daemon.stale || daemon.outdated) && (
          <div className="daemon-update">
            <span className="field-hint">
              {daemon.outdated
                ? `The daemon on ${daemon.host.name} runs another version of Oak, which this app cannot talk to.`
                : `The daemon on ${daemon.host.name} runs another build than this app's.`}{' '}
              Updating restarts it: turns that are running stop, and conversations resume when next prompted.
            </span>
            <button type="button" className="btn" onClick={update} disabled={busy !== null || !daemon.installable}>
              {busy === 'update' ? 'Updating…' : `Update the daemon on ${daemon.host.name}`}
            </button>
          </div>
        )}
      </div>

      <div className="field">
        <label>Its name</label>
        <div className="row">
          <input
            className="input"
            placeholder="Such as home"
            aria-label="The daemon's name"
            value={called}
            onChange={(e) => setCalled(e.target.value)}
          />
          <button type="button" className="btn" disabled={busy !== null || !called.trim() || called.trim() === known} onClick={rename}>
            {busy === 'name' ? 'Saving…' : 'Save'}
          </button>
        </div>
        <div className="field-hint">
          What this daemon is called. On a host, the name tells it from another daemon there, for you and for every
          computer that joins it.
        </div>
      </div>

      {target !== undefined && (
        <div className="field">
          <label>Move it to {there}</label>
          <div className="field-hint">
            It moves only while no session is working. What moves: your projects, sessions, conversations, artifacts and
            brains. Worktrees stay on the machines their projects are on, which the daemon reaches over ssh from{' '}
            {there}. {here === 'this computer' ? 'This computer' : here} keeps a copy set aside, which a move back
            replaces.
          </div>
          <div className="row">
            <input
              className="input"
              placeholder="Name"
              aria-label={`${here}, as ${there} will know it`}
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
            <input
              className="input mono"
              placeholder="me@machine, or empty"
              aria-label={`How ${there} reaches ${here} over ssh`}
              value={destination}
              spellCheck={false}
              onChange={(e) => setDestination(e.target.value)}
            />
          </div>
          <div className="field-hint">
            What {there} will call {here}, and how it reaches it with ssh. Leave the second empty if it cannot: projects
            on {here} then stay listed, but their sessions cannot run until you set it under Hosts.
          </div>
          {target !== null && (
            <>
              <input
                className="input"
                placeholder="A name for the daemon, such as home"
                aria-label="The daemon's name once it lives there"
                value={moveCalled}
                onChange={(e) => setMoveCalled(e.target.value)}
              />
              <div className="field-hint">
                What the daemon is called on {there}. Another computer joins it by this name, and a daemon that already
                lives there keeps its own.
              </div>
            </>
          )}
          {busy === 'check' && <div className="field-hint">Checking {there}…</div>}
          {check && (
            <ul className="daemon-checks">
              {check.blockers.map((b) => (
                <li key={b} className="daemon-blocker">
                  {b}
                </li>
              ))}
              {check.warnings.map((w) => (
                <li key={w} className="daemon-warning">
                  {w}
                </li>
              ))}
              {!check.blockers.length && !check.warnings.length && <li>Nothing stands in the way.</li>}
            </ul>
          )}
          {busy === 'move' && daemon.moving && <div className="field-hint">{daemon.moving}…</div>}
          <div className="modal-actions">
            <button
              type="button"
              className="btn"
              disabled={busy !== null}
              onClick={() => look(target, name, destination, moveCalled.trim() || undefined)}
            >
              Check again
            </button>
            <button type="button" className="btn primary" disabled={busy !== null || blocked} onClick={move}>
              {busy === 'move' ? 'Moving…' : check?.warnings.length ? `Move to ${there} anyway` : `Move to ${there}`}
            </button>
          </div>
        </div>
      )}
    </>
  );
}

/** The prompt for a name was put off: it is not shown again while the app runs. */
let nameLater = false;

/**
 * Asks for a name when the app reaches a daemon on a host that has none: one
 * moved there before daemons had names, or moved without one. Shown while no
 * other dialog is open.
 */
export function NameDaemon() {
  const app = useStore((s) => s.app);
  const daemon = useStore((s) => s.daemon);
  const fail = useStore((s) => s.fail);
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(false);
  const [, redraw] = useState(0);
  if (!app || !daemon?.host || !daemon.connected || daemon.moving || app.daemon_name || nameLater) return null;
  const later = () => {
    nameLater = true;
    redraw((n) => n + 1);
  };
  const save = () => {
    if (!name.trim() || busy) return;
    setBusy(true);
    api
      .nameDaemon(name.trim())
      .catch(fail)
      .finally(() => setBusy(false));
  };
  return (
    <Modal title="Name this daemon" onClose={later} onEnter={save} width={420}>
      <p className="modal-text">
        Oak's daemon on {daemon.host.name} has no name yet. A name tells it from another daemon on the same host, for
        you and for every computer that joins it.
      </p>
      <input className="input" placeholder="Such as home" aria-label="The daemon's name" value={name} onChange={(e) => setName(e.target.value)} autoFocus />
      <div className="modal-actions">
        <button type="button" className="btn" onClick={later}>
          Not now
        </button>
        <button type="button" className="btn primary" disabled={!name.trim() || busy} onClick={save}>
          {busy ? 'Saving…' : 'Save'}
          <EnterMark />
        </button>
      </div>
    </Modal>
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
  ['daemon', 'Daemon'],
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
      {tab === 'daemon' && <Daemon />}
      <div className="modal-actions">
        <button type="button" className="btn primary" onClick={close}>
          Done
        </button>
      </div>
    </Modal>
  );
}
