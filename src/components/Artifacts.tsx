import { memo, useEffect, useRef, useState } from 'react';
import {
  ArrowLeft,
  ChevronLeft,
  ChevronRight,
  Code,
  ExternalLink,
  FileClock,
  FileText,
  FolderOpen,
  Image as ImageIcon,
  Map as MapIcon,
  MessageSquareReply,
  X,
} from 'lucide-react';
import { api } from '../api';
import { focusPane } from '../keys';
import { onlyPanel, useStore } from '../store';
import type { Artifact, ArtifactKind, ArtifactVersion, Asked, ScratchFile, Session, View } from '../types';
import {
  fileSize,
  latest,
  ordered,
  scratchText,
  scratchUrl,
  sealed,
  SECTIONS,
  shapeOf,
  textOf,
  titleOf,
  typeOf,
  urlOf,
  type Shape,
} from '../lib/artifacts';
import { baseName, dirName, relPath, timeAgo } from '../lib/format';
import { startResize } from '../lib/resize';
import { Markdown } from './Markdown';
import { IconButton, Picker, Spinner } from './ui';

const ICONS: Record<ArtifactKind, typeof FileText> = {
  plan: MapIcon,
  document: FileText,
  picture: ImageIcon,
};

/** Text longer than this is cut in the panel; the file has all of it. */
const MAX_TEXT = 400_000;

/** How often the disk is asked which scratch files exist, while the panel is up. */
const SCRATCH_EVERY_MS = 4000;

type Loaded<T> = { key: string; value?: T; error?: string };

/**
 * Something read for `key`, kept until another key is asked for. An empty key
 * reads nothing. `release` gives back what a value holds on to.
 */
function useLoaded<T>(key: string, load: () => Promise<T>, release?: (value: T) => void): Loaded<T> {
  const [state, setState] = useState<Loaded<T>>({ key });
  useEffect(() => {
    if (!key) return;
    let stale = false;
    let held: T | undefined;
    load().then(
      (value) => {
        if (stale) return release?.(value);
        held = value;
        setState({ key, value });
      },
      (e) => !stale && setState({ key, error: e instanceof Error ? e.message : String(e) }),
    );
    return () => {
      stale = true;
      if (held !== undefined) release?.(held);
    };
  }, [key]);
  return state.key === key ? state : { key };
}

/** A small picture that is only read once it scrolls into view. */
const Thumb = memo(function Thumb({ sessionId, version }: { sessionId: string; version: ArtifactVersion }) {
  const box = useRef<HTMLSpanElement>(null);
  const [src, setSrc] = useState<string>();
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    let gone = false;
    const seen = new IntersectionObserver((entries) => {
      if (!entries.some((e) => e.isIntersecting)) return;
      seen.disconnect();
      urlOf(sessionId, version).then((url) => !gone && setSrc(url), () => {});
    });
    seen.observe(el);
    return () => {
      gone = true;
      seen.disconnect();
    };
  }, [sessionId, version.file]);
  return (
    <span className="artifact-thumb" ref={box}>
      {src && <img src={src} alt="" draggable={false} />}
    </span>
  );
});

/** Where a version came from, in a few words. */
function origin(version: { turn: number; ts: number }): string {
  return `${version.turn ? `Turn ${version.turn} · ` : ''}${timeAgo(version.ts)}`;
}

/** One thing the panel can open: an artifact, or a scratch file. */
type Entry = { key: string; artifact: Artifact; file?: undefined } | { key: string; file: ScratchFile; artifact?: undefined };

const scratchKey = (path: string) => `scratch:${path}`;

function List(props: { session: Session; view: View; artifacts: Artifact[]; scratch: ScratchFile[] }) {
  const { session, view, artifacts, scratch } = props;
  const showArtifact = useStore((s) => s.showArtifact);
  const home = useStore((s) => s.app?.home);
  const open = (a: Artifact) => showArtifact(session.id, { id: a.id });
  return (
    <div className="artifact-list" tabIndex={-1} data-hints="artifacts">
      {SECTIONS.map(({ kind, title }) => {
        const group = artifacts.filter((a) => a.kind === kind);
        if (!group.length) return null;
        const Icon = ICONS[kind];
        return (
          <section className="artifact-group" key={kind}>
            <div className="artifact-group-title">
              {title}
              {kind !== 'plan' && <span className="muted">{group.length}</span>}
            </div>
            {kind === 'picture' ? (
              <div className="artifact-grid">
                {group.map((a) => {
                  const v = latest(a);
                  return (
                    <button type="button" className="artifact-tile" key={a.id} onClick={() => open(a)} title={a.path ?? v.name} data-artifact={a.id}>
                      <Thumb sessionId={session.id} version={v} />
                      <span className="artifact-tile-name">{v.name}</span>
                      <span className="artifact-tile-meta">
                        {origin(v)}
                        {a.versions.length > 1 && ` · v${v.n}`}
                      </span>
                    </button>
                  );
                })}
              </div>
            ) : (
              group.map((a) => {
                const v = latest(a);
                return (
                  <button type="button" className="artifact-row" key={a.id} onClick={() => open(a)} data-artifact={a.id}>
                    <Icon size={15} className="artifact-icon" />
                    <span className="artifact-row-main">
                      <span className="artifact-row-title">{titleOf(v)}</span>
                      <span className="artifact-row-meta">
                        {a.path && <span className="mono">{relPath(a.path, session.cwd, home)}</span>}
                        <span>{origin(v)}</span>
                        {a.versions.length > 1 && <span>{a.versions.length} versions</span>}
                      </span>
                    </span>
                    <ChevronRight size={13} className="artifact-chevron" />
                  </button>
                );
              })
            )}
          </section>
        );
      })}
      {scratch.length > 0 && (
        <section className="artifact-group">
          <div className="artifact-group-title">
            Scratch
            <span className="muted">{scratch.length}</span>
            <span className="artifact-group-hint">not kept · listed while they exist</span>
          </div>
          {scratch.map((file) => {
            const made = view.scratch[file.path];
            return (
              <button
                type="button"
                className="artifact-row"
                key={file.path}
                onClick={() => showArtifact(session.id, { path: file.path })}
                data-artifact={scratchKey(file.path)}
                title={file.path}
              >
                <FileClock size={15} className="artifact-icon" />
                <span className="artifact-row-main">
                  <span className="artifact-row-title mono">{baseName(file.path)}</span>
                  <span className="artifact-row-meta">
                    <span className="mono">{relPath(dirName(file.path).replace(/\/$/, ''), session.cwd, home)}</span>
                    <span>{origin({ turn: made?.turn ?? 0, ts: file.modified })}</span>
                    <span>{fileSize(file.bytes)}</span>
                  </span>
                </span>
                <ChevronRight size={13} className="artifact-chevron" />
              </button>
            );
          })}
        </section>
      )}
    </div>
  );
}

/** What the viewer needs of the thing it shows, wherever it is read from. */
interface Doc {
  /** Changes when there is something else to read. */
  key: string;
  name: string;
  shape: Shape;
  text: () => Promise<string>;
  picture: () => Promise<{ url: string; release?: () => void }>;
  /** Hand it to the system's program for it. */
  open: () => void;
}

function Body({ doc, source }: { doc: Doc; source: boolean }) {
  const { shape } = doc;
  const picture = useLoaded(shape === 'picture' ? doc.key : '', doc.picture, (p) => p.release?.());
  const text = useLoaded(shape !== 'picture' && shape !== 'other' ? doc.key : '', doc.text);
  const error = picture.error ?? text.error;
  if (error || shape === 'other') {
    // A scratch file that was deleted since it was listed, or since its tool call.
    const gone = /gone|not a scratch/.test(error ?? '');
    return (
      <div className="artifact-note">
        <div>{gone ? 'This file is gone. Scratch files are listed only while they exist.' : (error ?? 'Oak cannot show this kind of file here.')}</div>
        {!gone && (
          <button type="button" className="btn" onClick={doc.open}>
            <ExternalLink size={13} />
            Open it
          </button>
        )}
      </div>
    );
  }
  if (shape === 'picture') {
    if (!picture.value) return <Waiting />;
    return (
      <div className="artifact-picture">
        <img src={picture.value.url} alt={doc.name} onDoubleClick={doc.open} title="Double-click to open it at full size" />
      </div>
    );
  }
  if (text.value === undefined) return <Waiting />;
  const cut = text.value.length > MAX_TEXT;
  const shownText = cut ? text.value.slice(0, MAX_TEXT) : text.value;
  let body: React.ReactNode;
  if (!source && shape === 'markdown') {
    body = (
      <div className="artifact-doc">
        <Markdown text={shownText} />
      </div>
    );
  } else if (!source && shape === 'page') {
    body = (
      <>
        <div className="artifact-hint">
          Shown without scripts or anything loaded from elsewhere.{' '}
          <button type="button" className="link" onClick={doc.open}>
            Open it in your browser
          </button>{' '}
          to see it run.
        </div>
        <iframe className="artifact-page" title={doc.name} sandbox="" srcDoc={sealed(shownText)} />
      </>
    );
  } else {
    body = <pre className="artifact-raw">{shownText}</pre>;
  }
  return (
    <>
      {body}
      {cut && <div className="artifact-hint">Only the start is shown. The file holds all of it.</div>}
    </>
  );
}

function Waiting() {
  return (
    <div className="changes-empty">
      <Spinner />
    </div>
  );
}

/** Show where in the conversation something was made: its tool call, or failing that the prompt. */
function goTo(sessionId: string, from: { toolId?: string; prompt?: Asked }) {
  useStore.setState({
    jump: { sessionId, seq: from.prompt?.seq ?? 0, tool: from.toolId ?? null, terms: [], nonce: Date.now() },
  });
  setTimeout(() => focusPane('chat'), 0);
}

export function Artifacts({ session, view }: { session: Session; view: View }) {
  const width = useStore((s) => s.changesWidth);
  const focused = useStore((s) => s.pane === 'changes');
  const setPrefs = useStore((s) => s.setPrefs);
  const showArtifact = useStore((s) => s.showArtifact);
  const loadScratch = useStore((s) => s.loadScratch);
  const fail = useStore((s) => s.fail);
  const home = useStore((s) => s.app?.home);
  const shown = useStore((s) => s.shown[session.id]);
  const scratch = useStore((s) => s.scratch[session.id]) ?? NONE;
  const [source, setSource] = useState(false);

  // Scratch files come and go without Oak being told, so the disk is asked:
  // when the panel opens, while it is up, and soon after a tool call ends.
  useEffect(() => {
    void loadScratch(session.id);
    const timer = setInterval(() => document.visibilityState === 'visible' && void loadScratch(session.id), SCRATCH_EVERY_MS);
    return () => clearInterval(timer);
  }, [session.id]);
  useEffect(() => {
    const timer = setTimeout(() => void loadScratch(session.id), 300);
    return () => clearTimeout(timer);
  }, [view.meta.toolsDone, view.scratch]);

  const artifacts = ordered(view.artifacts);
  const entries: Entry[] = [
    ...artifacts.map((artifact) => ({ key: artifact.id, artifact })),
    ...scratch.map((file) => ({ key: scratchKey(file.path), file })),
  ];
  const key = shown ? ('id' in shown ? shown.id : scratchKey(shown.path)) : '';
  const at = entries.findIndex((e) => e.key === key);
  const artifact = shown && 'id' in shown ? entries[at]?.artifact : undefined;
  const version = artifact && (artifact.versions.find((v) => 'version' in shown! && v.n === shown.version) ?? latest(artifact));
  // A scratch file that is not listed (not asked yet, or deleted since) is still tried: reading it tells.
  const file: ScratchFile | undefined =
    shown && 'path' in shown ? (entries[at]?.file ?? { path: shown.path, bytes: 0, modified: 0, named: true }) : undefined;
  const made = file ? view.scratch[file.path] : version;

  let doc: Doc | undefined;
  if (version) {
    doc = {
      key: `${session.id}/${version.file}`,
      name: version.name,
      shape: shapeOf(version.mime),
      text: () => textOf(session.id, version),
      picture: () => urlOf(session.id, version).then((url) => ({ url })),
      open: () => void api.artifactOpen(session.id, version.file).catch(fail),
    };
  } else if (file) {
    doc = {
      // Read again whenever the file changes.
      key: `${session.id}/${file.path}@${file.modified}:${file.bytes}`,
      name: baseName(file.path),
      shape: shapeOf(typeOf(file.path)),
      text: () => scratchText(session.id, file),
      picture: () => scratchUrl(session.id, file),
      open: () => void api.scratchOpen(session.id, file.path).catch(fail),
    };
  }
  const reveal = () =>
    (version ? api.artifactOpen(session.id, version.file, true) : file ? api.scratchOpen(session.id, file.path, true) : Promise.resolve()).catch(fail);

  const step = (d: number) => {
    const next = entries[at + d];
    if (next) showArtifact(session.id, next.artifact ? { id: next.artifact.id } : { path: next.file.path });
  };
  const back = () => {
    showArtifact(session.id);
    // The row it was opened from takes the cursor back.
    setTimeout(() => {
      const rows = Array.from(document.querySelectorAll<HTMLElement>('.artifact-list [data-artifact]'));
      (rows.find((row) => row.dataset.artifact === key) ?? document.querySelector<HTMLElement>('.artifact-list'))?.focus({ preventScroll: true });
    }, 0);
  };
  const body = useRef<HTMLDivElement>(null);
  // A viewer that just appeared takes the keyboard, so its keys work at once.
  useEffect(() => {
    if (key && useStore.getState().pane === 'changes') {
      body.current?.querySelector<HTMLElement>('.artifact-view')?.focus({ preventScroll: true });
    }
  }, [key]);

  const title = version ? titleOf(version) : file ? baseName(file.path) : '';
  return (
    <aside className={`changes artifacts ${focused ? 'pane-on' : ''}`} style={{ width }} tabIndex={-1}>
      <div className="resize" onMouseDown={(e) => startResize(e, width, (w) => setPrefs({ changesWidth: w }))} />
      <header className="changes-head">
        {doc ? (
          <>
            <IconButton title="All artifacts" hotkey="h" onClick={back}>
              <ArrowLeft size={14} />
            </IconButton>
            <span className={`artifact-title ${file ? 'mono' : ''}`} title={title}>
              {title}
            </span>
            {file && <span className="badge">scratch</span>}
            {artifact && version && artifact.versions.length > 1 && (
              <Picker
                title="Versions: each time the agent wrote it again"
                value={String(version.n)}
                onChange={(n) => showArtifact(session.id, { id: artifact.id, version: Number(n) })}
                options={[...artifact.versions].reverse().map((v) => ({
                  value: String(v.n),
                  label: `v${v.n}`,
                  hint: origin(v),
                }))}
              />
            )}
            <span className="spacer" />
            <IconButton title="Previous" hotkey="[" disabled={at <= 0} onClick={() => step(-1)}>
              <ChevronLeft size={14} />
            </IconButton>
            <IconButton title="Next" hotkey="]" disabled={at < 0 || at >= entries.length - 1} onClick={() => step(1)}>
              <ChevronRight size={14} />
            </IconButton>
            {(doc.shape === 'markdown' || doc.shape === 'page') && (
              <IconButton title={source ? 'Show it rendered' : 'Show its source'} hotkey="s" active={source} onClick={() => setSource((s) => !s)}>
                <Code size={14} />
              </IconButton>
            )}
            <IconButton title="Go to where this was made" hotkey="m" disabled={!made?.toolId && !made?.prompt} onClick={() => made && goTo(session.id, made)}>
              <MessageSquareReply size={14} />
            </IconButton>
            <IconButton title={file ? 'Open the file in the program for it' : "Open Oak's copy in the program for it"} hotkey="o" onClick={doc.open}>
              <ExternalLink size={14} />
            </IconButton>
            <IconButton title={file ? 'Show the file in the file manager' : "Show Oak's copy in the file manager"} onClick={reveal}>
              <FolderOpen size={14} />
            </IconButton>
          </>
        ) : (
          <>
            <span className="artifact-title">Artifacts</span>
            <span className="spacer" />
          </>
        )}
        <IconButton title="Hide artifacts" hotkey="q" onClick={() => setPrefs(onlyPanel(null))}>
          <X size={14} />
        </IconButton>
      </header>
      <div className="artifact-body" ref={body}>
        {doc ? (
          <div className="artifact-view" tabIndex={-1} data-hints="artifact">
            <div className="artifact-about">
              <div className="artifact-about-line">
                {version && <span>{origin(version)}</span>}
                {version && <span>{fileSize(version.bytes)}</span>}
                {file && file.modified > 0 && <span>{origin({ turn: made?.turn ?? 0, ts: file.modified })}</span>}
                {file && file.modified > 0 && <span>{fileSize(file.bytes)}</span>}
                {(artifact?.path || file) && (
                  <span
                    className="mono artifact-path"
                    title={file ? file.path : `Written to ${artifact!.path}. Oak shows its own copy.`}
                  >
                    {relPath(file ? file.path : artifact!.path!, session.cwd, home)}
                  </span>
                )}
              </div>
              {file && (
                <div className="artifact-about-note">The file as it is on disk. Oak keeps no copy, and it leaves this list when it is deleted.</div>
              )}
              {made?.prompt?.text && (
                <button type="button" className="artifact-asked" onClick={() => goTo(session.id, made)} title="Go to where this was made">
                  <MessageSquareReply size={13} />
                  <span>{made.prompt.text}</span>
                </button>
              )}
            </div>
            <Body doc={doc} source={source} />
          </div>
        ) : entries.length ? (
          <List session={session} view={view} artifacts={artifacts} scratch={scratch} />
        ) : (
          <div className="changes-empty artifact-empty">
            <div>Nothing yet.</div>
            <div>
              Oak keeps a copy of what the agent makes here: the plan it puts to you, documents and pictures it writes, and pictures
              it looks at. Scratch files it leaves in temp directories are listed too, for as long as they exist.
            </div>
          </div>
        )}
      </div>
    </aside>
  );
}

const NONE: ScratchFile[] = [];
