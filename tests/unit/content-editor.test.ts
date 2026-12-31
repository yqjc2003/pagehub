import { readFileSync } from 'node:fs';
import { describe, expect, it, vi } from 'vitest';
import { bookmarkType, isLinkOnlyType, saveEditorContent } from '../../src/content-editor.mjs';
import { htmlPrefix } from '../../src/html-source.mjs';
import { readInspiration } from '../../src/inspiration.mjs';

describe('桌面内容编辑器', () => {
  const item = { id: 42 };
  const tags = '阅读， 设计, ';
  const values = { tags, body: '下一次阅读', title: '文章标题', summary: '文章摘要' };

  it('编辑收藏只提交主动修改的类型，不替换正文或重新解析网页', async () => {
    const invoke = vi.fn();
    const context = { item: { ...item, content_type: 'article' } };
    await saveEditorContent(invoke, 'link', { ...values, contentType: 'website' }, context, null);
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith('edit_item', {
      item: { id: 42, title: values.title, summary: values.summary, tags: ['阅读', '设计'], body: null, content_type: 'website' },
    });
    await saveEditorContent(invoke, 'link', { ...values, contentType: 'article' }, context, null);
    expect(invoke.mock.lastCall![1].item).not.toHaveProperty('content_type');
  });

  it('编辑收藏只提供四类，旧类型均能回显且编辑标题不重写来源类型', async () => {
    const html = readFileSync(new URL('../../src/index.html', import.meta.url), 'utf8');
    const select = html.match(/<select name="contentType"[^>]*>([\s\S]*?)<\/select>/)![1];
    const options = [...select.matchAll(/<option value="([^"]+)">([^<]+)<\/option>/g)];
    expect(options.map(match => match.slice(1))).toEqual([
      ['article', '文章'], ['website', '网站'], ['video', '视频'], ['repo', '代码仓库'],
    ]);
    const invoke = vi.fn();
    for (const [kind, choice] of Object.entries({
      article: 'article', website: 'website', profile: 'website', video: 'video',
      repo: 'repo', github_repo: 'repo', project_readme: 'repo',
    })) {
      expect(bookmarkType(kind)).toBe(choice);
      const context = { item: { ...item, content_type: kind } };
      await saveEditorContent(invoke, 'link', { ...values, contentType: choice }, context, null);
      expect(invoke.mock.lastCall![1].item).not.toHaveProperty('content_type');
    }
  });

  it('区分简介链接和可阅读正文的收藏类型', () => {
    for (const kind of ['website', 'profile', 'repo', 'video']) expect(isLinkOnlyType(kind)).toBe(true);
    for (const kind of ['article', 'github_repo', 'project_readme', 'note']) expect(isLinkOnlyType(kind)).toBe(false);
  });

  it('普通笔记、选区批注和编辑笔记分别使用正确的文章与笔记编号', async () => {
    const invoke = vi.fn().mockResolvedValue(27);
    const params = { itemId: 42, body: values.body, tags: ['阅读', '设计'] };
    const anchor = { text: '引文', start: 0, end: 2, element_index: null };
    expect(await saveEditorContent(invoke, 'note', values, { item }, null)).toBe(27);
    expect(invoke).toHaveBeenLastCalledWith('add_reader_note', params);
    await saveEditorContent(invoke, 'note', { tags, body: '' }, { item, anchor }, null);
    expect(invoke).toHaveBeenLastCalledWith('add_annotation', { ...params, body: '', anchor });
    await saveEditorContent(invoke, 'note', values, { item, note: { id: 9 } }, null);
    expect(invoke).toHaveBeenLastCalledWith('edit_reader_note', { ...params, id: 9 });
  });

  it('手写文章保留标题和格式，文字灵感不带入文章字段或解析结果', async () => {
    const invoke = vi.fn();
    const web = { body: '网页正文' };
    await saveEditorContent(invoke, 'article', { ...values, body: '<p>正文</p>' }, {}, web);
    expect(invoke).toHaveBeenCalledWith('create_note_article', {
      note: { ...values, body: htmlPrefix + '<p>正文</p>', tags: ['阅读', '设计'] },
    });
    await saveEditorContent(invoke, 'article', { ...values, body: '# 标题\n<p>示例</p>' }, {}, web);
    expect(invoke.mock.lastCall![1].note.body).toBe('# 标题\n<p>示例</p>');
    await saveEditorContent(invoke, 'clip', values, {}, web);
    const clip = invoke.mock.lastCall![1].note;
    expect(clip.title).toBe(values.body);
    expect(clip.summary).toBe('');
    expect(readInspiration(clip.body)).toEqual({ text: values.body, source: '' });
  });

  it('编辑网页摘录保留来源，仅修改标签时不改写正文', async () => {
    const invoke = vi.fn();
    const data = { title: '网页标题', summary: '原摘要' };
    const source = '<p>来源：<a href="https://example.org/">https://example.org/</a></p>';
    const clip = { text: values.body, source };
    await saveEditorContent(invoke, 'clip', values, { item, data, clip }, null);
    expect(invoke).toHaveBeenCalledWith('edit_item', { item: { ...item, ...data, body: null, tags: ['阅读', '设计'] } });
    await saveEditorContent(invoke, 'clip', { ...values, body: '修改' }, { item, data, clip }, null);
    const edited = invoke.mock.lastCall![1].item;
    expect(edited.title).toBe(data.title);
    expect(readInspiration(edited.body)).toEqual({ text: '修改', source });
  });

  it('收录链接时可转换正文且不附加笔记，编辑标题时保留原正文', async () => {
    const invoke = vi.fn().mockResolvedValueOnce('转换结果');
    const fields = { ...values, url: 'https://example.org/', webFormat: 'md' };
    const web = { body: htmlPrefix + '<p>正文</p>' };
    await saveEditorContent(invoke, 'link', fields, {}, web);
    expect(invoke).toHaveBeenCalledWith('convert_to_markdown', { body: web.body, url: fields.url });
    expect(invoke).toHaveBeenLastCalledWith('save_item', {
      item: expect.objectContaining({ body: '转换结果', title: fields.title }),
    });
    await saveEditorContent(invoke, 'link', fields, { item }, null);
    expect(invoke).toHaveBeenLastCalledWith('edit_item', { item: expect.objectContaining({ id: 42, body: null }) });
  });
});
