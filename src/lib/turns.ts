import type { FileStat, Turn, View } from '../types';
import { changePatch, countDiff, countHunks, countLines, relPath } from './format';

/** Files a turn touched: from git snapshots when available, else from tool results. */
export function turnFiles(turn: Turn, cwd?: string): FileStat[] {
  if (turn.files) return turn.files;
  const byPath = new Map<string, FileStat>();
  for (const edit of turn.edits) {
    const path = relPath(edit.path, cwd);
    const prev = byPath.get(path);
    const { add, del } = edit.change
      ? countDiff(changePatch(edit.change, path))
      : edit.hunks.length
        ? countHunks(edit.hunks)
        : { add: countLines(edit.content), del: 0 };
    if (prev) {
      prev.additions += add;
      prev.deletions += del;
    } else {
      byPath.set(path, {
        path,
        old_path: null,
        status: edit.created ? 'added' : 'modified',
        additions: add,
        deletions: del,
        binary: false,
      });
    }
  }
  return [...byPath.values()];
}

/** Total files changed across a session, for the header button. */
export function changedCount(view: View, cwd: string): number {
  const paths = new Set<string>();
  for (const t of view.turns) for (const f of turnFiles(t, cwd)) paths.add(f.path);
  return paths.size;
}
