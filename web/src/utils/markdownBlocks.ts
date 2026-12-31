export type MarkdownBlockKind =
  | 'code'
  | 'image'
  | 'heading'
  | 'hr'
  | 'quote'
  | 'table'
  | 'list'
  | 'paragraph';

export interface MarkdownBlock {
  index: number;
  kind: MarkdownBlockKind;
  raw: string;
}

function isOrderedListLine(trimmed: string): boolean {
  return /^\d+\.\s+/.test(trimmed);
}

function isUnorderedListLine(trimmed: string): boolean {
  return trimmed.startsWith('- ') || trimmed.startsWith('* ');
}

function isImageLine(trimmed: string): boolean {
  return trimmed.startsWith('![') && trimmed.includes('](') && trimmed.endsWith(')');
}

function isHrLine(trimmed: string): boolean {
  return /^(-{3,}|\*{3,})$/.test(trimmed);
}

function isSpecialBlockStart(lines: string[], idx: number): boolean {
  const t = lines[idx].trim();
  return (
    t === '' ||
    t.startsWith('```') ||
    isImageLine(t) ||
    t.startsWith('# ') ||
    t.startsWith('## ') ||
    t.startsWith('### ') ||
    isHrLine(t) ||
    t.startsWith('> ') ||
    isUnorderedListLine(t) ||
    isOrderedListLine(t) ||
    (t.startsWith('|') && idx + 1 < lines.length && lines[idx + 1].trim().startsWith('|'))
  );
}

/**
 * Mirrors `domain_core::split_markdown_blocks` so frontend block indices align 1:1
 * with backend byte-preserving block edits.
 */
export function splitMarkdownBlocks(markdown: string): MarkdownBlock[] {
  const lines = markdown.replace(/\r\n/g, '\n').split('\n');
  const blocks: MarkdownBlock[] = [];
  let i = 0;

  while (i < lines.length) {
    const start = i;
    const t = lines[i].trim();
    if (!t) {
      i++;
      continue;
    }

    let kind: MarkdownBlockKind;
    if (t.startsWith('```')) {
      i++;
      while (i < lines.length && !lines[i].trim().startsWith('```')) {
        i++;
      }
      if (i < lines.length) i++;
      kind = 'code';
    } else if (isImageLine(t)) {
      i++;
      kind = 'image';
    } else if (t.startsWith('# ') || t.startsWith('## ') || t.startsWith('### ')) {
      i++;
      kind = 'heading';
    } else if (isHrLine(t)) {
      i++;
      kind = 'hr';
    } else if (t.startsWith('> ')) {
      i++;
      while (i < lines.length && lines[i].trim().startsWith('> ')) {
        i++;
      }
      kind = 'quote';
    } else if (t.startsWith('|') && i + 1 < lines.length && lines[i + 1].trim().startsWith('|')) {
      i++;
      while (i < lines.length && lines[i].trim().startsWith('|')) {
        i++;
      }
      kind = 'table';
    } else if (isUnorderedListLine(t)) {
      i++;
      while (i < lines.length && isUnorderedListLine(lines[i].trim())) {
        i++;
      }
      kind = 'list';
    } else if (isOrderedListLine(t)) {
      i++;
      while (i < lines.length && isOrderedListLine(lines[i].trim())) {
        i++;
      }
      kind = 'list';
    } else {
      i++;
      while (i < lines.length && !isSpecialBlockStart(lines, i)) {
        i++;
      }
      kind = 'paragraph';
    }

    blocks.push({
      index: blocks.length,
      kind,
      raw: lines.slice(start, i).join('\n'),
    });
  }

  return blocks;
}

export function extractIllustrationId(url: string): string | null {
  const m = url.match(/\/illustrations\/([0-9a-f-]{8,64})(?:[?#]|$)/i);
  return m ? m[1] : null;
}
