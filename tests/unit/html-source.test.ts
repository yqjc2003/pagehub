import { describe, expect, it } from 'vitest';
import { htmlPrefix, decodeBodySource, encodeBodySource } from '../../src/html-source.mjs';
describe('HTML 正文编辑', () => {
  it.each(['', '<!--pagehub:article-->\n', '<!--pagehub:element-->\n'])('隐藏内部格式标记但保存时还原 %s', marker => {
    const body = htmlPrefix + marker + '<p style="color:red">正文</p>';
    const decoded = decodeBodySource(body);
    expect(decoded.source).toBe('<p style="color:red">正文</p>');
    expect(encodeBodySource(decoded.source, decoded.format, decoded.marker)).toBe(body);
    expect(encodeBodySource('更新', 'md', decoded.marker)).toBe('更新');
  });
  it('Markdown 与手工 HTML 原样保存', () => {
    expect(decodeBodySource('# 章节')).toEqual({ format:'md', source:'# 章节', marker:'' });
    expect(encodeBodySource('<p>正文</p>', 'html')).toBe(htmlPrefix + '<p>正文</p>');
  });
});
