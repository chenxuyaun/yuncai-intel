export interface ExtractedArticleImage {
  index: number;
  alt: string;
  url: string;
  isLocal: boolean;
}

export interface WeChatEvidenceRef {
  ref_code: string;
  source_title: string;
  canonical_url: string;
}

export interface CompiledWeChatHtml {
  html: string;
  plainText: string;
  images: ExtractedArticleImage[];
  localImages: ExtractedArticleImage[];
  footnotes: { index: number; label: string; url: string }[];
}

export function xhsTitleUnits(title: string): number {
  let sum = 0;
  for (const ch of title) {
    sum += ch.charCodeAt(0) <= 0x7f ? 0.5 : 1;
  }
  return sum;
}

function escapeHtml(s: string): string {
  return s
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

export function isLocalOrPrivateImageUrl(url: string): boolean {
  const trimmed = url.trim();
  if (trimmed.startsWith('/')) return true;
  return /^https?:\/\/(127\.0\.0\.1|localhost|0\.0\.0\.0|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/i.test(
    trimmed
  );
}

function formatInline(
  raw: string,
  footnotes: { index: number; label: string; url: string }[],
  evidenceMap?: Map<string, WeChatEvidenceRef>
): string {
  const escaped = escapeHtml(raw);
  // Convert external markdown links [label](https://...) into clean inline text + bottom footnote,
  // since WeChat Official Account strips external hyperlinks on paste.
  const withLinks = escaped.replace(
    /\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g,
    (_m, label: string, url: string) => {
      if (url.includes('mp.weixin.qq.com')) {
        return `<a href="${url}" style="color:#2563eb;text-decoration:none;border-bottom:1px solid #93c5fd;">${label}</a>`;
      }
      const existing = footnotes.find((f) => f.url === url);
      const idx = existing ? existing.index : footnotes.length + 1;
      if (!existing) footnotes.push({ index: idx, label, url });
      return `<span style="color:#1e40af;border-bottom:1px dashed #93c5fd;">${label}</span><sup style="color:#64748b;font-size:11px;margin-left:2px;">[${idx}]</sup>`;
    }
  );
  // Convert grounded [E#] citation tags cleanly into numbered reader-friendly superscripts + bottom references.
  const withEvidence = withLinks.replace(/\s*\[(E\d+)\]/g, (_m, code: string) => {
    const ev = evidenceMap?.get(code);
    if (!ev) return '';
    const existing = footnotes.find((f) => f.url === ev.canonical_url);
    const idx = existing ? existing.index : footnotes.length + 1;
    if (!existing) {
      footnotes.push({ index: idx, label: ev.source_title || code, url: ev.canonical_url });
    }
    return `<sup style="color:#64748b;font-size:11px;margin-left:2px;">[${idx}]</sup>`;
  });
  const withBold = withEvidence.replace(
    /\*\*([^*]+)\*\*/g,
    '<strong style="color:#111827;font-weight:700;">$1</strong>'
  );
  const withCode = withBold.replace(
    /`([^`]+)`/g,
    '<code style="background-color:#f1f5f9;color:#0f172a;padding:1px 5px;border-radius:4px;font-size:13px;font-family:Menlo,Consolas,monospace;">$1</code>'
  );
  return withCode.replace(
    /(^|[^*])\*([^*]+)\*(?!\*)/g,
    '$1<em style="color:#374151;font-style:italic;">$2</em>'
  );
}

function renderTable(
  tableLines: string[],
  footnotes: { index: number; label: string; url: string }[],
  evidenceMap?: Map<string, WeChatEvidenceRef>
): string {
  const rows = tableLines
    .filter((r) => !/^\|[\s:|-]+\|$/.test(r.trim()))
    .map((r) =>
      r
        .trim()
        .replace(/^\|/, '')
        .replace(/\|$/, '')
        .split('|')
        .map((c) => formatInline(c.trim(), footnotes, evidenceMap))
    );
  if (rows.length === 0) return '';
  const ths = rows[0]
    .map(
      (c) =>
        `<th style="padding:8px 10px;border:1px solid #e2e8f0;background-color:#f8fafc;text-align:left;font-size:13px;color:#0f172a;font-weight:700;">${c}</th>`
    )
    .join('');
  const body = rows
    .slice(1)
    .map((r) => {
      const tds = r
        .map(
          (c) =>
            `<td style="padding:8px 10px;border:1px solid #e2e8f0;font-size:13px;color:#334155;line-height:1.6;">${c}</td>`
        )
        .join('');
      return `<tr>${tds}</tr>`;
    })
    .join('');
  return `<table style="width:100%;border-collapse:collapse;margin:16px 0;font-size:13.5px;"><thead><tr>${ths}</tr></thead><tbody>${body}</tbody></table>`;
}

/**
 * Compiles Markdown into WeChat Official Account safe HTML with 100% inline CSS.
 * - Avoids <style>, class names, CSS variables, and native <blockquote> defaults stripped by WeChat.
 * - Converts non-WeChat external links into numbered reference footnotes.
 * - Replaces localhost/private images with clear numbered insertion placeholders when `stripLocalImages` is true.
 */
export function compileWeChatRichHtml(
  markdown: string,
  options?: { stripLocalImages?: boolean; evidenceItems?: WeChatEvidenceRef[] }
): CompiledWeChatHtml {
  const stripLocalImages = options?.stripLocalImages ?? true;
  const evidenceMap =
    options?.evidenceItems && options.evidenceItems.length > 0
      ? new Map(options.evidenceItems.map((it) => [it.ref_code, it]))
      : undefined;
  const lines = markdown.replace(/\r\n/g, '\n').split('\n');
  const parts: string[] = [];
  const images: ExtractedArticleImage[] = [];
  const footnotes: { index: number; label: string; url: string }[] = [];

  let i = 0;
  while (i < lines.length) {
    const raw = lines[i];
    const line = raw.trim();
    if (!line) {
      i++;
      continue;
    }

    // Fenced code block
    if (line.startsWith('```')) {
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !lines[i].trim().startsWith('```')) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length) i++;
      const htmlCode = codeLines
        .map((cl) => escapeHtml(cl).replace(/ /g, '&nbsp;'))
        .join('<br/>');
      parts.push(
        `<section style="margin:14px 0;padding:12px 14px;background-color:#f8fafc;border:1px solid #e2e8f0;border-radius:8px;overflow-x:auto;font-family:Menlo,Consolas,monospace;font-size:13px;line-height:1.65;color:#1e293b;">${htmlCode}</section>`
      );
      continue;
    }

    // Image line
    const imgMatch = line.match(/^!\[([^\]]*)\]\(([^)\s]+)\)$/);
    if (imgMatch) {
      const alt = imgMatch[1]?.trim() || '配图';
      const url = imgMatch[2]?.trim() || '';
      const isLocal = isLocalOrPrivateImageUrl(url);
      const imgIdx = images.length + 1;
      images.push({ index: imgIdx, alt, url, isLocal });

      if (isLocal && stripLocalImages) {
        parts.push(
          `<section style="margin:16px 0;padding:12px 14px;background-color:#f8fafc;border:1px dashed #cbd5e1;border-radius:8px;text-align:center;color:#64748b;font-size:13px;line-height:1.6;">【配图 ${imgIdx}：${escapeHtml(alt)} — 请将下载的第 ${imgIdx} 张配图拖入此处】</section>`
        );
      } else {
        parts.push(
          `<section style="margin:16px 0;text-align:center;"><img src="${escapeHtml(url)}" alt="${escapeHtml(alt)}" style="max-width:100%;border-radius:8px;display:block;margin:0 auto;"/>${
            alt && alt !== '正文配图'
              ? `<p style="margin:6px 0 0;font-size:12px;color:#64748b;text-align:center;">${escapeHtml(alt)}</p>`
              : ''
          }</section>`
        );
      }
      i++;
      continue;
    }

    // Headings
    if (line.startsWith('### ')) {
      parts.push(
        `<h3 style="font-size:16px;font-weight:700;color:#1e293b;margin:20px 0 8px;line-height:1.45;">${formatInline(
          line.slice(4).trim(),
          footnotes,
          evidenceMap
        )}</h3>`
      );
      i++;
      continue;
    }
    if (line.startsWith('## ')) {
      parts.push(
        `<h2 style="font-size:18px;font-weight:700;color:#111827;margin:26px 0 10px;padding-bottom:6px;border-bottom:1px solid #e5e7eb;line-height:1.4;">${formatInline(
          line.slice(3).trim(),
          footnotes,
          evidenceMap
        )}</h2>`
      );
      i++;
      continue;
    }
    if (line.startsWith('# ')) {
      parts.push(
        `<h1 style="font-size:21px;font-weight:800;color:#111827;margin:12px 0 16px;line-height:1.35;">${formatInline(
          line.slice(2).trim(),
          footnotes,
          evidenceMap
        )}</h1>`
      );
      i++;
      continue;
    }

    // Horizontal rule
    if (/^(-{3,}|\*{3,})$/.test(line)) {
      parts.push('<section style="height:1px;background-color:#e5e7eb;margin:20px 0;"></section>');
      i++;
      continue;
    }

    // Blockquote (rendered via <section> for WeChat compatibility)
    if (line.startsWith('> ')) {
      const quoteLines: string[] = [];
      while (i < lines.length && lines[i].trim().startsWith('> ')) {
        quoteLines.push(formatInline(lines[i].trim().slice(2).trim(), footnotes, evidenceMap));
        i++;
      }
      parts.push(
        `<section style="margin:16px 0;padding:12px 15px;border-left:3px solid #2563eb;background-color:#f8fafc;color:#475569;font-size:14px;line-height:1.75;border-radius:0 8px 8px 0;">${quoteLines.join(
          '<br/>'
        )}</section>`
      );
      continue;
    }

    // Table
    if (line.startsWith('|') && i + 1 < lines.length && lines[i + 1].trim().startsWith('|')) {
      const tbl: string[] = [];
      while (i < lines.length && lines[i].trim().startsWith('|')) {
        tbl.push(lines[i].trim());
        i++;
      }
      const rendered = renderTable(tbl, footnotes, evidenceMap);
      if (rendered) parts.push(rendered);
      continue;
    }

    // Unordered list
    if (/^[-*]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^[-*]\s+/.test(lines[i].trim())) {
        items.push(formatInline(lines[i].trim().replace(/^[-*]\s+/, ''), footnotes, evidenceMap));
        i++;
      }
      parts.push(
        `<ul style="margin:12px 0;padding-left:22px;color:#1f2937;">${items
          .map((it) => `<li style="margin:6px 0;font-size:15px;line-height:1.8;">${it}</li>`)
          .join('')}</ul>`
      );
      continue;
    }

    // Ordered list
    if (/^\d+\.\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\d+\.\s+/.test(lines[i].trim())) {
        items.push(formatInline(lines[i].trim().replace(/^\d+\.\s+/, ''), footnotes, evidenceMap));
        i++;
      }
      parts.push(
        `<ol style="margin:12px 0;padding-left:22px;color:#1f2937;">${items
          .map((it) => `<li style="margin:6px 0;font-size:15px;line-height:1.8;">${it}</li>`)
          .join('')}</ol>`
      );
      continue;
    }

    // Regular paragraph (merge consecutive non-special lines)
    const paraLines: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() !== '' &&
      !lines[i].trim().startsWith('#') &&
      !lines[i].trim().startsWith('> ') &&
      !lines[i].trim().startsWith('```') &&
      !lines[i].trim().startsWith('|') &&
      !/^[-*]\s+/.test(lines[i].trim()) &&
      !/^\d+\.\s+/.test(lines[i].trim()) &&
      !/^!\[[^\]]*\]\([^)\s]+\)$/.test(lines[i].trim())
    ) {
      paraLines.push(formatInline(lines[i].trim(), footnotes, evidenceMap));
      i++;
    }
    if (paraLines.length > 0) {
      parts.push(
        `<p style="margin:12px 0;font-size:15px;line-height:1.85;color:#1f2937;">${paraLines.join('<br/>')}</p>`
      );
    }
  }

  if (footnotes.length > 0) {
    const fnItems = footnotes
      .map(
        (f) =>
          `<p style="margin:4px 0;font-size:12.5px;line-height:1.65;color:#64748b;">[${f.index}] ${escapeHtml(
            f.label
          )}：${escapeHtml(f.url)}</p>`
      )
      .join('');
    parts.push(
      `<section style="margin:24px 0 8px;padding-top:14px;border-top:1px solid #e5e7eb;"><p style="margin:0 0 6px;font-size:13px;font-weight:700;color:#475569;">参考链接</p>${fnItems}</section>`
    );
  }

  const html = `<section style="font-family:-apple-system,BlinkMacSystemFont,'PingFang SC','Hiragino Sans GB','Microsoft YaHei',sans-serif;font-size:15px;line-height:1.85;color:#1f2937;letter-spacing:0.01em;word-break:break-word;">${parts.join(
    ''
  )}</section>`;

  return {
    html,
    plainText: markdown,
    images,
    localImages: images.filter((im) => im.isLocal),
    footnotes,
  };
}

/**
 * Copies WeChat-compatible rich HTML (`text/html` + `text/plain` fallback) to the system clipboard.
 */
export async function copyWeChatRichText(
  markdown: string,
  evidenceItems?: WeChatEvidenceRef[]
): Promise<CompiledWeChatHtml> {
  const compiled = compileWeChatRichHtml(markdown, { stripLocalImages: true, evidenceItems });

  if (typeof navigator !== 'undefined' && navigator.clipboard && typeof ClipboardItem !== 'undefined') {
    try {
      const htmlBlob = new Blob([compiled.html], { type: 'text/html' });
      const textBlob = new Blob([compiled.plainText], { type: 'text/plain' });
      await navigator.clipboard.write([
        new ClipboardItem({
          'text/html': htmlBlob,
          'text/plain': textBlob,
        }),
      ]);
      return compiled;
    } catch {
      // Fall through to legacy contenteditable copy fallback
    }
  }

  if (typeof document !== 'undefined') {
    const holder = document.createElement('div');
    holder.setAttribute('contenteditable', 'true');
    holder.style.position = 'fixed';
    holder.style.left = '-9999px';
    holder.style.top = '0';
    holder.innerHTML = compiled.html;
    document.body.appendChild(holder);
    const range = document.createRange();
    range.selectNodeContents(holder);
    const sel = window.getSelection();
    sel?.removeAllRanges();
    sel?.addRange(range);
    document.execCommand('copy');
    sel?.removeAllRanges();
    document.body.removeChild(holder);
    return compiled;
  }

  throw new Error('当前环境不支持剪贴板写入');
}
