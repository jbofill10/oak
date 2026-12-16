import { useEffect, useMemo, useRef, useState } from 'react';
import { CornerLeftUp, Folder, GitBranch, House } from 'lucide-react';
import { api } from '../api';
import { useStore } from '../store';
import type { Listing } from '../types';
import { pickProject, projectAdded } from './Sidebar';
import { capital, hostName, localName } from '../lib/hosts';
import { Cap, EnterMark, Modal } from './ui';

/** The parts of a path to click back up to, with the home directory as `~`. */
function crumbs(path: string, home: string): { label: string; path: string }[] {
  const out: { label: string; path: string }[] = [];
  let rest = path;
  let at = '';
  if (home && (path === home || path.startsWith(`${home}/`))) {
    out.push({ label: '~', path: home });
    rest = path.slice(home.length);
    at = home;
  } else {
    out.push({ label: '/', path: '/' });
  }
  for (const part of rest.split('/').filter(Boolean)) {
    at = `${at === '/' ? '' : at}/${part}`;
    out.push({ label: part, path: at });
  }
  return out;
}

/**
 * Add a project by browsing the folders of a machine: this one, or a host,
 * whose folders are listed over ssh. `hostId` null is this machine; left out,
 * the form starts here and offers the hosts too.
 */
export function AddProject({ hostId }: { hostId?: string | null }) {
  const app = useStore((s) => s.app);
  const daemon = useStore((s) => s.daemon);
  const fail = useStore((s) => s.fail);
  const close = () => useStore.getState().setDialog(null);
  const hosts = app?.hosts ?? [];
  const choose = hostId === undefined && hosts.length > 0;
  // null is this machine.
  const [machine, setMachine] = useState<string | null>(hostId ?? null);
  // undefined is the machine's home directory.
  const [path, setPath] = useState<string | undefined>();
  const [listing, setListing] = useState<Listing | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [filter, setFilter] = useState('');
  const [hidden, setHidden] = useState(false);
  const [cursor, setCursor] = useState(0);
  const [busy, setBusy] = useState(false);
  const list = useRef<HTMLDivElement>(null);
  const host = hosts.find((h) => h.id === machine);

  useEffect(() => {
    let live = true;
    setLoading(true);
    api.listDir(machine, path).then(
      (l) => {
        if (!live) return;
        setListing(l);
        setError(null);
        setFilter('');
        setCursor(0);
      },
      (e) => live && setError(String(e)),
    ).finally(() => live && setLoading(false));
    return () => {
      live = false;
    };
  }, [machine, path]);

  const shown = useMemo(() => {
    const needle = filter.trim().toLowerCase();
    // A typed path is somewhere to go, not a filter.
    const typed = /^[~/]/.test(needle);
    return (listing?.folders ?? []).filter(
      (f) => (hidden || !f.name.startsWith('.') || (needle && f.name.toLowerCase().startsWith(needle))) && (typed || f.name.toLowerCase().includes(needle)),
    );
  }, [listing, hidden, filter]);
  const added = useMemo(
    () => new Set((app?.projects ?? []).filter((p) => (p.host_id ?? null) === machine).map((p) => p.path)),
    [app?.projects, machine],
  );

  useEffect(() => {
    list.current?.querySelector('.is-cursor')?.scrollIntoView({ block: 'nearest' });
  }, [cursor, shown]);

  const switchTo = (id: string | null) => {
    if (id === machine) return;
    setListing(null);
    setPath(undefined);
    setMachine(id);
  };
  const add = async (dir: string) => {
    if (busy) return;
    setBusy(true);
    try {
      projectAdded(await api.addProject(dir, machine ?? undefined));
      close();
    } catch (e) {
      fail(e);
    } finally {
      setBusy(false);
    }
  };
  const systemPicker = async () => {
    close();
    await pickProject().catch(fail);
  };

  const onKey = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const d = e.key === 'ArrowDown' ? 1 : -1;
      setCursor((c) => Math.max(0, Math.min(shown.length - 1, c + d)));
    } else if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      if (listing) void add(listing.path);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const typed = filter.trim();
      if (/^[~/]/.test(typed)) setPath(typed);
      else if (shown[cursor]) setPath(shown[cursor].path);
    } else if (e.key === 'Backspace' && !filter && listing?.parent) {
      e.preventDefault();
      setPath(listing.parent);
    }
  };

  const here = listing?.path ?? '';
  const name = here === '/' ? '/' : (here.split('/').filter(Boolean).pop() ?? '');
  const where = host ? hostName(daemon, host) : localName(daemon);
  // The system's own picker shows this computer's folders.
  const onThisComputer = host ? daemon?.self_id === host.id : !daemon?.host;
  return (
    <Modal title={host || daemon?.host ? `Add a project on ${where}` : 'Add a project'} onClose={close} width={560}>
      {choose && (
        <div className="choices picker-machines">
          <button type="button" className={`choice ${machine === null ? 'on' : ''}`} onClick={() => switchTo(null)}>
            {capital(localName(daemon))}
          </button>
          {hosts.map((h) => (
            <button type="button" key={h.id} className={`choice ${machine === h.id ? 'on' : ''}`} onClick={() => switchTo(h.id)}>
              {capital(hostName(daemon, h))}
            </button>
          ))}
        </div>
      )}
      <div className="picker-crumbs" aria-label="Folder">
        <button type="button" className="picker-crumb" title={`Home on ${where}`} onClick={() => setPath(listing?.home ?? '~')}>
          <House size={12} />
        </button>
        {listing &&
          crumbs(listing.path, listing.home).map((c, i, all) => (
            <span key={c.path} className="picker-crumb-part">
              <button type="button" className={`picker-crumb ${i === all.length - 1 ? 'is-here' : ''}`} onClick={() => setPath(c.path)}>
                {c.label}
              </button>
              {i < all.length - 1 && c.label !== '/' && <span className="picker-sep">/</span>}
            </span>
          ))}
      </div>
      <input
        className="input picker-filter"
        placeholder="Filter, or type a path and press Enter"
        value={filter}
        onChange={(e) => {
          setFilter(e.target.value);
          setCursor(0);
        }}
        onKeyDown={onKey}
        spellCheck={false}
        autoFocus
      />
      <div className="picker-list" ref={list} role="listbox" aria-label={`Folders on ${where}`} data-hints="folders">
        {listing?.parent && !filter && (
          <div className="picker-row" role="option" aria-selected={false} onClick={() => setPath(listing.parent ?? undefined)}>
            <CornerLeftUp size={13} className="picker-icon" />
            <span className="picker-name">..</span>
          </div>
        )}
        {shown.map((f, i) => (
          <div
            key={f.path}
            role="option"
            aria-selected={i === cursor}
            className={`picker-row ${i === cursor ? 'is-cursor' : ''}`}
            onClick={() => setPath(f.path)}
            onMouseMove={() => i !== cursor && setCursor(i)}
            title={f.path}
          >
            {f.git ? <GitBranch size={13} className="picker-icon is-git" /> : <Folder size={13} className="picker-icon" />}
            <span className="picker-name">{f.name}</span>
            {added.has(f.path) ? (
              <span className="badge">added</span>
            ) : (
              <button
                type="button"
                className={`btn picker-add ${f.git ? 'is-git' : ''}`}
                disabled={busy}
                onClick={(e) => {
                  e.stopPropagation();
                  void add(f.path);
                }}
              >
                Add
              </button>
            )}
          </div>
        ))}
        {!shown.length && (
          <div className="picker-empty">
            {error ?? (loading ? `Looking on ${where}…` : filter ? 'No folder matches' : 'No folders here')}
          </div>
        )}
      </div>
      <div className="picker-foot">
        <label className="picker-hidden">
          <input type="checkbox" checked={hidden} onChange={(e) => setHidden(e.target.checked)} /> Hidden folders
        </label>
        <span className="field-hint">
          Click a folder to open it. <GitBranch size={10} /> marks a git repository: its sessions get worktrees of their own.
        </span>
      </div>
      <div className="modal-actions">
        {onThisComputer && (
          <button type="button" className="btn" onClick={() => void systemPicker()}>
            System picker…
          </button>
        )}
        <span className="spacer" />
        <button type="button" className="btn" onClick={close}>
          Cancel
        </button>
        <button
          type="button"
          className="btn primary"
          disabled={!listing || busy || added.has(here)}
          title={added.has(here) ? 'Already a project' : `Add ${here} (Ctrl+Enter)`}
          onClick={() => listing && void add(listing.path)}
        >
          {busy ? 'Adding…' : `Add ${name || 'this folder'}`}
          <Cap k="Ctrl" anywhere />
          <EnterMark />
        </button>
      </div>
    </Modal>
  );
}
