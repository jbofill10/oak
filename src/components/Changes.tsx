import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { ArrowLeft, ChevronLeft, ChevronRight, Columns2, Maximize2, PanelLeftClose, PanelLeftOpen, Radio, Rows2, X } from 'lucide-react';
import { api } from '../api';
import { onlyPanel, useStore, type Scope } from '../store';
import type { DiffResult, FileStat, Session, Status, ToolEdit, Turn, View } from '../types';
import { changesFind, changesFindClear, changesFindSource, changesFindStep, type FindSection } from '../lib/changesFind';
import { baseName, countDiff, dirName, editPatch, relPath } from '../lib/format';
import type { CodeRef } from '../lib/refs';
import { startResize, type Edge } from '../lib/resize';
import { rootOf } from '../lib/tabs';
import { DiffScroller, FileDiffView, parsePatch, PatchView, type DiffStyle } from './Diff';
import { FindBar } from './FindBar';
import { IconButton, Spinner, Stats } from './ui';

// ---- data ------------------------------------------------------------------

const cache = new Map<string, DiffResult>();

function remember(key: string, value: DiffResult) {
  cache.set(key, value);
  if (cache.size > 40) cache.delete(cache.keys().next().value as string);
}

/**
 * Diff between two snapshots. `to = "now"` is live and refetches when `liveKey` moves.
 * Files that came in from the base branch are left out unless `cameIn`. `own`
 * keeps only the files the conversation's own turns changed.
 */
function useDiff(sessionId: string, from: string | null, to: string | null, liveKey: number, cameIn: boolean, own: boolean) {
  const [state, setState] = useState<{ key: string; data?: DiffResult; error?: string; loading: boolean }>({
    key: '',
    loading: false,
  });
  const key = from && to ? `${sessionId}:${from}..${to}${cameIn ? ':all' : ''}${own ? ':own' : ''}` : '';
  useEffect(() => {
    if (!from || !to) {
      setState({ key: '', loading: false });
      return;
    }
    const live = to === 'now';
    const hit = live ? undefined : cache.get(key);
    if (hit) {
      setState({ key, data: hit, loading: false });
      return;
    }
    let cancelled = false;
    // Keep showing the previous result of the same range while refreshing.
    setState((s) => (s.key === key ? { ...s, loading: true } : { key, loading: true }));
    const timer = setTimeout(
      () => {
        api
          .diff(sessionId, from, to, cameIn, own)
          .then((data) => {
            if (cancelled) return;
            if (!live) remember(key, data);
            setState({ key, data, loading: false });
          })
          .catch((e) => !cancelled && setState({ key, error: String(e), loading: false }));
      },
      live ? 250 : 0,
    );
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [key, liveKey]);
  return state.key === key ? state : { key, loading: !!key };
}

// ---- pieces ----------------------------------------------------------------

const NOISY = /(^|\/)(package-lock\.json|pnpm-lock\.yaml|yarn\.lock|bun\.lockb?|Cargo\.lock|.*\.min\.(js|css))$/;

const FileSection = memo(function FileSection(props: {
  file: FileStat;
  diffStyle: DiffStyle;
  children: React.ReactNode;
  focus: number;
}) {
  const { file } = props;
  const big = file.additions + file.deletions > 800 || NOISY.test(file.path);
  const [open, setOpen] = useState(!big);
  const ref = useRef<HTMLElement>(null);
  useEffect(() => {
    if (!props.focus) return;
    setOpen(true);
    ref.current?.scrollIntoView({ block: 'start' });
  }, [props.focus]);
  return (
    <section className="file" ref={ref} data-path={file.path}>
      <button type="button" className="file-head" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        <ChevronRight size={13} className={open ? 'rot' : ''} />
        <span className={`file-status st-${file.status}`}>{file.status[0].toUpperCase()}</span>
        <span className="file-path" title={file.path}>
          <span className="file-dir">{dirName(file.path)}</span>
          {baseName(file.path)}
        </span>
        {file.old_path && <span className="muted">from {file.old_path}</span>}
        <span className="spacer" />
        {file.binary ? <span className="muted">binary</span> : <Stats add={file.additions} del={file.deletions} />}
      </button>
      {open && <div className="file-body">{props.children}</div>}
    </section>
  );
});

/** The file whose diff is under the top edge of the list of diffs: the last one that starts at or above it. */
function fileAt(view: HTMLElement): string | null {
  const edge = view.getBoundingClientRect().top + 1;
  let at: string | null = null;
  for (const file of view.querySelectorAll<HTMLElement>('.file')) {
    if (at !== null && file.getBoundingClientRect().top > edge) break;
    at = file.dataset.path ?? null;
  }
  return at;
}

/** The diff view's column of files is sized by its right edge, up to half the window. */
const FILES_EDGE: Edge = { side: 'right', min: 160, max: () => window.innerWidth / 2 };

/**
 * The files that changed, to go to one. The one being read is marked. Beside
 * the diffs (`column`) it is there for a single file too, to keep its place.
 */
function FileList(props: { files: FileStat[]; current: string | null; column: boolean; onPick: (path: string) => void }) {
  const { files, current, onPick } = props;
  const list = useRef<HTMLDivElement>(null);
  // The list follows the reading: its marked row stays in sight.
  useEffect(() => {
    list.current?.querySelector('[aria-current]')?.scrollIntoView({ block: 'nearest' });
  }, [current]);
  if (files.length < (props.column ? 1 : 2)) return null;
  return (
    <div className="changes-files" data-hints="files" ref={list}>
      {files.map((f) => (
        <button
          type="button"
          key={f.path}
          className="files-row"
          aria-current={f.path === current || undefined}
          onClick={() => onPick(f.path)}
          title={f.path}
        >
          <span className={`file-status st-${f.status}`}>{f.status[0].toUpperCase()}</span>
          <span className="file-path">
            <span className="file-dir">{dirName(f.path)}</span>
            {baseName(f.path)}
          </span>
          <Stats add={f.additions} del={f.deletions} />
        </button>
      ))}
    </div>
  );
}

/** Tell the find what the panel shows, and that nothing is shown once the list is gone. */
function useFindSource(sections: FindSection[], diffStyle: DiffStyle) {
  useEffect(() => changesFindSource(sections, diffStyle), [sections, diffStyle]);
  useEffect(() => () => changesFindSource([], diffStyle), []);
}

/** The panel's find box. It reads the find itself, so typing in it does not draw the panel again. */
function ChangesFind() {
  const state = useStore((s) => s.changesFind);
  return (
    <FindBar
      state={state}
      pane="changes"
      className="find-row"
      placeholder="Find in changes"
      onQuery={changesFind}
      onStep={changesFindStep}
      onClear={changesFindClear}
    />
  );
}

const GitDiff = memo(function GitDiff(props: {
  data: DiffResult;
  diffStyle: DiffStyle;
  focus: { path: string; nonce: number } | null;
  /** In the diff view the files are a column beside the diffs, not a list above them. */
  page: boolean;
  onRefer: (ref: CodeRef) => void;
}) {
  const { data } = props;
  const parsed = useMemo(() => parsePatch(data.patch), [data.patch]);
  const byName = useMemo(() => new Map(parsed.map((p) => [p.name, p])), [parsed]);
  const sections = useMemo(
    () =>
      data.files.map((f) => {
        const meta = byName.get(f.path);
        return { path: f.path, diffs: meta && meta.hunks.length > 0 ? [meta] : [] };
      }),
    [data.files, byName],
  );
  useFindSource(sections, props.diffStyle);
  const [picked, setPicked] = useState<{ path: string; nonce: number } | null>(null);
  const focus = picked && (!props.focus || picked.nonce > props.focus.nonce) ? picked : props.focus;
  // Which file is being read, for the list. Looked up once a frame while the diffs scroll.
  const [current, setCurrent] = useState<string | null>(null);
  const frame = useRef(0);
  const track = useCallback((view: HTMLElement) => {
    if (frame.current) return;
    frame.current = requestAnimationFrame(() => {
      frame.current = 0;
      if (view.isConnected) setCurrent(fileAt(view));
    });
  }, []);
  useEffect(() => () => cancelAnimationFrame(frame.current), []);
  const view = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const body = view.current?.querySelector<HTMLElement>('.changes-body');
    if (body) setCurrent(fileAt(body));
  }, [data.files]);
  // In the diff view the column of files can be put away, and dragged wider or narrower by its edge.
  const filesOpen = useStore((s) => s.filesOpen);
  const dragFiles = (e: React.MouseEvent) => {
    const files = view.current?.querySelector('.changes-files');
    // From the width it has now, which until it is first dragged comes from the window's.
    if (files) startResize(e, files.getBoundingClientRect().width, (w) => useStore.getState().setPrefs({ filesWidth: Math.round(w) }), FILES_EDGE);
  };
  return (
    <div className="changes-view" ref={view}>
      {(!props.page || filesOpen) && (
        <FileList files={data.files} current={current} column={props.page} onPick={(path) => setPicked({ path, nonce: Date.now() })} />
      )}
      {props.page && filesOpen && <div className="resize files-resize" onMouseDown={dragFiles} />}
      <DiffScroller className="changes-body" onScroll={track}>
        {data.files.map((f) => {
          const meta = byName.get(f.path);
          return (
            <FileSection key={f.path} file={f} diffStyle={props.diffStyle} focus={focus?.path === f.path ? focus.nonce : 0}>
              {meta && meta.hunks.length > 0 ? (
                <FileDiffView file={meta} diffStyle={props.diffStyle} onRefer={props.onRefer} />
              ) : (
                <div className="file-note">
                  {f.binary
                    ? 'Binary file'
                    : f.status === 'renamed'
                      ? 'Renamed without changes'
                      : f.status === 'added'
                        ? 'Empty file'
                        : 'No text changes'}
                </div>
              )}
            </FileSection>
          );
        })}
      </DiffScroller>
    </div>
  );
});

const NO_EDITS: ToolEdit[] = [];

/** Fallback for sessions outside git: the edits the tools themselves reported. */
const ToolEdits = memo(function ToolEdits(props: { edits: ToolEdit[]; cwd: string; diffStyle: DiffStyle; onRefer: (ref: CodeRef) => void }) {
  const { edits, cwd, diffStyle } = props;
  const rows = useMemo(
    () =>
      edits.map((edit, i) => {
        const path = relPath(edit.path, cwd);
        const patch = editPatch(edit, path);
        if (!patch) return null;
        const { add, del } = countDiff(patch);
        const file: FileStat = {
          path,
          old_path: null,
          status: edit.created ? 'added' : 'modified',
          additions: add,
          deletions: del,
          binary: false,
        };
        return { key: `${edit.toolId}:${i}`, file, patch };
      }),
    [edits, cwd],
  );
  const sections = useMemo(() => rows.flatMap((row) => (row ? [{ path: row.file.path, diffs: parsePatch(row.patch) }] : [])), [rows]);
  useFindSource(sections, diffStyle);
  return (
    <DiffScroller className="changes-body">
      <div className="changes-note">Not a git repository, so this shows edits reported by the tools.</div>
      {rows.map(
        (row) =>
          row && (
            <FileSection key={row.key} file={row.file} diffStyle={diffStyle} focus={0}>
              <PatchView patch={row.patch} diffStyle={diffStyle} onRefer={props.onRefer} />
            </FileSection>
          ),
      )}
    </DiffScroller>
  );
});

// ---- panel -----------------------------------------------------------------

function hasChanges(turn: Turn): boolean {
  return turn.files ? turn.files.length > 0 : turn.edits.length > 0;
}

/**
 * What a session's turns changed. It is a panel beside the conversation, or as
 * `page` the diff view: the same across the whole window, with the files in a
 * column of their own and room for two columns of code.
 */
export function Changes(props: { session: Session; view: View; status: Status | undefined; page: boolean }) {
  const { session, view, status, page } = props;
  const scope: Scope = useStore((s) => s.scopes[session.id]) ?? { mode: 'turn', turn: 'latest' };
  const setScope = useStore((s) => s.setScope);
  const setPrefs = useStore((s) => s.setPrefs);
  const showDiffPage = useStore((s) => s.showDiffPage);
  // Each has its own layout: the panel is narrow, and the diff view is as wide as the window.
  const diffStyle = useStore((s) => (page ? s.pageDiffStyle : s.diffStyle));
  // Under the diff view's header the session's own header is out of sight, so this one names it.
  const title = useStore((s) => rootOf(s.app?.sessions ?? [], session.id)?.title ?? session.title);
  // Lines picked in a diff go with the conversation's next prompt.
  const refer = useCallback((ref: CodeRef) => useStore.getState().addRef(session.id, ref), [session.id]);
  const filesOpen = useStore((s) => s.filesOpen);
  const filesWidth = useStore((s) => s.filesWidth);
  const mouseless = useStore((s) => s.mouseless);
  const width = useStore((s) => s.changesWidth);
  const focused = useStore((s) => s.pane === 'changes');
  const focusFile = useStore((s) => (s.focusFile?.sessionId === session.id ? s.focusFile : null));
  const isGit = useStore(
    (s) => !!session.worktree || !!s.app?.projects.find((p) => p.id === session.project_id)?.is_git,
  );

  const turns = view.turns;
  const open = turns.length && turns[turns.length - 1].endTs === undefined ? turns[turns.length - 1] : undefined;
  const changed = turns.filter((t) => hasChanges(t) || t === open);
  const snapshots = turns.some((t) => t.from);

  // "latest" follows the running turn, else the last turn that changed something.
  const turn =
    scope.mode !== 'turn'
      ? undefined
      : scope.turn === 'latest'
        ? (open ?? changed[changed.length - 1] ?? turns[turns.length - 1])
        : turns.find((t) => t.n === scope.turn);

  let from: string | null = null;
  let to: string | null = null;
  if (scope.mode === 'turn' && turn) {
    from = turn.from;
    to = turn.to ?? (turn === open && turn.from ? 'now' : null);
  } else if (scope.mode === 'session') {
    from = turns.find((t) => t.from)?.from ?? null;
    to = from ? (open ? 'now' : ([...turns].reverse().find((t) => t.to)?.to ?? null)) : null;
  } else if (scope.mode === 'uncommitted') {
    from = 'HEAD';
    to = 'now';
  }
  const live = to === 'now';
  // A turn's stored summary already says nothing changed; skip the round trip.
  const known = scope.mode === 'turn' && turn?.files && turn.files.length === 0 && !live;
  // Off by default: a merge or pull of the base branch is not the session's work.
  const [withCameIn, setWithCameIn] = useState(false);
  // A discovery session shares its checkout: what others changed there since it started is not its work.
  const [withOthers, setWithOthers] = useState(false);
  const shared = session.discovery && scope.mode === 'session' && snapshots;
  const own = shared && !withOthers;
  const diff = useDiff(session.id, known ? null : from, known ? null : to, live ? view.meta.toolsDone : 0, withCameIn, own);

  const turnEdits = turn?.edits;
  const edits = useMemo(
    () => (scope.mode === 'turn' ? (turnEdits ?? NO_EDITS) : scope.mode === 'session' ? turns.flatMap((t) => t.edits) : NO_EDITS),
    [scope.mode, turnEdits, turns],
  );

  const idx = turn ? changed.indexOf(turn) : -1;
  const step = (d: number) => {
    const next = changed[idx + d] ?? (idx < 0 ? changed[changed.length - 1] : undefined);
    if (next) setScope(session.id, { mode: 'turn', turn: next.n });
  };

  const drag = (e: React.MouseEvent) => startResize(e, width, (w) => setPrefs({ changesWidth: w }));

  // A find belongs to the session it was typed in, and ends with the panel.
  useEffect(() => changesFindClear, [session.id]);

  const data = 'data' in diff ? diff.data : undefined;
  const error = 'error' in diff ? diff.error : undefined;
  const totals = data ? data.files.reduce((a, f) => ({ add: a.add + f.additions, del: a.del + f.deletions }), { add: 0, del: 0 }) : null;
  const cameIn = snapshots && !error ? data?.came_in : null;

  let body: React.ReactNode;
  if (!snapshots && scope.mode !== 'uncommitted') {
    body = edits.length ? (
      <ToolEdits edits={edits} cwd={session.cwd} diffStyle={diffStyle} onRefer={refer} />
    ) : (
      <div className="changes-empty">No file changes yet.</div>
    );
  } else if (error) {
    body = <div className="changes-empty">{error}</div>;
  } else if (data && data.files.length) {
    body = <GitDiff data={data} diffStyle={diffStyle} focus={focusFile} page={page} onRefer={refer} />;
  } else if (diff.loading && !data) {
    body = (
      <div className="changes-empty">
        <Spinner />
      </div>
    );
  } else {
    body = (
      <div className="changes-empty">
        {scope.mode === 'turn'
          ? turn
            ? live
              ? 'No changes yet in this turn.'
              : `Turn ${turn.n} did not change any files.`
            : 'No turns yet.'
          : scope.mode === 'session'
            ? 'No changes in this session yet.'
            : 'Working tree matches the last commit.'}
      </div>
    );
  }

  const tab = (mode: Scope['mode'], label: string, next: Scope, hotkey: string) => (
    <button
      type="button"
      className={`seg-btn ${scope.mode === mode ? 'on' : ''}`}
      onClick={() => setScope(session.id, next)}
      title={`${label} (${hotkey})`}
      data-hotkey={hotkey}
    >
      {label}
    </button>
  );

  return (
    <aside
      className={`changes ${page ? 'changes-page' : ''} ${focused ? 'pane-on' : ''}`}
      // The diff view takes the window's width; what is sized there is its column of files, once it has been dragged.
      style={!page ? { width } : filesWidth === null ? undefined : ({ '--files-w': `${filesWidth}px` } as React.CSSProperties)}
      tabIndex={-1}
    >
      {!page && <div className="resize" onMouseDown={drag} />}
      <header className="changes-head">
        {page && (
          <>
            <IconButton title="Back to the conversation, with the changes beside it" hotkey="d" onClick={() => showDiffPage(false)}>
              <ArrowLeft size={14} />
            </IconButton>
            <IconButton title={`${filesOpen ? 'Hide' : 'Show'} the files (Ctrl+B)`} onClick={() => setPrefs({ filesOpen: !filesOpen })}>
              {filesOpen ? <PanelLeftClose size={14} /> : <PanelLeftOpen size={14} />}
            </IconButton>
            <span className="changes-title" title={session.cwd}>
              {title}
            </span>
          </>
        )}
        <div className="seg">
          {tab('turn', 'Turn', { mode: 'turn', turn: 'latest' }, '1')}
          {tab('session', 'Session', { mode: 'session' }, '2')}
          {isGit && tab('uncommitted', 'Uncommitted', { mode: 'uncommitted' }, '3')}
        </div>
        {scope.mode === 'turn' && (
          <div className="turn-nav">
            <IconButton title="Previous turn with changes" hotkey="H" disabled={idx <= 0} onClick={() => step(-1)}>
              <ChevronLeft size={14} />
            </IconButton>
            <span className="turn-label">{turn ? `Turn ${turn.n}` : '—'}</span>
            <IconButton
              title="Next turn with changes"
              hotkey="L"
              disabled={idx < 0 || idx >= changed.length - 1}
              onClick={() => step(1)}
            >
              <ChevronRight size={14} />
            </IconButton>
            <IconButton
              title="Follow the latest turn"
              // With the hints on, `f` brings those up in every pane.
              hotkey={mouseless ? 'F' : 'f'}
              active={scope.turn === 'latest'}
              onClick={() => setScope(session.id, { mode: 'turn', turn: 'latest' })}
            >
              <Radio size={13} />
            </IconButton>
          </div>
        )}
        <span className="spacer" />
        {live && status?.state !== 'offline' && <span className="live">live</span>}
        {diff.loading && data && <Spinner size={10} />}
        {totals && <Stats add={totals.add} del={totals.del} />}
        <IconButton
          title={diffStyle === 'split' ? 'Unified view' : 'Side by side'}
          hotkey="s"
          onClick={() => {
            const next = diffStyle === 'split' ? 'unified' : 'split';
            setPrefs(page ? { pageDiffStyle: next } : { diffStyle: next });
          }}
        >
          {diffStyle === 'split' ? <Rows2 size={14} /> : <Columns2 size={14} />}
        </IconButton>
        {!page && (
          <IconButton title="Diff view: the changes across the whole window" hotkey="d" onClick={() => showDiffPage(true)}>
            <Maximize2 size={14} />
          </IconButton>
        )}
        <IconButton title={page ? 'Close the diff view and the changes' : 'Hide changes'} hotkey="q" onClick={() => setPrefs(onlyPanel(null))}>
          <X size={14} />
        </IconButton>
      </header>
      <ChangesFind />
      {shared && (
        <div className="changes-note">
          <span>
            {withOthers
              ? 'All changes in the checkout since this session started.'
              : 'Only files this session changed: others share the checkout.'}
          </span>
          <button type="button" className="link" onClick={() => setWithOthers((v) => !v)}>
            {withOthers ? 'Only this session' : 'Show all'}
          </button>
        </div>
      )}
      {cameIn && (
        <div className="changes-note">
          <span title={cameIn.paths.join('\n')}>
            {cameIn.paths.length} {cameIn.paths.length === 1 ? 'file' : 'files'} came in from {cameIn.base}
            {withCameIn ? ' and are shown.' : ' and are hidden.'}
          </span>
          <button type="button" className="link" onClick={() => setWithCameIn((v) => !v)}>
            {withCameIn ? 'Hide' : 'Show'}
          </button>
        </div>
      )}
      {body}
    </aside>
  );
}
