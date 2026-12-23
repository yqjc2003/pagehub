import { describe, expect, it } from 'vitest';
import { htmlPrefix } from '../../src/html-source.mjs';
import { readInspiration, writeInspiration } from '../../src/inspiration.mjs';

describe('灵感纯文本编辑', () => {
  it('解码旧插件选区并保留带查询参数的原始来源', () => {
    const url = 'https://example.com/?a=1&amp;b=2';
    const source = `<p>来源：<a href="${url}">${url}</a></p>`;
    const body = htmlPrefix + '<blockquote>&quot;A&quot; &amp; &#39;B&#39;<br>&lt;code&gt;</blockquote>' + source;
    const draft = readInspiration(body);
    expect(draft.text).toBe('"A" & \'B\'\n<code>');
    const edited = writeInspiration(draft.text + '\n新想法', draft.source);
    expect(edited.body.endsWith(source)).toBe(true);
    expect(readInspiration(edited.body)).toEqual({ text: edited.summary, source });
    expect(edited.summary).toContain('新想法');
  });

  it('手写便签保留换行、缩进和字面 HTML', () => {
    const text = '第一行\n  <br> &lt; </blockquote><script>\n\n末行';
    const note = writeInspiration(text);
    expect(note.title).toBe('第一行');
    expect(note.body).not.toContain('<script>');
    expect(readInspiration(note.body)).toEqual({ text, source: '' });
    expect(note.summary).toBe('');
  });

  it('按完整字符限制长度并拒绝空白内容和格式错误的正文', () => {
    expect(() => writeInspiration(' \n ')).toThrow();
    expect(() => writeInspiration('字'.repeat(10001))).toThrow();
    expect(() => readInspiration('<p>文章</p>')).toThrow();
    const text = '🌳'.repeat(10000);
    expect(readInspiration(writeInspiration(text).body).text).toBe(text);
  });
});
