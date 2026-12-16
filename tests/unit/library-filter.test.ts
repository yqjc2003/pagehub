import { describe, expect, it } from 'vitest';
import { countTagItems, matchesLibraryView, matchPattern, sortLibraryResults, toggleTag } from '../../src/library-filter.mjs';

describe('桌面收藏筛选', () => {
  it('保留后端相关性顺序，仍可选择时间排序', () => {
    const hits = [2, 1, 3].map(id => ({ id, created_at: '2026-12-16' }));
    expect(sortLibraryResults([...hits], 'relevance')).toEqual(hits);
    expect(sortLibraryResults([...hits], 'newest')[0].id).toBe(3);
    expect(sortLibraryResults([...hits], 'oldest')[0].id).toBe(1);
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

  it('笔记入口也应用标签交集，保留手写文章和原有阅读笔记', () => {
    expect(matchesLibraryView({ ...item, note_count: 1 }, 'notes', ['工具'])).toBe(true);
    expect(matchesLibraryView({ ...item, content_type: 'note' }, 'notes', ['工具'])).toBe(true);
    expect(matchesLibraryView({ ...item, note_count: 1 }, 'notes', ['博客'])).toBe(false);
  });

  it('标签数量按当前入口统计，每条收藏只计一次', () => {
    const items = [item, { ...item, tags: ['工具', '工具'], archived: true }, { ...item, tags: ['其他'], liked: false }];
    expect(countTagItems(items, 'unread', '工具')).toBe(1);
    expect(countTagItems(items, 'liked', '工具')).toBe(1);
    expect(countTagItems(items, 'archive', '工具')).toBe(1);
    expect(countTagItems(items, 'notes', '工具')).toBe(0);
  });
});
