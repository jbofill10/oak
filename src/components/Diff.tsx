import { Component, memo, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { DEFAULT_VIRTUAL_FILE_METRICS, parsePatchFiles, Virtualizer, type SelectedLineRange } from '@pierre/diffs';
import { FileDiff, MultiFileDiff, VirtualizerContext, WorkerPoolContextProvider, type FileDiffMetadata } from '@pierre/diffs/react';
import workerUrl from '@pierre/diffs/worker/worker.js?worker&url';
import { diffDrawn, diffScroller } from '../lib/changesFind';
import { diffRefers, pick, type CodeRef } from '../lib/refs';
import { useStore } from '../store';

export type DiffStyle = 'unified' | 'split';

type Appearance = 'light' | 'dark';

const THEME = { dark: 'pierre-dark', light: 'pierre-light' } as const;
const LINE_DIFF = 'word';
// A diff draws in a shadow tree of its own. WebKit paints a highlight there
// only by a rule that is in that tree, so the find's colours (styles.css) are
// given to every diff.
const FIND_CSS =
  '::highlight(oak-changes-find){background-color:var(--find-match)}' +
  '::highlight(oak-changes-find-at){background-color:var(--accent);color:var(--accent-fg)}';
// The button that takes lines as a reference, in Oak's colours rather than the library's blue.
const REFER_CSS = '[data-utility-button]{background-color:var(--accent);color:var(--accent-fg)}';
/** How long lines stay marked once they are taken as a reference, to show what was taken. */
const TAKEN_MS = 500;

function options(appearance: Appearance, diffStyle: DiffStyle, header: boolean, numbers = true) {
  return {
    disableLineNumbers: !numbers,
    theme: THEME,
    themeType: appearance,
    diffStyle,
    overflow: 'scroll',
    lineDiffType: LINE_DIFF,
    diffIndicators: 'bars',
    hunkSeparators: 'line-info',
    disableFileHeader: !header,
    unsafeCSS: FIND_CSS,
    // The find paints its matches on the lines a diff has just drawn.
    onPostRender: diffDrawn,
  } as const;
}

const POOL = { workerFactory: () => new Worker(workerUrl, { type: 'module' }) };
// With workers, the theme and the inline diff are theirs to set, not each diff's.
const HIGHLIGHT = { theme: THEME, lineDiffType: LINE_DIFF } as const;

/**
 * Colours the code of every diff below it in workers. Highlighting a turn's
 * files takes seconds of work, which would otherwise freeze the window. If
 * the workers cannot start, diffs highlight where they are drawn, as before.
 */
export function DiffWorkers({ children }: { children: ReactNode }) {
  return (
    <WorkerPoolContextProvider poolOptions={POOL} highlighterOptions={HIGHLIGHT}>
      {children}
    </WorkerPoolContextProvider>
  );
}

// How a scrolling list of diffs draws its lines. The height is that of `.diff`
// in styles.css and sizes the lines that are not drawn yet. Lines are drawn in
// batches: 100 at a time held up about half as many frames of a fast scroll as
// the default 50 in WebKitGTK, and 200 began to slow down opening a turn.
const METRICS = { ...DEFAULT_VIRTUAL_FILE_METRICS, lineHeight: 18, hunkLineCount: 100 };

// Parsed files by the text of their patch. A file whose patch is the same the
// next time it is shown (another turn, the panel reopened, a live refresh that
// touched other files) is then the same object, and its diff is not redrawn.
const parsed = new Map<string, FileDiffMetadata[]>();
const PARSED_CHARS = 24_000_000;
let parsedChars = 0;
let parsedCount = 0;

function parseFile(text: string): FileDiffMetadata[] {
  const hit = parsed.get(text);
  if (hit) {
    // Move it to the end: the Map's order is the order of last use.
    parsed.delete(text);
    parsed.set(text, hit);
    return hit;
  }
  let files: FileDiffMetadata[] = [];
  try {
    // The key lets the highlighter reuse its work for this exact patch.
    files = parsePatchFiles(text, { cacheKeyPrefix: `oak${++parsedCount}` }).flatMap((p) => p.files);
  } catch (e) {
    console.error('could not parse patch', e);
  }
  parsed.set(text, files);
  parsedChars += text.length;
  for (const old of parsed.keys()) {
    if (parsedChars <= PARSED_CHARS || old === text) break;
    parsed.delete(old);
    parsedChars -= old.length;
  }
  return files;
}

export function parsePatch(patch: string): FileDiffMetadata[] {
  if (!patch.trim()) return [];
  const files: FileDiffMetadata[] = [];
  // Lines of a diff body start with a space, a sign or a backslash, so this only matches a file's first line.
  for (let start = 0; start >= 0; ) {
    const next = patch.indexOf('\ndiff --git ', start);
    files.push(...parseFile(next < 0 ? patch.slice(start) : patch.slice(start, next + 1)));
    start = next < 0 ? -1 : next + 1;
  }
  return files;
}

/**
 * A scrolling list of diffs that draws only the lines near what is on screen.
 * The rest keep their height, so a turn of thousands of lines opens as fast
 * as a small one.
 */
export function DiffScroller(props: { className: string; children: ReactNode; onScroll?: (view: HTMLElement) => void }) {
  const { className, children, onScroll } = props;
  const [virtualizer] = useState(() => new Virtualizer());
  const ref = useCallback(
    (node: HTMLDivElement | null) => {
      if (node) {
        virtualizer.setup(node);
        // The find scrolls to its matches through the list.
        diffScroller(node, virtualizer);
      } else virtualizer.cleanUp();
    },
    [virtualizer],
  );
  return (
    <VirtualizerContext.Provider value={virtualizer}>
      <div className={className} tabIndex={-1} ref={ref} data-hints="diffs" onScroll={onScroll && ((e) => onScroll(e.currentTarget))}>
        <div>{children}</div>
      </div>
    </VirtualizerContext.Provider>
  );
}

/** A diff that fails to render must not take the timeline down with it. */
class Guard extends Component<{ fallback: ReactNode; children: ReactNode }, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  componentDidCatch(error: unknown) {
    console.error('diff render failed', error);
  }
  render() {
    return this.state.failed ? this.props.fallback : this.props.children;
  }
}

/** The part of a drawn diff this uses: marking lines as picked. */
interface Marks {
  setSelectedLines(range: SelectedLineRange | null): void;
}

export const FileDiffView = memo(function FileDiffView(props: {
  file: FileDiffMetadata;
  diffStyle?: DiffStyle;
  header?: boolean;
  /**
   * Lets lines be picked as a reference, each of which goes here: by the
   * button that shows in the gutter on the line under the pointer (press it,
   * or drag from it over more lines), or by selecting line numbers first.
   */
  onRefer?: (ref: CodeRef) => void;
}) {
  const appearance = useStore((s) => s.appearance);
  const { file, onRefer } = props;
  const diffStyle = props.diffStyle ?? 'unified';
  const header = props.header ?? false;
  const drawn = useRef<Marks | null>(null);
  const fade = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(fade.current), []);
  const opts = useMemo(() => {
    const base = options(appearance, diffStyle, header);
    if (!onRefer) return base;
    /** Take the lines of a selection, made in a split diff or a unified one. They stay marked for a moment. */
    const take = (range: SelectedLineRange, split: boolean) => {
      const ref = pick(file, range, split);
      if (!ref) return;
      onRefer(ref);
      clearTimeout(fade.current);
      fade.current = setTimeout(() => drawn.current?.setSelectedLines(null), TAKEN_MS);
    };
    return {
      ...base,
      unsafeCSS: FIND_CSS + REFER_CSS,
      enableLineSelection: true,
      enableGutterUtility: true,
      onGutterUtilityClick: (range: SelectedLineRange) => take(range, diffStyle === 'split'),
      // A selection being made is not one to take the marks off.
      onLineSelectionStart: () => clearTimeout(fade.current),
      onPostRender: (host: HTMLElement, diff: Marks, phase: string) => {
        diffDrawn(host, diff);
        const here = phase !== 'unmount';
        drawn.current = here ? diff : null;
        // The key that references a change names it as a unified diff would select it.
        const refer = (range: SelectedLineRange) => {
          diff.setSelectedLines(range);
          take(range, false);
        };
        diffRefers(host, here ? { file, refer } : null);
      },
    } as const;
  }, [appearance, diffStyle, header, file, onRefer]);
  return (
    <Guard fallback={<pre className="diff-fallback">Could not render this diff.</pre>}>
      <FileDiff fileDiff={file} options={opts} metrics={METRICS} className="diff" />
    </Guard>
  );
});

/** Every file in a unified patch, one after another. */
export const PatchView = memo(function PatchView(props: {
  patch: string;
  diffStyle?: DiffStyle;
  header?: boolean;
  onRefer?: (ref: CodeRef) => void;
}) {
  const files = useMemo(() => parsePatch(props.patch), [props.patch]);
  if (!files.length) return null;
  return (
    <>
      {files.map((f, i) => (
        <FileDiffView key={`${f.name}:${i}`} file={f} diffStyle={props.diffStyle} header={props.header} onRefer={props.onRefer} />
      ))}
    </>
  );
});

function terminated(text: string): string {
  return text === '' || text.endsWith('\n') ? text : text + '\n';
}

/** Diff of two text snippets, for edits that have not been applied yet. */
export const SnippetDiff = memo(function SnippetDiff(props: { name: string; before: string; after: string }) {
  // Snippets are fragments of a file: their line numbers and missing final
  // newline say nothing about the real file, so keep both out of the picture.
  const oldFile = useMemo(() => ({ name: props.name, contents: terminated(props.before) }), [props.name, props.before]);
  const newFile = useMemo(() => ({ name: props.name, contents: terminated(props.after) }), [props.name, props.after]);
  const appearance = useStore((s) => s.appearance);
  const opts = useMemo(() => options(appearance, 'unified', false, false), [appearance]);
  return (
    <Guard fallback={<pre className="diff-fallback">{props.after}</pre>}>
      <MultiFileDiff oldFile={oldFile} newFile={newFile} options={opts} metrics={METRICS} className="diff" />
    </Guard>
  );
});
