// Reading a shell command line far enough for the hooks to judge what it runs.

export interface Word {
  text: string;
  /** Command substitutions found inside the word ($(...) or backticks), parsed separately. */
  subs: string[];
}

export type Tok = { kind: "word"; word: Word } | { kind: "op"; op: string };

export class ParseError extends Error {}

/** Splits a command line into words and operators, following quotes, escapes and substitutions. */
export function tokenize(src: string): Tok[] {
  const toks: Tok[] = [];
  let i = 0;
  let cur: Word | undefined;
  const pendingHeredocs: { delim: string; strip: boolean }[] = [];
  const push = () => {
    if (cur) toks.push({ kind: "word", word: cur });
    cur = undefined;
  };
  const word = () => (cur ??= { text: "", subs: [] });

  const readSubst = (open: string, close: string): string => {
    // i points just after the opening; returns the inner text with nesting handled.
    let depth = 1;
    const start = i;
    while (i < src.length) {
      const c = src[i];
      if (c === "\\") {
        i += 2;
        continue;
      }
      if (c === "'" && open === "(") {
        const end = src.indexOf("'", i + 1);
        if (end === -1) throw new ParseError("unterminated quote");
        i = end + 1;
        continue;
      }
      if (open === "(" && c === "(") depth++;
      else if (c === close) {
        depth--;
        if (depth === 0) {
          const inner = src.slice(start, i);
          i++;
          return inner;
        }
      }
      i++;
    }
    throw new ParseError("unterminated substitution");
  };

  while (i < src.length) {
    const c = src[i];
    if (c === "\n") {
      push();
      toks.push({ kind: "op", op: ";" });
      i++;
      // Heredoc bodies follow the line that opened them: skip to each delimiter line.
      for (const h of pendingHeredocs.splice(0)) {
        for (;;) {
          const nl = src.indexOf("\n", i);
          const line = src.slice(i, nl === -1 ? src.length : nl);
          i = nl === -1 ? src.length : nl + 1;
          if ((h.strip ? line.replace(/^\t+/, "") : line).trim() === h.delim) break;
          if (nl === -1) break;
        }
      }
      continue;
    }
    if (c === " " || c === "\t" || c === "\r") {
      push();
      i++;
      continue;
    }
    if (c === "#" && !cur) {
      while (i < src.length && src[i] !== "\n") i++;
      continue;
    }
    if (c === "\\") {
      if (i + 1 < src.length && src[i + 1] !== "\n") word().text += src[i + 1];
      i += 2;
      continue;
    }
    if (c === "'") {
      const end = src.indexOf("'", i + 1);
      if (end === -1) throw new ParseError("unterminated quote");
      word().text += src.slice(i + 1, end);
      i = end + 1;
      continue;
    }
    if (c === '"') {
      const w = word();
      i++;
      for (;;) {
        if (i >= src.length) throw new ParseError("unterminated quote");
        const d = src[i];
        if (d === '"') {
          i++;
          break;
        }
        if (d === "\\" && i + 1 < src.length) {
          // Inside double quotes a backslash only escapes $ ` " \ and a newline.
          const n = src[i + 1];
          w.text += '$`"\\\n'.includes(n) ? n : d + n;
          i += 2;
          continue;
        }
        if (d === "$" && src[i + 1] === "(") {
          i += 2;
          w.subs.push(readSubst("(", ")"));
          continue;
        }
        if (d === "`") {
          i++;
          w.subs.push(readSubst("`", "`"));
          continue;
        }
        w.text += d;
        i++;
      }
      continue;
    }
    if (c === "$" && src[i + 1] === "(") {
      i += 2;
      word().subs.push(readSubst("(", ")"));
      continue;
    }
    if (c === "`") {
      i++;
      word().subs.push(readSubst("`", "`"));
      continue;
    }
    if (c === "<" && src[i + 1] === "<" && src[i + 2] !== "<") {
      push();
      i += 2;
      const strip = src[i] === "-";
      if (strip) i++;
      while (src[i] === " ") i++;
      const m = /^(['"]?)([A-Za-z0-9_\-.]+)\1/.exec(src.slice(i));
      if (m) {
        pendingHeredocs.push({ delim: m[2], strip });
        i += m[0].length;
      }
      continue;
    }
    const two = src.slice(i, i + 2);
    if (two === "&&" || two === "||" || two === ";;") {
      push();
      toks.push({ kind: "op", op: two });
      i += 2;
      continue;
    }
    if (c === "&" && (src[i + 1] === ">" || src[i - 1] === ">")) {
      // &> and >& are redirections, not backgrounding.
      word().text += c;
      i++;
      continue;
    }
    if (c === ";" || c === "|" || c === "&" || c === "(" || c === ")" || c === "{" || c === "}") {
      if ((c === "{" || c === "}") && cur) {
        word().text += c;
        i++;
        continue;
      }
      push();
      toks.push({ kind: "op", op: c });
      i++;
      continue;
    }
    word().text += c;
    i++;
  }
  push();
  return toks;
}
