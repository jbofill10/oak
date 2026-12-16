import type { FileChange, Hunk, ToolEdit } from '../types';

/** Path relative to the session directory, or ~-relative, whichever is shorter to read. */
export function relPath(path: string | undefined, cwd?: string, home?: string): string {
  if (!path) return '';
  cwd = cwd && cwd.length > 1 ? cwd.replace(/\/+$/, '') : cwd;
  if (cwd && (path === cwd || path.startsWith(cwd + '/'))) return path.slice(cwd.length + 1) || '.';
  if (home && (path === home || path.startsWith(home + '/'))) return '~' + path.slice(home.length);
  return path;
}

export function baseName(path: string): string {
  const i = path.lastIndexOf('/');
  return i >= 0 ? path.slice(i + 1) : path;
}

export function dirName(path: string): string {
  const i = path.lastIndexOf('/');
  return i >= 0 ? path.slice(0, i + 1) : '';
}

export function timeAgo(ts: number, now = Date.now()): string {
  const s = Math.max(0, Math.round((now - ts) / 1000));
  if (s < 45) return 'now';
  if (s < 3600) return `${Math.round(s / 60)}m`;
  if (s < 86400) return `${Math.round(s / 3600)}h`;
  if (s < 86400 * 30) return `${Math.round(s / 86400)}d`;
  return new Date(ts).toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

export function duration(ms: number | undefined): string {
  if (ms === undefined) return '';
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  return s % 60 ? `${m}m ${s % 60}s` : `${m}m`;
}

export function compact(n: number): string {
  if (n < 1000) return String(n);
  if (n < 1_000_000) return `${(n / 1000).toFixed(n < 10_000 ? 1 : 0)}k`;
  return `${(n / 1_000_000).toFixed(n % 1_000_000 === 0 ? 0 : 1)}M`;
}

export function countHunks(hunks: Hunk[]): { add: number; del: number } {
  let add = 0;
  let del = 0;
  for (const h of hunks) {
    for (const line of h.lines) {
      if (line[0] === '+') add++;
      else if (line[0] === '-') del++;
    }
  }
  return { add, del };
}

export function countLines(text: string | undefined): number {
  if (!text) return 0;
  const n = text.split('\n').length;
  return text.endsWith('\n') ? n - 1 : n;
}

/** Unified patch for one Codex file change. Its diff is hunks, or raw content for whole files. */
export function changePatch(change: FileChange, displayPath: string): string {
  const type = change.kind?.type ?? 'update';
  const diff = change.diff ?? '';
  let head = `diff --git a/${displayPath} b/${displayPath}\n`;
  if (type === 'add') head += `new file mode 100644\n--- /dev/null\n+++ b/${displayPath}\n`;
  else if (type === 'delete') head += `deleted file mode 100644\n--- a/${displayPath}\n+++ /dev/null\n`;
  else head += `--- a/${displayPath}\n+++ b/${displayPath}\n`;
  if (/^@@ /m.test(diff)) return head + (diff.endsWith('\n') ? diff : diff + '\n');
  const body = diff.replace(/\n$/, '');
  const lines = body === '' ? [] : body.split('\n');
  if (!lines.length) return '';
  const sign = type === 'delete' ? '-' : '+';
  const range = type === 'delete' ? `-1,${lines.length} +0,0` : `-0,0 +1,${lines.length}`;
  return head + `@@ ${range} @@\n` + lines.map((l) => sign + l).join('\n') + '\n';
}

/** Added and removed line counts in unified diff text. */
export function countDiff(diff: string): { add: number; del: number } {
  let add = 0;
  let del = 0;
  for (const line of diff.split('\n')) {
    if (line.startsWith('+') && !line.startsWith('+++')) add++;
    else if (line.startsWith('-') && !line.startsWith('---')) del++;
  }
  return { add, del };
}

/** Unified patch for a tool-reported edit, in the shape git prints. */
export function editPatch(edit: ToolEdit, displayPath: string): string {
  if (edit.change) return changePatch(edit.change, displayPath);
  const head = `diff --git a/${displayPath} b/${displayPath}\n`;
  if (edit.created || !edit.hunks.length) {
    const body = (edit.content ?? '').replace(/\n$/, '');
    const lines = body === '' ? [] : body.split('\n');
    if (!lines.length) return '';
    return (
      head +
      `new file mode 100644\n--- /dev/null\n+++ b/${displayPath}\n@@ -0,0 +1,${lines.length} @@\n` +
      lines.map((l) => '+' + l).join('\n') +
      '\n'
    );
  }
  let out = head + `--- a/${displayPath}\n+++ b/${displayPath}\n`;
  for (const h of edit.hunks) {
    out += `@@ -${h.oldStart},${h.oldLines} +${h.newStart},${h.newLines} @@\n${h.lines.join('\n')}\n`;
  }
  return out;
}

/** Flatten tool_result content (string or content blocks) to text. */
export function resultText(result: unknown): string {
  if (typeof result === 'string') return result;
  if (Array.isArray(result)) {
    return result
      .map((b) => (b && typeof b === 'object' && (b as any).type === 'text' ? (b as any).text : ''))
      .filter(Boolean)
      .join('\n');
  }
  return '';
}

export function resultImages(result: unknown): string[] {
  if (!Array.isArray(result)) return [];
  const out: string[] = [];
  for (const b of result) {
    const src = (b as any)?.source;
    if ((b as any)?.type === 'image' && src?.type === 'base64') out.push(`data:${src.media_type};base64,${src.data}`);
  }
  return out;
}
