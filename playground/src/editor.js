// The source editor: CodeMirror with codemirror-lang-lilypond, which
// gives highlighting, folding, indentation and command completion, and
// the errors and warnings of the last run as diagnostics.

import { basicSetup } from "codemirror"
import { EditorView, keymap } from "@codemirror/view"
import { ChangeSet, Compartment, EditorState, Prec } from "@codemirror/state"
import { indentWithTab } from "@codemirror/commands"
import { ensureSyntaxTree, indentUnit, syntaxHighlighting } from "@codemirror/language"
import { lintGutter, setDiagnostics } from "@codemirror/lint"
import { oneDarkHighlightStyle } from "@codemirror/theme-one-dark"
import { lilypond } from "codemirror-lang-lilypond"

// basicSetup's default highlight style is made for light backgrounds;
// in dark mode, CodeMirror's One Dark style takes over.
const darkMode = matchMedia("(prefers-color-scheme: dark)")
const darkHighlighting = () => (darkMode.matches ? syntaxHighlighting(oneDarkHighlightStyle) : [])

/** The music a point-and-click link starts: a note with its octave marks
 * and duration, or a command such as `\fermata`.  Where none starts, the
 * link stands for one character, such as the `(` of a slur. */
const MUSIC_TOKEN = /^(?:\\(?:[A-Za-z]+(?:-[A-Za-z]+)*|.)|[^\s{}()<>|"\\[\]~^_-]+)/u

/** The text of a message's location: a command, a word, or else one
 * character. */
const MESSAGE_TOKEN = /^\\?[^\s{}()<>|"]*/

/** The offset in `doc` of LilyPond's `line:column` (both 1-based), where
 * columns count a tab as advancing to the next multiple of eight (see
 * `Source_file::get_counts`); within the line's bounds. */
function positionAt(doc, line, column) {
  const target = doc.line(Math.min(Math.max(1, line), doc.lines))
  let col = 0
  let offset = 0
  for (const char of target.text) {
    if (col >= column - 1) break
    col = char === "\t" ? (Math.floor(col / 8) + 1) * 8 : col + 1
    offset += char.length
  }
  return target.from + offset
}

/** The range in `doc` that a message at `line:column` is about. */
function messageRange(doc, line, column) {
  const from = positionAt(doc, line, column)
  const end = doc.lineAt(from).to
  const token = MESSAGE_TOKEN.exec(doc.sliceString(from, end))[0]
  return { from, to: from + Math.max(token.length, Math.min(1, end - from)) }
}

/** Creates the editor in `parent`; `onChange` gets the text after each
 * edit, `onSelect` the main selection (`{ from, to }`) after each change
 * of it that is not an edit, and null after each edit; `onRun` is bound
 * to Ctrl/Cmd+Enter. */
export function createEditor(parent, { onChange, onSelect, onRun }) {
  const highlighting = new Compartment()
  /** The open marks (see `mark`), with the changes since each was made. */
  const marks = new Set()
  const view = new EditorView({
    parent,
    state: EditorState.create({
      doc: "",
      extensions: [
        Prec.highest(keymap.of([{ key: "Mod-Enter", run: () => (onRun(), true) }])),
        basicSetup,
        keymap.of([indentWithTab]),
        indentUnit.of("  "),
        EditorState.tabSize.of(2),
        lilypond(),
        lintGutter(),
        highlighting.of(darkHighlighting()),
        EditorView.contentAttributes.of({ "aria-label": "LilyPond source", spellcheck: "false" }),
        EditorView.updateListener.of((update) => {
          if (update.docChanged) {
            for (const mark of marks) mark.changes = mark.changes.compose(update.changes)
            onChange(update.state.doc.toString())
            onSelect?.(null)
          } else if (update.selectionSet) {
            const { from, to } = update.state.selection.main
            onSelect?.({ from, to })
          }
        }),
      ],
    }),
  })

  darkMode.addEventListener("change", () => {
    view.dispatch({ effects: highlighting.reconfigure(darkHighlighting()) })
  })

  /** The text that a point-and-click link at line `line` (1-based),
   * `char` code points into it (0-based), stands for, as document
   * offsets; null where the text has no such line. */
  function linkRange(line, char) {
    const doc = view.state.doc
    if (line < 1 || line > doc.lines) return null
    const target = doc.line(line)
    const before = [...target.text].slice(0, char).join("")
    const rest = target.text.slice(before.length)
    const token = MUSIC_TOKEN.exec(rest)?.[0] ?? ""
    const from = target.from + before.length
    return { from, to: from + (token.length || ([...rest][0]?.length ?? 0)) }
  }

  return {
    view,
    linkRange,
    get value() {
      return view.state.doc.toString()
    },
    /** The syntax tree of the whole text, kept up to date as it is edited,
     * or null if parsing it would take too long. */
    syntaxTree() {
      return ensureSyntaxTree(view.state, view.state.doc.length, 200)
    },
    /** Replaces the whole text, as one undoable change. */
    set value(text) {
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: text },
        selection: { anchor: 0 },
        scrollIntoView: true,
      })
    },
    /** Selects the token at line `line`, column `column` (both 1-based,
     * as in LilyPond's messages). */
    goTo(line, column) {
      const { from, to } = messageRange(view.state.doc, line, column)
      view.dispatch({
        selection: { anchor: from, head: to },
        effects: EditorView.scrollIntoView(from, { y: "center" }),
      })
      view.focus()
    },
    /** Remembers the text as it is, for `showDiagnostics` to place the
     * messages of a run on this text where it has been edited since. */
    mark() {
      const mark = { doc: view.state.doc, changes: ChangeSet.empty(view.state.doc.length) }
      marks.add(mark)
      return mark
    },
    /** Forgets a mark that `showDiagnostics` will not be given. */
    release(mark) {
      marks.delete(mark)
    },
    /** Replaces the diagnostics with `messages`, `[{ line, column,
     * severity, message }]` (LilyPond's 1-based lines and columns in the
     * text of `mark`), and releases `mark`. */
    showDiagnostics(mark, messages) {
      marks.delete(mark)
      const diagnostics = messages.map(({ line, column, severity, message }) => {
        const range = messageRange(mark.doc, line, column)
        const from = mark.changes.mapPos(range.from, 1)
        return { from, to: Math.max(from, mark.changes.mapPos(range.to, -1)), severity, message, source: "LilyTub" }
      })
      view.dispatch(setDiagnostics(view.state, diagnostics))
    },
    /** Selects what a point-and-click link stands for (see `linkRange`). */
    select(line, char) {
      const range = linkRange(line, char)
      if (!range) return
      const { from, to } = range
      view.dispatch({
        selection: { anchor: from, head: to },
        effects: EditorView.scrollIntoView(from, { y: "nearest", yMargin: 40 }),
      })
      view.focus()
    },
  }
}
