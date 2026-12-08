/**
 * A shell colourizer for the landing page's command samples, the sibling of
 * `toml.ts` and for the same reason: the samples live in Vue components, where
 * Shiki never sees them, and a scanner for this much shell is a screenful.
 *
 * It knows what the samples use and no more: comments, quoted strings,
 * variables and command substitutions, flags, the `rozi` word and the
 * subcommand after it, and the punctuation that joins commands. The classes
 * are the TOML ones, so both read in the doc pages' night-owl colours.
 *
 * The output is inserted with `v-html`. Every input is a constant written in
 * this repository; the escaping below is what keeps that safe if one ever
 * grows a `<`.
 */

const ESCAPES: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;" };
const escape = (text: string) => text.replace(/[&<>]/g, (c) => ESCAPES[c]);
const span = (cls: string, text: string) => `<span class="${cls}">${escape(text)}</span>`;

/**
 * Strings first, so a `#` or a `$` inside single quotes is never read as
 * syntax; then a comment, which runs to the end of the line; then the rest.
 */
const TOKEN =
  /('[^']*')|("(?:[^"\\]|\\.)*")|(#.*$)|(\$\(|\$\{?[A-Za-z_][A-Za-z0-9_]*\}?)|((?<=^|\s)--?[A-Za-z][A-Za-z0-9-]*)|(\brozi\b(?:\s+--[a-z-]+\s+[A-Za-z0-9_.-]+)*\s+(?:(?:agents|record|layout|pane|skill|sessions)\s+)?[a-z][a-z-]*)|([|\\;()]|&&|\|\|)/g;

/** A double-quoted string with its variables still lit inside it. */
function quoted(text: string): string {
  const parts = text.split(/(\$\{?[A-Za-z_][A-Za-z0-9_]*\}?)/);
  return parts.map((part, i) => (i % 2 ? span("tk-num", part) : span("tk-str", part))).join("");
}

/** `rozi` in the table colour, global flags and their values as flags and
 * plain text, and the subcommand as a key. */
function command(text: string): string {
  let value = false;
  return text.replace(/(\S+)(\s*)/g, (_, word: string, space: string, offset: number) => {
    const flag = word.startsWith("-");
    const out = offset === 0 ? span("tk-table", word) : flag ? span("tk-flag", word) : value ? escape(word) : span("tk-key", word);
    value = flag;
    return out + space;
  });
}

function line(source: string): string {
  let out = "";
  let at = 0;
  for (const m of source.matchAll(TOKEN)) {
    out += escape(source.slice(at, m.index));
    const [text, single, double, comment, variable, flag, rozi] = m;
    if (single) out += span("tk-str", text);
    else if (double) out += quoted(text);
    else if (comment) out += span("tk-comment", text);
    else if (variable) out += span("tk-num", text);
    else if (flag) out += span("tk-flag", text);
    else if (rozi) out += command(text);
    else out += span("tk-punct", text);
    at = (m.index ?? 0) + text.length;
  }
  return out + escape(source.slice(at));
}

export function highlightShell(source: string): string {
  return source.split("\n").map(line).join("\n");
}
