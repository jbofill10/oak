// Reads JSON that is still being written: what a tool call holds so far,
// while the model has not finished writing it.

const SPACE = new Set([' ', '\n', '\t', '\r']);
/** What ends a number or a word. */
const ENDS = new Set([' ', '\n', '\t', '\r', ',', ']', '}']);

function parse(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

/**
 * The value `text` spells as far as it goes. A string cut short is read up
 * to the cut, unless it belongs to a key of the outermost object that `whole`
 * names: a path half written reads as another path. A key with no value yet,
 * and a number or a word that may still grow, are left out. Undefined while
 * there is nothing to read.
 */
export function partialJson(text: string, whole?: Set<string>): unknown {
  const open: string[] = [];
  /** The key of the outermost object that is being given its value. */
  let key = '';
  const closers = () => open.map((c) => (c === '{' ? '}' : ']')).reverse().join('');
  // An object's next piece. An array, and the text itself, only hold values.
  let want: 'key' | 'value' | 'other' = 'value';
  // The longest stretch of the text that is sound once closed, and what closes it.
  let sound = -1;
  let close = '';
  const ended = (at: number) => {
    sound = at;
    close = closers();
    want = 'other';
  };
  const n = text.length;
  let i = 0;
  while (i < n) {
    const c = text[i];
    if (SPACE.has(c)) {
      i++;
    } else if (c === '"') {
      let j = i + 1;
      let escape = -1;
      while (j < n && text[j] !== '"') {
        if (text[j] === '\\') {
          escape = j;
          j += 2;
        } else j++;
      }
      if (j >= n) {
        if (want !== 'value' || (open.length === 1 && whole?.has(key))) break;
        // Cut short, perhaps inside an escape: `\` alone, or `\u` with digits to come.
        const half = escape >= 0 && (j > n || (text[escape + 1] === 'u' && n - escape < 6));
        const read = parse(text.slice(0, half ? escape : n) + '"' + closers());
        if (read !== undefined) return read;
        break;
      }
      if (want === 'key') {
        if (open.length === 1) key = text.slice(i + 1, j);
        want = 'other';
      } else ended(j + 1);
      i = j + 1;
    } else if (c === '{' || c === '[') {
      open.push(c);
      i++;
      ended(i);
      want = c === '{' ? 'key' : 'value';
    } else if (c === '}' || c === ']') {
      open.pop();
      i++;
      ended(i);
    } else if (c === ':') {
      want = 'value';
      i++;
    } else if (c === ',') {
      want = open[open.length - 1] === '{' ? 'key' : 'value';
      i++;
    } else {
      let j = i;
      while (j < n && !ENDS.has(text[j])) j++;
      if (j >= n) break;
      i = j;
      ended(i);
    }
  }
  return sound < 0 ? undefined : parse(text.slice(0, sound) + close);
}
