// Release notes (a CHANGELOG section, as markdown) to HTML: headings, lists, paragraphs, code, bold, italics and links.
// Everything is escaped first, so the notes can never add markup of their own.
function notesHtml(md) {
  const link = (url, text) => `<a href="${url}" target="_blank" rel="noreferrer">${text}</a>`;
  const words = (s) =>
    s
      .replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)|(https?:\/\/[^\s<)]*[^\s<).,;:])/g, (m, text, url, bare) => (bare ? link(bare, bare) : link(url, text)))
      .replace(/\*\*(.+?)\*\*/g, '<strong>$1</strong>')
      .replace(/(^|[\s(])[*_](\S(?:.*?\S)?)[*_](?=$|[\s).,;:!?])/g, '$1<em>$2</em>');
  // What sits between backticks is shown as it is; only the text around it is read as markdown.
  const inline = (s) =>
    esc(s)
      .split(/(`[^`]+`)/)
      .map((part) => (/^`[^`]+`$/.test(part) ? `<code>${part.slice(1, -1)}</code>` : words(part)))
      .join('');

  const out = [];
  let block = null; // the paragraph or list being read: { tag, items }
  const close = () => {
    if (!block) return;
    const items = block.items.map(inline);
    out.push(block.tag === 'p' ? `<p>${items[0]}</p>` : `<${block.tag}>${items.map((i) => `<li>${i}</li>`).join('')}</${block.tag}>`);
    block = null;
  };
  const lines = String(md || '').replace(/\r\n/g, '\n').split('\n');
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i].trim();
    const heading = line.match(/^#{1,6}\s+(.*)$/);
    const item = line.match(/^(?:[-*+]|(\d+)[.)])\s+(.*)$/);
    if (line.startsWith('```')) {
      close();
      const code = [];
      while (++i < lines.length && !lines[i].trim().startsWith('```')) code.push(lines[i]);
      out.push(`<pre>${esc(code.join('\n'))}</pre>`);
    } else if (!line) {
      close();
    } else if (heading) {
      close();
      out.push(`<h4>${inline(heading[1])}</h4>`);
    } else if (item) {
      const tag = item[1] ? 'ol' : 'ul';
      if (block?.tag !== tag) close();
      block ??= { tag, items: [] };
      block.items.push(item[2]);
    } else if (block) {
      // A wrapped line goes on with the item or paragraph before it.
      block.items[block.items.length - 1] += ` ${line}`;
    } else {
      block = { tag: 'p', items: [line] };
    }
  }
  close();
  return out.join('');
}
