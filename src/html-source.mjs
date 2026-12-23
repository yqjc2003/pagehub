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
