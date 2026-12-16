// Telling Markdown from plain text. An agent hands over text to be read as it
// is (a commit message, a mockup, a config file) in the same fields as text
// written in Markdown (a pull request body), and nothing says which it is.

/** Marks that only Markdown has. */
const SURE = [
  /^ {0,3}(```|~~~)/m, // a fenced block
  /^ {0,3}#{2,6}[ \t]+\S/m, // a heading below the first level: `# ` also opens a comment
  /^[ \t]*\|?[ \t]*:?-{3,}:?[ \t]*(\|[ \t]*:?-{3,}:?[ \t]*)+\|?[ \t]*$/m, // the rule under a table's head
  /\[[^\]\n]+\]\((https?:\/\/|mailto:|#|\.{0,2}\/)[^)\s]*\)/, // a link
  /(^|[\s(])\*\*[^\s*]([^*\n]*[^\s*])?\*\*(?=$|[\s.,;:!?)])/m, // bold, which `2**3 + 4**5` is not
];

/** Marks that code and config carry too: a comment, a YAML list, a template string. */
const LIKELY = [
  /^ {0,3}#[ \t]+\S/m, // a first-level heading
  /^[ \t]*([-*+]|\d{1,9}[.)])[ \t]+\S/m, // a list item
  /^ {0,3}>[ \t]?\S/m, // a quote
  /`[^`\n]+`/, // inline code
];

/**
 * Whether text is written in Markdown. Prose counts on any mark; text that may
 * as well be code (`strict`) only on a mark code does not have, since Markdown
 * drawn as plain text still reads and code drawn as Markdown does not.
 */
export function isMarkdown(text: string, strict = false): boolean {
  return SURE.some((mark) => mark.test(text)) || (!strict && LIKELY.some((mark) => mark.test(text)));
}
