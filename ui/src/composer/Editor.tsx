// The composer's editor: Lexical in plain-text mode, holding Markdown source.
// Bold, italic, inline code and strikethrough wrap the selection in Markdown markers; Backspace
// between an empty marker pair removes both markers; undo history is per draft (the editor is
// keyed by chat, so each chat gets its own history).

import { useCallback, useEffect, useImperativeHandle, useRef, useState, type ReactNode, type Ref } from 'react';
import { LexicalComposer } from '@lexical/react/LexicalComposer';
import { PlainTextPlugin } from '@lexical/react/LexicalPlainTextPlugin';
import { ContentEditable } from '@lexical/react/LexicalContentEditable';
import { HistoryPlugin } from '@lexical/react/LexicalHistoryPlugin';
import { OnChangePlugin } from '@lexical/react/LexicalOnChangePlugin';
import { LexicalErrorBoundary } from '@lexical/react/LexicalErrorBoundary';
import { useLexicalComposerContext } from '@lexical/react/LexicalComposerContext';
import {
  $createLineBreakNode,
  $createParagraphNode,
  $createTextNode,
  $getRoot,
  $getSelection,
  $isLineBreakNode,
  $isTabNode,
  $createTabNode,
  $isRangeSelection,
  $isTextNode,
  $setSelection,
  $createRangeSelection,
  ParagraphNode,
  TextNode,
  LineBreakNode,
  type LexicalNode,
  COMMAND_PRIORITY_HIGH,
  INSERT_LINE_BREAK_COMMAND,
  KEY_DOWN_COMMAND,
  PASTE_COMMAND,
  type EditorState,
  type LexicalEditor,
} from 'lexical';
import { Composition } from './composition.ts';
import { withTyped } from './drafts.ts';
import { wrapMarker, liveRuns } from './markup.ts';

/** Writes made while an input method holds unfinished words land once they are final (composition.ts). */
export interface EditorHandle {
  getText(): string;
  setText(text: string): void;
  focus(): void;
  /** True when the caret is collapsed at the very end of the draft. */
  caretAtEnd(): boolean;
  /** The caret's place in the draft, in characters; null when text is selected or nothing is. */
  caretOffset(): number | null;
  /** Replace the draft and put the caret `caret` characters in. */
  setTextAt(text: string, caret: number): void;
  /** The words `sent` have gone from the start of the box; what was typed after them stays. */
  dropSent(sent: string): void;
  /** Insert text at the caret (replacing a selection), as a paste would. */
  insert(text: string): void;
  /** True while an input method holds unfinished words in the box. */
  composing(): boolean;
}

export interface EditorProps {
  initialText: string;
  placeholder: string;
  onChange: (text: string) => void;
  /** Called first on every key; return true to swallow the key. */
  onKey: (e: KeyboardEvent, text: string) => boolean;
  handle: Ref<EditorHandle>;
  /** Muted text drawn straight after the draft's end, while the caret sits there. */
  ghost?: { base: string; completion: string } | null;
  /** Names of the commands and skills the CLI knows; a draft that starts with one shows it as a chip. */
  commands?: ReadonlySet<string>;
  /**
   * Called first on a paste. Return a string to insert in place of what was pasted, `true` when
   * the paste is dealt with, or null to let the editor paste as usual.
   */
  onPaste?: (data: DataTransfer) => string | true | null;
  /** Drawn inside the editor box, over its bottom right corner (the autocomplete marker). */
  trailing?: ReactNode;
  /** Live dictation's sentence in progress: drawn after the draft's end, in its own style, until it settles. */
  provisional?: string | null;
  /** False makes the draft read-only (a chat on a device that cannot take a message now). */
  editable?: boolean;
}

/** Follows the `editable` prop. */
function Editable({ on }: { on: boolean }) {
  const [editor] = useLexicalComposerContext();
  useEffect(() => {
    editor.setEditable(on);
  }, [editor, on]);
  return null;
}

/** Drafts longer than this are drawn plain: styling re-reads the whole draft on every key. */
const STYLE_LIMIT = 20_000;

type Piece = { br: true } | { br?: false; tab?: boolean; text: string; style: string };

const desiredPieces = (text: string, commands?: ReadonlySet<string>): Piece[] => {
  const out: Piece[] = [];
  const lines = text.length > STYLE_LIMIT ? text.split('\n').map((t) => (t ? [{ text: t, style: '' }] : [])) : liveRuns(text, commands);
  lines.forEach((runs, i) => {
    if (i > 0) out.push({ br: true });
    for (const r of runs) {
      // A tab is its own node, so the editor keeps handling it as a tab.
      r.text.split(/(\t)/).forEach((part) => part && out.push({ text: part, style: r.style, tab: part === '\t' }));
    }
  });
  return out;
};

/** The caret offset of `point` inside `p`, counting a line break as one character. */
function offsetIn(p: ParagraphNode, nodeKey: string, offset: number, isElement: boolean): number | null {
  let n = 0;
  const kids = p.getChildren();
  if (isElement) {
    if (nodeKey !== p.getKey()) return null;
    for (let i = 0; i < Math.min(offset, kids.length); i++) n += kids[i]!.getTextContentSize();
    return n;
  }
  for (const k of kids) {
    if (k.getKey() === nodeKey) return n + offset;
    n += k.getTextContentSize();
  }
  return null;
}

/**
 * Keeps one paragraph's children split into the runs the live styling wants. Only the nodes
 * and their styles change; the characters (and so the draft) do not, and the selection is put back
 * at the same character offsets.
 */
function restyle(p: ParagraphNode, commands?: ReadonlySet<string>) {
  const want = desiredPieces(p.getTextContent(), commands);
  const have = p.getChildren();
  const same =
    have.length === want.length &&
    have.every((k, i) => {
      const w = want[i]!;
      if (w.br) return $isLineBreakNode(k);
      if (!$isTextNode(k) || k.getTextContent() !== w.text || k.getStyle() !== w.style) return false;
      return w.tab ? $isTabNode(k) : !$isTabNode(k) && k.getMode() === 'normal';
    });
  if (same) return;

  const sel = $getSelection();
  let anchor: number | null = null;
  let focus: number | null = null;
  if ($isRangeSelection(sel)) {
    anchor = offsetIn(p, sel.anchor.key, sel.anchor.offset, sel.anchor.type === 'element');
    focus = offsetIn(p, sel.focus.key, sel.focus.offset, sel.focus.type === 'element');
  }

  const made: LexicalNode[] = want.map((w) => {
    if (w.br) return $createLineBreakNode();
    const t = w.tab ? $createTabNode() : $createTextNode(w.text);
    if (w.style) t.setStyle(w.style);
    return t;
  });
  p.clear();
  p.append(...made);

  if (anchor !== null && focus !== null) {
    const point = (off: number) => {
      let n = 0;
      for (let i = 0; i < made.length; i++) {
        const k = made[i]!;
        const size = k.getTextContentSize();
        if ($isTextNode(k) && off <= n + size) return { key: k.getKey(), offset: off - n, type: 'text' as const };
        if (!$isTextNode(k) && off === n) return { key: p.getKey(), offset: i, type: 'element' as const };
        n += size;
      }
      return { key: p.getKey(), offset: made.length, type: 'element' as const };
    };
    const next = $createRangeSelection();
    const a = point(anchor);
    const f = point(focus);
    next.anchor.set(a.key, a.offset, a.type);
    next.focus.set(f.key, f.offset, f.type);
    $setSelection(next);
  }
}

function $setText(text: string) {
  const root = $getRoot();
  root.clear();
  const p = $createParagraphNode();
  text.split('\n').forEach((line, i) => {
    if (i > 0) p.append($createLineBreakNode());
    if (line) p.append($createTextNode(line));
  });
  root.append(p);
  p.selectEnd();
}

/** The caret's character offset in the draft (one paragraph holds the whole draft). */
function caretOffset(): number | null {
  const sel = $getSelection();
  if (!$isRangeSelection(sel) || !sel.isCollapsed()) return null;
  const p = $getRoot().getFirstChild();
  if (!(p instanceof ParagraphNode)) return null;
  return offsetIn(p, sel.anchor.key, sel.anchor.offset, sel.anchor.type === 'element');
}

/** Replace the draft and put the caret `caret` characters in. */
function $setTextAt(text: string, caret: number) {
  $setText(text);
  const p = $getRoot().getFirstChild();
  if (!(p instanceof ParagraphNode)) return;
  let left = Math.max(0, Math.min(caret, text.length));
  const kids = p.getChildren();
  for (let i = 0; i < kids.length; i++) {
    const k = kids[i]!;
    const size = k.getTextContentSize();
    if ($isTextNode(k) && left <= size) {
      k.select(left, left);
      return;
    }
    if (!$isTextNode(k) && left === 0) {
      p.select(i, i);
      return;
    }
    left -= size;
  }
  p.selectEnd();
}

function $insertRaw(text: string) {
  let sel = $getSelection();
  if (!$isRangeSelection(sel)) {
    $getRoot().selectEnd();
    sel = $getSelection();
  }
  if ($isRangeSelection(sel)) sel.insertRawText(text);
}

function caretAtEnd(): boolean {
  const sel = $getSelection();
  if (!$isRangeSelection(sel) || !sel.isCollapsed()) return false;
  const last = $getRoot().getLastDescendant();
  if (!last) return true;
  if ($isTextNode(last)) return sel.anchor.key === last.getKey() && sel.anchor.offset === last.getTextContentSize();
  const parent = last.getParent();
  return Boolean(parent) && sel.anchor.type === 'element' && sel.anchor.key === parent!.getKey() && sel.anchor.offset === parent!.getChildrenSize();
}

function Bridge({ onKey, handle, onPaste, composition }: Pick<EditorProps, 'onKey' | 'handle' | 'onPaste'> & { composition: Composition }) {
  const [editor] = useLexicalComposerContext();

  useImperativeHandle(handle, () => {
    const getText = () => editor.getEditorState().read(() => $getRoot().getTextContent());
    const replace = (text: string, caret?: number) => {
      const base = getText();
      composition.whenClosed(() => {
        const next = withTyped(base, text, getText());
        editor.update(() => (caret === undefined || next !== text ? $setText(next) : $setTextAt(next, caret)));
      });
    };
    return {
      getText,
      setText: (text: string) => replace(text),
      focus: () => composition.whenClosed(() => editor.focus()),
      caretAtEnd: () => editor.getEditorState().read(() => caretAtEnd()),
      caretOffset: () => editor.getEditorState().read(() => caretOffset()),
      setTextAt: replace,
      dropSent: (sent: string) =>
        composition.whenClosed(() => {
          const now = getText();
          const rest = withTyped(sent, '', now);
          if (rest !== now) editor.update(() => $setText(rest));
        }),
      insert: (text: string) => composition.whenClosed(() => editor.update(() => $insertRaw(text))),
      composing: () => composition.isOpen(),
    };
  }, [editor, composition]);

  useEffect(
    () =>
      editor.registerCommand(
        KEY_DOWN_COMMAND,
        (e: KeyboardEvent) => {
          const text = editor.getEditorState().read(() => $getRoot().getTextContent());
          if (onKey(e, text)) {
            e.preventDefault();
            return true;
          }
          return markupKey(editor, e);
        },
        COMMAND_PRIORITY_HIGH,
      ),
    [editor, onKey],
  );

  // The editor gives no key command while words are open, so their Enter comes from here.
  const pressed = useRef(onKey);
  pressed.current = onKey;
  useEffect(() => {
    let detach: (() => void) | null = null;
    const off = editor.registerRootListener((root) => {
      detach?.();
      detach =
        root &&
        composition.attach(root, (e) => {
          if (pressed.current(e, editor.read(() => $getRoot().getTextContent()))) return;
          composition.whenClosed(() => editor.dispatchCommand(INSERT_LINE_BREAK_COMMAND, false));
        });
    });
    return () => {
      off();
      detach?.();
    };
  }, [editor, composition]);

  useEffect(
    () =>
      editor.registerCommand(
        PASTE_COMMAND,
        (e) => {
          const data = 'clipboardData' in e ? e.clipboardData : null;
          const r = data ? onPaste?.(data) : null;
          if (r === null || r === undefined) return false;
          e.preventDefault();
          if (typeof r === 'string') composition.whenClosed(() => editor.update(() => $insertRaw(r)));
          return true;
        },
        COMMAND_PRIORITY_HIGH,
      ),
    [editor, onPaste, composition],
  );
  return null;
}

/** Live styling for the editor's paragraphs. */
function LiveStyle({ commands, composition }: { commands?: ReadonlySet<string>; composition: Composition }) {
  const [editor] = useLexicalComposerContext();
  const known = useRef(commands);
  known.current = commands;
  // Styles the whole draft; merged into the last undo step so it is not one of its own.
  const restyleAll = useCallback(() => {
    editor.update(() => $getRoot().getChildren().forEach((c) => c instanceof ParagraphNode && restyle(c, known.current)), { tag: 'history-merge' });
  }, [editor]);
  useEffect(() => {
    // Element transforms only fire for an element marked dirty itself, and typing marks only
    // the text node, so the text and line-break transforms find the paragraph.
    const run = (n: LexicalNode) => {
      const p = n instanceof ParagraphNode ? n : n.getParent();
      if (!(p instanceof ParagraphNode)) return;
      if (composition.isOpen()) composition.whenClosed(restyleAll);
      else restyle(p, known.current);
    };
    const off = [
      editor.registerNodeTransform(TextNode, run),
      editor.registerNodeTransform(LineBreakNode, run),
      editor.registerNodeTransform(ParagraphNode, run),
    ];
    return () => off.forEach((f) => f());
  }, [editor, composition, restyleAll]);
  // A new command list restyles the draft.
  useEffect(() => composition.whenClosed(restyleAll), [composition, restyleAll, commands]);
  return null;
}

/**
 * The completion, drawn after the draft: an invisible copy of the draft in the same styles
 * (so line wrapping matches) followed by the muted suggestion. It follows the editor's scroll.
 */
function Ghost({ ghost }: { ghost: NonNullable<EditorProps['ghost']> }) {
  const [editor] = useLexicalComposerContext();
  const [atEnd, setAtEnd] = useState(false);
  const [top, setTop] = useState(0);
  useEffect(() => {
    const check = () => setAtEnd(editor.getEditorState().read(() => caretAtEnd()));
    check();
    return editor.registerUpdateListener(check);
  }, [editor]);
  useEffect(() => {
    const root = editor.getRootElement();
    if (!root) return;
    const sync = () => setTop(root.scrollTop);
    sync();
    root.addEventListener('scroll', sync);
    return () => root.removeEventListener('scroll', sync);
  }, [editor, ghost]);
  if (!atEnd) return null;
  const lines: ReactNode[] = liveRuns(ghost.base).map((runs, i) => (
    <span key={i}>
      {i > 0 && '\n'}
      {runs.map((r, j) => (
        <span key={j} style={cssOf(r.style)}>
          {r.text}
        </span>
      ))}
    </span>
  ));
  return (
    <div className="editor-ghost" aria-hidden="true" data-testid="autocomplete-ghost">
      <div className="editor-ghost-text" style={{ transform: `translateY(${-top}px)` }}>
        <span className="editor-ghost-copy">{lines}</span>
        <span className="editor-ghost-completion">{ghost.completion}</span>
        <kbd>Tab</kbd>
      </div>
    </div>
  );
}

/**
 * Live dictation's sentence in progress: like the ghost, an invisible copy of the draft keeps the
 * wrapping true, and the provisional words follow it in their own style. They settle into the
 * draft (through the mic button) as each sentence finishes, so this only ever holds the tail.
 */
function Provisional({ text }: { text: string }) {
  const [editor] = useLexicalComposerContext();
  const [atEnd, setAtEnd] = useState(false);
  const [top, setTop] = useState(0);
  const [draft, setDraft] = useState('');
  useEffect(() => {
    const check = () => {
      const s = editor.getEditorState().read(() => ({ text: $getRoot().getTextContent(), end: caretAtEnd() }));
      setDraft(s.text);
      setAtEnd(s.end);
    };
    check();
    return editor.registerUpdateListener(check);
  }, [editor]);
  useEffect(() => {
    const root = editor.getRootElement();
    if (!root) return;
    const sync = () => setTop(root.scrollTop);
    sync();
    root.addEventListener('scroll', sync);
    return () => root.removeEventListener('scroll', sync);
  }, [editor, text]);
  if (!atEnd) return null;
  const lines: ReactNode[] = liveRuns(draft).map((runs, i) => (
    <span key={i}>
      {i > 0 && '\n'}
      {runs.map((r, j) => (
        <span key={j} style={cssOf(r.style)}>
          {r.text}
        </span>
      ))}
    </span>
  ));
  return (
    <div className="editor-ghost" aria-hidden="true" data-testid="dictation-live">
      <div className="editor-ghost-text" style={{ transform: `translateY(${-top}px)` }}>
        <span className="editor-ghost-copy">{lines}</span>
        <span className="editor-provisional"> {text}</span>
      </div>
    </div>
  );
}

/** An inline style string as a React style object. */
function cssOf(style: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const decl of style.split(';')) {
    const i = decl.indexOf(':');
    if (i > 0) out[decl.slice(0, i).trim().replace(/-([a-z])/g, (_, c: string) => c.toUpperCase())] = decl.slice(i + 1).trim();
  }
  return out;
}

const MARKERS: Array<{ key: string; shift?: boolean; marker: string }> = [
  { key: 'b', marker: '**' },
  { key: 'b', shift: true, marker: '**' },
  { key: 'i', marker: '*' },
  { key: 'e', marker: '`' },
  { key: 'x', shift: true, marker: '~~' },
];

function markupKey(editor: LexicalEditor, e: KeyboardEvent): boolean {
  const mod = e.ctrlKey || e.metaKey;
  if (mod && !e.altKey) {
    const m = MARKERS.find((x) => x.key === e.key.toLowerCase() && Boolean(x.shift) === e.shiftKey);
    if (!m) return false;
    e.preventDefault();
    editor.update(() => {
      const sel = $getSelection();
      if (!$isRangeSelection(sel)) return;
      const { text, caretBack } = wrapMarker(sel.getTextContent(), m.marker);
      sel.insertText(text);
      for (let i = 0; i < caretBack; i++) sel.modify('move', true, 'character');
    });
    return true;
  }
  if (e.key === 'Backspace' && !mod && !e.altKey && !e.shiftKey) {
    let handled = false;
    editor.update(() => {
      const sel = $getSelection();
      if (!$isRangeSelection(sel) || !sel.isCollapsed()) return;
      const node = sel.anchor.getNode();
      if (!$isTextNode(node)) return;
      const off = sel.anchor.offset;
      const t = node.getTextContent();
      for (const marker of ['**', '~~', '*', '`']) {
        if (t.slice(off - marker.length, off) === marker && t.slice(off, off + marker.length) === marker) {
          node.setTextContent(t.slice(0, off - marker.length) + t.slice(off + marker.length));
          node.select(off - marker.length, off - marker.length);
          handled = true;
          return;
        }
      }
    });
    if (handled) e.preventDefault();
    return handled;
  }
  return false;
}

export function Editor({ initialText, placeholder, onChange, onKey, handle, ghost, commands, onPaste, trailing, provisional, editable = true }: EditorProps) {
  const [composition] = useState(() => new Composition());
  const config = {
    namespace: 'helm-composer',
    onError: (e: Error) => console.error(e),
    editorState: () => {
      $setText(initialText);
      // Styled before the first paint and before history starts, so Undo never lands on unstyled text.
      $getRoot().getChildren().forEach((c) => c instanceof ParagraphNode && restyle(c, commands));
    },
    theme: { paragraph: 'composer-p' },
  };
  return (
    <LexicalComposer initialConfig={config}>
      <div className="editor">
        <PlainTextPlugin
          contentEditable={<ContentEditable className="editor-input" data-testid="composer" aria-label="Message" />}
          placeholder={<div className="editor-placeholder">{placeholder}</div>}
          ErrorBoundary={LexicalErrorBoundary}
        />
        <HistoryPlugin />
        <OnChangePlugin
          ignoreSelectionChange
          onChange={(state: EditorState) => onChange(state.read(() => $getRoot().getTextContent()))}
        />
        <LiveStyle commands={commands} composition={composition} />
        <Editable on={editable} />
        <Bridge onKey={onKey} handle={handle} onPaste={onPaste} composition={composition} />
        {ghost && <Ghost ghost={ghost} />}
        {provisional ? <Provisional text={provisional} /> : null}
        {trailing}
      </div>
    </LexicalComposer>
  );
}
