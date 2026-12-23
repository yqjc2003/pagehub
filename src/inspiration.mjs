import { htmlPrefix } from './html-source.mjs';

const manual = htmlPrefix + '<!--pagehub:clip-->\n<blockquote>';
const selection = htmlPrefix + '<blockquote>';
const end = '</blockquote>';

// Keep the original escaped attribution intact, including URL query parameters.
export function readInspiration(body) {
  const prefix = body.startsWith(manual) ? manual : selection;
  const offset = body.indexOf(end, prefix.length);
  if (!body.startsWith(prefix) || offset < 0) throw new Error('无法读取灵感内容');
  const text = body.slice(prefix.length, offset).replaceAll('<br>', '\n')
    .replaceAll('&lt;', '<').replaceAll('&gt;', '>').replaceAll('&quot;', '"')
    .replaceAll('&#39;', "'").replaceAll('&amp;', '&');
  return { text, source: body.slice(offset + end.length) };
}

export function writeInspiration(text, source = '') {
  if (!text.trim()) throw new Error('请写下灵感内容');
  const chars = Array.from(text);
  if (chars.length > 10000) throw new Error('灵感内容不能超过 10000 字');
  const escaped = text.replaceAll('&', '&amp;').replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;').replace(/\r?\n/g, '<br>');
  return {
    title: Array.from(text.trim().split('\n')[0]).slice(0, 60).join(''),
    summary: source ? chars.slice(0, 200).join('') : '',
    body: (source ? selection : manual) + escaped + end + source,
  };
}
