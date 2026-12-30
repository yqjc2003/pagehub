import { describe, expect, it } from 'vitest';
import { countTagItems, matchesLibraryView, matchPattern, sortLibraryResults, toggleTag, inspirationGroups, inspirationRows, tagCatalog } from '../../src/library-filter.mjs';

describe('桌面收藏筛选', () => {
  it('保留后端相关性顺序，仍可选择时间排序', () => {
    const hits = [2, 1, 3].map(id => ({ id, created_at: '2026-12-16' }));
    expect(sortLibraryResults([...hits], 'relevance')).toEqual(hits);
    expect(sortLibraryResults([...hits], 'newest')[0].id).toBe(3);
    expect(sortLibraryResults([...hits], 'oldest')[0].id).toBe(1);
  });

  it('按 UUID 关联文章与批注，并在同一时间按主键稳定排序', () => {
    const articles = ['10aaaaaa', '2aaaaaaa'].map(prefix => ({
      id: prefix + '-1111-4111-8111-aaaaaaaaaaaa', created_at: '2026-12-25', tags: []
    }));
    const note = { item_id: articles[1].id, body: '正文' };
    expect(inspirationGroups(articles, [note])).toEqual([
      { item: articles[1], standalone: false, entries: [note] }
    ]);
    expect(sortLibraryResults([...articles], 'newest')).toEqual([...articles].reverse());
  });

  it('按字面高亮中文、英文与代码中的符号', () => {
    expect(matchPattern('  ')).toBeNull();
    expect('用C++写[知识库]'.match(matchPattern('知识 知识库 c++ [ ]')!)).toEqual(['C++', '[', '知识库', ']']);
  });

  it('先高亮完整短语，也高亮分散的中文词语', () => {
    const pattern = matchPattern('数据库性能优化 数据库 性能 优化')!;
    expect('数据库性能优化'.match(pattern)).toEqual(['数据库性能优化']);
    expect('优化数据库的查询性能'.match(pattern)).toEqual(['优化', '数据库', '性能']);
  });

  const item = { tags: ['工具', 'Rust'], liked: true, archived: false, note_count: 0, content_type: 'article' };

  it('标签可多选并再次点击取消，忽略大小写', () => {
    expect(toggleTag(toggleTag([], '工具'), 'Rust')).toEqual(['工具', 'Rust']);
    expect(toggleTag(['工具', 'Rust'], 'rust')).toEqual(['工具']);
  });

  it('标签之间取交集，且与当前入口共同筛选', () => {
    expect(matchesLibraryView(item, 'unread', ['工具', 'rust'])).toBe(true);
    expect(matchesLibraryView(item, 'liked', ['工具', 'rust'])).toBe(true);
    expect(matchesLibraryView(item, 'liked', ['工具', '博客'])).toBe(false);
    expect(matchesLibraryView(item, 'archive', ['工具'])).toBe(false);
    const archived = { ...item, archived: true };
    expect(matchesLibraryView(archived, 'unread', ['工具'])).toBe(false);
    expect(matchesLibraryView(archived, 'liked', ['工具'])).toBe(false);
    expect(matchesLibraryView(archived, 'archive', ['工具'])).toBe(true);
    expect(matchesLibraryView({ ...item, liked: false }, 'liked', [])).toBe(false);
  });

  it('笔记入口也应用标签交集，只计入摘录和批注', () => {
    expect(matchesLibraryView({ ...item, note_count: 1 }, 'notes', ['工具'])).toBe(true);
    expect(matchesLibraryView({ ...item, content_type: 'note' }, 'notes', ['工具'])).toBe(false);
    const clip = { ...item, inspiration: { preview: '便签', url: '' } };
    expect(matchesLibraryView(clip, 'notes', [])).toBe(true);
    expect(matchesLibraryView(clip, 'unread', [])).toBe(false);
    const article = { ...item, id: 3, content_type: 'note' };
    expect(matchesLibraryView(article, 'unread', [])).toBe(true);
    expect(inspirationGroups([article], [])).toEqual([]);
    const note = { item_id: 3, body: '批注' };
    expect(inspirationGroups([article], [note])).toEqual([{ item: article, standalone: false, entries: [note] }]);
    expect(matchesLibraryView({ ...item, note_count: 1 }, 'notes', ['博客'])).toBe(false);
  });

  it('灵感独立使用文章的标签体系：独立摘录、逐条笔记过滤、搜索及无标签', () => {
    const items = [{ id: 1, tags: ['文章'], content_type: 'article' }, { id: 2, tags: ['工具'], content_type: 'note', inspiration: { preview: '摘录', url: 'https://example.com/' } }];
    const notes = [{ id: 10, item_id: 1, tags: ['工具', 'AI'], body: '想法', anchor_text: '原文' },
      { id: 11, item_id: 1, tags: [], body: '另一条', anchor_text: '' }];
    const groups = inspirationGroups(items, notes, ['工具']);
    expect(groups.map(g => [g.item.id, g.standalone, g.entries.map(e => e.id)])).toEqual([[1, false, [10]], [2, true, []]]);
    expect(inspirationGroups(items, notes, ['文章'])).toEqual([]);
    expect(inspirationGroups(items, notes, [], true)[0].entries.map(e => e.id)).toEqual([11]);
    expect(inspirationGroups(items, notes, [], false, '原文')[0].entries.map(e => e.id)).toEqual([10]);
    expect(inspirationGroups(items, notes, ['工具', 'ai'])[0].entries.map(e => e.id)).toEqual([10]);
  });

  it('灵感按每条笔记或摘录的收录时间排序，保留来源和同一篇文章的多条笔记', () => {
    const article = { id: 1, created_at: '2025-01-01' };
    const clip = { id: 2, created_at: '2026-01-02', inspiration: {} };
    const notes = [
      { id: 1, item_id: 1, created_at: '2026-01-01' },
      { id: 2, item_id: 1, created_at: '2026-01-03' },
    ];
    const groups = inspirationGroups([article, clip], notes);
    const newest = inspirationRows(groups, 'newest');
    expect(newest.map(row => row.note)).toEqual([notes[1], null, notes[0]]);
    expect(newest.map(row => row.item)).toEqual([article, clip, article]);
    expect(inspirationRows(groups, 'oldest')).toEqual([...newest].reverse());
    expect(inspirationRows(groups, 'relevance').map(row => row.note)).toEqual([...notes, null]);
  });

  it('标签数量按当前入口统计，每条收藏只计一次', () => {
    const items = [item, { ...item, tags: ['工具', '工具'], archived: true }, { ...item, tags: ['其他'], liked: false }];
    expect(countTagItems(items, 'unread', '工具')).toBe(1);
    expect(countTagItems(items, 'liked', '工具')).toBe(1);
    expect(countTagItems(items, 'archive', '工具')).toBe(1);
    expect(countTagItems(items, 'notes', '工具')).toBe(0);
  });
});

describe('标签目录单次统计', () => {
  it('按入口统计数量但保留全部文章的首次/最近使用时间，并去重大小写', () => {
    const items = [
      { tags: ['A', 'a', 'B'], created_at: '2026-01-02', archived: false },
      { tags: ['a'], created_at: '2026-01-01', archived: true },
      { tags: ['B'], created_at: '2026-01-03', archived: false },
    ];
    const names = ['A', 'B', 'C'];
    expect(tagCatalog(names, items, 'unread', [], 'count').map(x => [x.name, x.count])).toEqual([['B', 2], ['A', 1], ['C', 0]]);
    expect(tagCatalog(names, items, 'unread', [], 'oldest').map(x => x.name)).toEqual(['C', 'A', 'B']);
    expect(tagCatalog(names, items, 'unread', [], 'newest').map(x => x.name)).toEqual(['B', 'A', 'C']);
    expect(tagCatalog(names, items, 'unread', [], 'recent').map(x => x.name)).toEqual(['B', 'A', 'C']);
  });

  it('灵感统计逐条摘录和笔记，不把来源文章自身标签混入', () => {
    const clip = { id: 'clip', tags: ['A'], created_at: '2026-01-03', inspiration: {} };
    const article = { id: 'article', tags: ['来源'], created_at: '2026-01-01' };
    const notes = [{ item_id: 'article', tags: ['a'], created_at: '2026-01-02' }, { item_id: 'article', tags: ['A','a'], created_at: '2026-01-04' }];
    const groups = inspirationGroups([clip, article], notes);
    expect(tagCatalog(['A', '来源'], [], 'notes', groups, 'count')).toEqual([
      { name: 'A', count: 3, first: '2026-01-02', last: '2026-01-04' },
      { name: '来源', count: 0, first: '', last: '' },
    ]);
  });
});
