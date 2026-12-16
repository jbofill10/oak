// References to code: lines picked in a diff, kept beside a conversation's
// draft and sent with its next prompt. The agent gets the place and the lines
// themselves, so a reference still reads when the file has moved on, or when
// the lines are ones the change took out.

import type { FileDiffMetadata, SelectedLineRange } from '@pierre/diffs';
import { baseName } from './format';

type Side = 'additions' | 'deletions';

export interface CodeRef {
  path: string;
  /**
   * What the lines are: of the file as the diff leaves it, of the file as it
   * was before, or a piece of the diff itself when both were picked.
   */
  kind: 'new' | 'old' | 'diff';
  /** The first and last line, numbered in the old file for `old` and in the new one otherwise. */
  start: number;
  end: number;
  text: string;
}

/** One line of a diff, with the row it is drawn on in a unified and in a split diff. */
interface Row {
  hunk: number;
  unified: number;
  split: number;
  /** The side of a changed line. A line that did not change is on both. */
  side: Side | null;
  /** Its number in the old and in the new file; 0 where it is not in that one. */
  old: number;
  now: number;
  text: string;
}

function rows(file: FileDiffMetadata): Row[] {
  const out: Row[] = [];
  file.hunks.forEach((hunk, at) => {
    let unified = hunk.unifiedLineStart;
    let split = hunk.splitLineStart;
    let old = hunk.deletionStart;
    let now = hunk.additionStart;
    for (const block of hunk.hunkContent) {
      if (block.type === 'context') {
        for (let i = 0; i < block.lines; i++) {
          const text = file.additionLines[block.additionLineIndex + i] ?? '';
          out.push({ hunk: at, unified: unified + i, split: split + i, side: null, old: old + i, now: now + i, text });
        }
        unified += block.lines;
        split += block.lines;
        old += block.lines;
        now += block.lines;
        continue;
      }
      const { deletions, additions } = block;
      for (let i = 0; i < deletions; i++) {
        const text = file.deletionLines[block.deletionLineIndex + i] ?? '';
        out.push({ hunk: at, unified: unified + i, split: split + i, side: 'deletions', old: old + i, now: 0, text });
      }
      for (let i = 0; i < additions; i++) {
        const text = file.additionLines[block.additionLineIndex + i] ?? '';
        // Side by side, an added line shares its row with the one it replaced.
        out.push({ hunk: at, unified: unified + deletions + i, split: split + i, side: 'additions', old: 0, now: now + i, text });
      }
      unified += deletions + additions;
      split += Math.max(deletions, additions);
      old += deletions;
      now += additions;
    }
  });
  return out;
}

/**
 * The lines a selection in a diff covers, as a reference. The selection is
 * what the diff highlighted: every row between its two ends, or with the diff
 * side by side (`split`) and both ends in one column, that column's lines.
 */
export function pick(file: FileDiffMetadata, range: SelectedLineRange, split: boolean): CodeRef | null {
  const all = rows(file);
  const at = (line: number, side: Side) =>
    all.find((r) => (side === 'deletions' ? r.side !== 'additions' && r.old === line : r.side !== 'deletions' && r.now === line));
  const side = range.side ?? 'additions';
  const endSide = range.endSide ?? side;
  const a = at(range.start, side);
  const b = at(range.end, endSide);
  if (!a || !b) return null;
  const row = (r: Row) => (split ? r.split : r.unified);
  const low = Math.min(row(a), row(b));
  const high = Math.max(row(a), row(b));
  const column = split && side === endSide ? side : null;
  const picked = all.filter((r) => row(r) >= low && row(r) <= high && (!column || !r.side || r.side === column));
  if (!picked.length) return null;

  const gone = picked.some((r) => r.side === 'deletions');
  const come = picked.some((r) => r.side === 'additions');
  // Lines that stayed and lines that went are the old file's; with lines that came too, it is a diff.
  const kind = !gone ? 'new' : !come ? 'old' : 'diff';
  const numbers = picked.map((r) => (kind === 'old' ? r.old : r.now)).filter((n) => n > 0);
  const lines: string[] = [];
  picked.forEach((r, i) => {
    // A selection across two hunks leaves out what the diff does not show between them.
    if (i > 0 && r.hunk !== picked[i - 1].hunk) lines.push('…');
    const sign = kind !== 'diff' ? '' : r.side === 'deletions' ? '-' : r.side === 'additions' ? '+' : ' ';
    lines.push(sign + r.text.replace(/\r?\n$/, ''));
  });
  return { path: file.name, kind, start: Math.min(...numbers), end: Math.max(...numbers), text: lines.join('\n') };
}

/** The run of changed lines that holds `line` of `side`, removed and added lines both, as a selection to `pick` from a unified diff. */
export function changeAt(file: FileDiffMetadata, line: number, side: Side): SelectedLineRange | null {
  for (const hunk of file.hunks) {
    let old = hunk.deletionStart;
    let now = hunk.additionStart;
    for (const block of hunk.hunkContent) {
      if (block.type === 'context') {
        old += block.lines;
        now += block.lines;
        continue;
      }
      const { deletions, additions } = block;
      const from = side === 'deletions' ? old : now;
      if (line >= from && line < from + (side === 'deletions' ? deletions : additions)) {
        return {
          start: deletions ? old : now,
          side: deletions ? 'deletions' : 'additions',
          end: additions ? now + additions - 1 : old + deletions - 1,
          endSide: additions ? 'additions' : 'deletions',
        };
      }
      old += deletions;
      now += additions;
    }
  }
  return null;
}

/** Whether two references are to the same lines. */
export function sameRef(a: CodeRef, b: CodeRef): boolean {
  return a.path === b.path && a.kind === b.kind && a.start === b.start && a.end === b.end && a.text === b.text;
}

function span(ref: CodeRef): string {
  return ref.start === ref.end ? String(ref.start) : `${ref.start}-${ref.end}`;
}

/** What tells apart lines that are not simply the file's own. */
const NOTE: Record<CodeRef['kind'], string> = { new: '', old: 'before the change', diff: 'the change' };

/** A reference in a few words: the file's name and the lines. */
export function refLabel(ref: CodeRef): string {
  return `${baseName(ref.path)}:${span(ref)}`;
}

export function refNote(ref: CodeRef): string {
  return NOTE[ref.kind];
}

/** How much of its lines a reference's tooltip shows. */
const PEEK = 14;

/** A reference in full, for a tooltip: the whole path, the lines, and how they start. */
export function refTitle(ref: CodeRef): string {
  const lines = ref.text.split('\n');
  const more = lines.length - PEEK;
  const text = more > 0 ? `${lines.slice(0, PEEK).join('\n')}\n… ${more} more ${more === 1 ? 'line' : 'lines'}` : ref.text;
  return `${ref.path}:${span(ref)}${ref.kind === 'new' ? '' : ` (${NOTE[ref.kind]})`}\n\n${text}`;
}

/** What a fenced block of this file is marked as: its extension, which is also what most highlighters go by. */
function language(path: string): string {
  return /\.([A-Za-z0-9]+)$/.exec(baseName(path))?.[1] ?? '';
}

function block(ref: CodeRef): string {
  // A fence longer than any run of backticks inside it.
  const ticks = Math.max(3, ...(ref.text.match(/`+/g) ?? []).map((run) => run.length + 1));
  const fence = '`'.repeat(ticks);
  const what = ref.kind === 'new' ? '' : ref.kind === 'old' ? ' (as it was before the change)' : ' (the change, as a diff)';
  return `${ref.path}:${span(ref)}${what}\n${fence}${ref.kind === 'diff' ? 'diff' : language(ref.path)}\n${ref.text}\n${fence}`;
}

/** A prompt with its references under it, each as the place and the lines. */
export function withRefs(text: string, refs: CodeRef[]): string {
  return [text, ...refs.map(block)].filter(Boolean).join('\n\n');
}

// ---- the diffs on the page -------------------------------------------------

/** A diff that takes references: what it shows, and where a reference picked in it goes. */
interface Referable {
  file: FileDiffMetadata;
  /** Take the lines of `range`, a selection in a unified diff, and show them picked for a moment. */
  refer: (range: SelectedLineRange) => void;
}

/** Each such diff on the page, by the element it draws in. */
const referable = new WeakMap<Element, Referable>();

/** A diff that takes references drew, or with `null` went away. */
export function diffRefers(host: Element, entry: Referable | null) {
  if (entry) referable.set(host, entry);
  else referable.delete(host);
}

/**
 * Reference the whole change that `line`, a drawn changed line of a diff or
 * its number in the gutter, is part of. False when its diff takes none.
 */
export function referChange(line: HTMLElement): boolean {
  const root = line.getRootNode();
  const entry = root instanceof ShadowRoot ? referable.get(root.host) : undefined;
  const number = Number(line.dataset.line ?? line.dataset.columnNumber);
  if (!entry || !number) return false;
  const range = changeAt(entry.file, number, line.dataset.lineType === 'change-deletion' ? 'deletions' : 'additions');
  if (!range) return false;
  entry.refer(range);
  return true;
}
