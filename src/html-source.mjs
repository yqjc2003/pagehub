export const htmlPrefix = '<!--pagehub:html-->\n';
const markers = ['<!--pagehub:article-->\n', '<!--pagehub:element-->\n'];
export function decodeBodySource(body) {
  if (!body.startsWith(htmlPrefix)) return { format: 'md', source: body, marker: '' };
  const html = body.slice(htmlPrefix.length);
  const marker = markers.find(value => html.startsWith(value)) || '';
  return { format: 'html', source: html.slice(marker.length), marker };
}
export function encodeBodySource(source, format, marker = '') {
  if (!source.trim() || format !== 'html') return source;
  return htmlPrefix + (markers.includes(marker) ? marker : '') + source;
}

export function detectBodyFormat(source) {
  const text = source.trimStart();
  if (/^<!doctype\s+html\b/i.test(text)) return 'html';
  // Require an HTML element at the start so inline markup and fenced examples stay Markdown.
  const tag = text.match(/^<(html|body|main|article|section|div|p|h[1-6]|blockquote|pre|ul|ol|table|figure|header|aside|span|a|strong|em|code)\b[^>]*>/i);
  if (tag && text.toLowerCase().includes('</' + tag[1].toLowerCase() + '>')) return 'html';
  return /^<(img|br|hr)\b[^>]*>/i.test(text) ? 'html' : 'md';
}
