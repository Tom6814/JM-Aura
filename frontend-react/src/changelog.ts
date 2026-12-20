export interface ChangelogEntry {
  title: string
  body: string
}

function cleanTitle(value: string): string {
  return value.replace(/\s+/g, ' ').trim().slice(0, 80)
}

function pushEntry(out: ChangelogEntry[], title: string, body: string) {
  const t = cleanTitle(title)
  const b = body.trim()
  if (t || b) out.push({ title: t, body: b })
}

export function parseChangelog(content: string): ChangelogEntry[] {
  const normalized = content.replace(/\r\n?/g, '\n')
  const out: ChangelogEntry[] = []
  for (const block of normalized.split(/^---\s*$/m)) {
    const lines = block.split('\n')
    const heads = lines
      .map((line, index) => ({ line, index }))
      .filter(({ line }) => /^#{2,3}\s+/.test(line.trim()))
    if (!block.trim()) continue
    if (heads.length > 0) {
      const before = lines.slice(0, heads[0].index).join('\n').trim()
      if (before) pushEntry(out, '', before)
      heads.forEach((head, pos) => {
        const end = pos + 1 < heads.length ? heads[pos + 1].index : lines.length
        pushEntry(
          out,
          head.line.trim().replace(/^#{2,3}\s+/, ''),
          lines.slice(head.index + 1, end).join('\n'),
        )
      })
      continue
    }
    const firstIndex = lines.findIndex((line) => line.trim())
    const first = firstIndex >= 0 ? lines[firstIndex].trim() : ''
    if (first && first.length <= 80 && !first.startsWith('-') && lines.length - firstIndex > 1) {
      pushEntry(out, first, lines.slice(firstIndex + 1).join('\n'))
    } else {
      pushEntry(out, '', block)
    }
  }
  return out
}

export function serializeChangelog(entries: ChangelogEntry[]): string {
  return entries
    .map((entry, index) => {
      const title = cleanTitle(entry.title) || `更新 ${index + 1}`
      const body = entry.body.trim()
      return body ? `## ${title}\n\n${body}` : `## ${title}`
    })
    .filter(Boolean)
    .join('\n\n---\n\n')
}
