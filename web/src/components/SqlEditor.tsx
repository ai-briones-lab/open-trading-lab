import { forwardRef, useEffect, useImperativeHandle, useRef } from 'react'
import { basicSetup } from 'codemirror'
import { EditorView, keymap } from '@codemirror/view'
import { Compartment, EditorState, Prec } from '@codemirror/state'
import { sql, MSSQL, PostgreSQL, SQLite, type SQLNamespace } from '@codemirror/lang-sql'
import { indentWithTab } from '@codemirror/commands'
import { HighlightStyle, syntaxHighlighting } from '@codemirror/language'
import { tags as t } from '@lezer/highlight'

export interface SqlEditorApi {
  /** The selected text when there is a selection, else the whole document. */
  query(): string
  setDoc(text: string): void
  insert(text: string): void
  focus(): void
}

const theme = EditorView.theme({
  '&': { backgroundColor: 'var(--bg-1)', color: 'var(--fg-1)', height: '100%' },
  '.cm-content': { caretColor: 'var(--accent)' },
  '.cm-cursor': { borderLeftColor: 'var(--accent)' },
  '.cm-gutters': { backgroundColor: 'var(--bg-2)', color: 'var(--fg-3)', border: 'none', borderRight: '1px solid var(--line)' },
  '.cm-activeLine': { backgroundColor: 'transparent' },
  '&.cm-focused .cm-activeLine': { backgroundColor: 'var(--accent-bg)' },
  '.cm-activeLineGutter': { backgroundColor: 'var(--bg-3)' },
  '&.cm-focused .cm-selectionBackground, .cm-selectionBackground, ::selection': { backgroundColor: 'rgba(91,157,255,.3) !important' },
  '.cm-tooltip': { backgroundColor: 'var(--bg-2)', border: '1px solid var(--line)', color: 'var(--fg-1)' },
  '.cm-tooltip-autocomplete > ul > li[aria-selected]': { backgroundColor: 'var(--accent-bg)', color: 'var(--fg-1)' },
  '&.cm-focused': { outline: 'none' },
})

const highlight = HighlightStyle.define([
  { tag: [t.keyword, t.operatorKeyword, t.modifier], color: 'var(--accent)', fontWeight: '600' },
  { tag: [t.string, t.special(t.string)], color: 'var(--warn)' },
  { tag: [t.number, t.bool, t.null], color: '#c084fc' },
  { tag: [t.lineComment, t.blockComment, t.comment], color: 'var(--fg-3)', fontStyle: 'italic' },
  { tag: [t.typeName, t.standard(t.name)], color: '#22d3ee' },
  { tag: [t.operator, t.punctuation, t.bracket], color: 'var(--fg-2)' },
  { tag: [t.name, t.variableName, t.propertyName], color: 'var(--fg-1)' },
  { tag: t.special(t.name), color: '#22d3ee' },
])

function lang(dialect: string, schema: SQLNamespace) {
  const d = /mssql|sqlserver|tsql/i.test(dialect) ? MSSQL : /sqlite/i.test(dialect) ? SQLite : PostgreSQL // DuckDB is close to PostgreSQL
  return sql({ dialect: d, schema, upperCaseKeywords: true })
}

export const SqlEditor = forwardRef<SqlEditorApi, {
  initial: string; dialect: string; schema: SQLNamespace; onChange: (text: string) => void; onRun: () => void
}>(function SqlEditor({ initial, dialect, schema, onChange, onRun }, ref) {
  const host = useRef<HTMLDivElement>(null)
  const view = useRef<EditorView | null>(null)
  const langComp = useRef(new Compartment())
  const cb = useRef({ onChange, onRun })
  cb.current = { onChange, onRun }

  useEffect(() => {
    const v = new EditorView({
      parent: host.current!,
      state: EditorState.create({
        doc: initial,
        extensions: [
          Prec.highest(keymap.of([{ key: 'Mod-Enter', run: () => { cb.current.onRun(); return true } }])),
          basicSetup,
          keymap.of([indentWithTab]),
          langComp.current.of(lang(dialect, schema)),
          theme,
          syntaxHighlighting(highlight),
          EditorView.updateListener.of(u => { if (u.docChanged) cb.current.onChange(u.state.doc.toString()) }),
        ],
      }),
    })
    view.current = v
    return () => { v.destroy(); view.current = null }
    // created once; dialect, schema and text are pushed in below
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  useEffect(() => {
    view.current?.dispatch({ effects: langComp.current.reconfigure(lang(dialect, schema)) })
  }, [dialect, schema])

  useImperativeHandle(ref, () => ({
    query() {
      const v = view.current
      if (!v) return ''
      const sel = v.state.selection.main
      return sel.empty ? v.state.doc.toString() : v.state.sliceDoc(sel.from, sel.to)
    },
    setDoc(text: string) {
      const v = view.current
      if (v) v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: text }, selection: { anchor: text.length } })
    },
    insert(text: string) {
      const v = view.current
      if (!v) return
      v.dispatch(v.state.replaceSelection(text))
      v.focus()
    },
    focus() { view.current?.focus() },
  }), [])

  return <div ref={host} style={{ height: '100%' }} />
})
