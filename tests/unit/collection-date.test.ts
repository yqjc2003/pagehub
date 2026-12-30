import { describe, expect, it } from 'vitest';
import { collectionDate, noteTime } from '../../src/collection-date.mjs';

describe('收藏与灵感日期', () => {
  it('SQLite UTC 与带时区的 ISO 表示同一时刻时显示一致', () => {
    const legacy = '2026-12-28 12:30:00';
    for (const iso of ['2026-12-28T12:30:00Z', '2026-12-28T20:30:00+08:00']) {
      expect(noteTime(iso)).toBe(noteTime(legacy));
      expect(collectionDate(iso)).toBe(collectionDate(legacy));
      expect(iso).not.toBe(noteTime(iso));
    }
  });
  it('保留无法解析的历史值', () => {
    expect(collectionDate('unknown')).toBe('unknown');
    expect(noteTime('unknown')).toBe('unknown');
  });
});
