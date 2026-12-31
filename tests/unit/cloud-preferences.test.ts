import { expect, it } from 'vitest';
import { snapshotPreferences } from '../../src/cloud-preferences.mjs';

it('阅读与滚动不改变云端快照，本机恢复前的安全副本保留进度', () => {
  const data = new Map([['reader-settings', 'dark'], ['sync-success-a', '123'], ['ai-diagnostics-enabled', 'true']]);
  const storage = {
    get length() { return data.size; },
    key: (i: number) => [...data.keys()][i],
    getItem: (key: string) => data.get(key),
  };
  const before = snapshotPreferences(storage);
  expect(before).toEqual({ 'reader-settings': 'dark' });
  for (const id of ['42', '00000000-0000-4000-8000-000000000001']) {
    const key = 'reader-position:' + id + ':https://example.org/';
    for (const progress of ['0', '500']) {
      data.set(key, progress);
      expect(snapshotPreferences(storage)).toEqual(before);
      expect(snapshotPreferences(storage, { includePositions: true })).toMatchObject({ [key]: progress });
    }
  }
});
