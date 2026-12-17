import { useMemo, type MouseEvent } from 'react'
import { marked } from 'marked'
import DOMPurify from 'dompurify'
import { researchFileUrl } from '../api'

/** Joins a relative link with the folder of the report; returns null when it leaves the results root or is absolute. */
export function resolvePath(dir: string, rel: string): string | null {
  if (/^[a-z]+:|^\/|^#/i.test(rel)) return null
  const parts = dir ? dir.split('/').filter(Boolean) : []
  for (const p of rel.split('?')[0].split('#')[0].split('/')) {
    if (p === '' || p === '.') continue
    if (p === '..') { if (!parts.length) return null; parts.pop() } else parts.push(decodeURIComponent(p))
  }
  return parts.join('/')
}

/** Renders Markdown safely. Relative images load through /api/research/file; relative .md links call onOpen. */
export function Markdown({ text, dir = '', onOpen }: { text: string; dir?: string; onOpen?: (path: string) => void }) {
  const html = useMemo(() => {
    const raw = marked.parse(text, { async: false, gfm: true }) as string
    const clean = DOMPurify.sanitize(raw)
    const t = document.createElement('template')
    t.innerHTML = clean
    t.content.querySelectorAll('img').forEach(img => {
      const p = resolvePath(dir, img.getAttribute('src') ?? '')
      if (p !== null) img.setAttribute('src', researchFileUrl(p))
      img.setAttribute('loading', 'lazy')
    })
    t.content.querySelectorAll('a').forEach(a => {
      const href = a.getAttribute('href') ?? ''
      const p = resolvePath(dir, href)
      if (p !== null && /\.md$/i.test(p)) a.setAttribute('data-md', p)
      else if (p !== null && /\.png$/i.test(p)) { a.setAttribute('href', researchFileUrl(p)); a.setAttribute('target', '_blank') }
      else if (/^https?:/i.test(href)) { a.setAttribute('target', '_blank'); a.setAttribute('rel', 'noreferrer') }
    })
    return t.innerHTML
  }, [text, dir])
  const onClick = (e: MouseEvent<HTMLDivElement>) => {
    const a = (e.target as HTMLElement).closest('a[data-md]')
    if (a && onOpen) { e.preventDefault(); onOpen(a.getAttribute('data-md')!) }
  }
  return <div className="md" onClick={onClick} dangerouslySetInnerHTML={{ __html: html }} />
}
