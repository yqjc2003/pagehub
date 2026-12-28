import { afterEach, describe, expect, it, vi } from 'vitest';
import { archiveSettings, archiveTargets } from '../../src/archive-settings.mjs';

describe('archive retention', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('only offers writable locations with dated snapshots', () => {
    const replica = { provider: 'baidu', mode: 'pull' };
    const locations = [{ provider: 'onedrive', mode: 'pull' }, replica, { provider: 'webdav', mode: 'push' }];
    expect(archiveTargets(locations)).toEqual([replica]);
    expect(archiveTargets([{provider: 'onedrive', mode: 'bidirectional'}])).toHaveLength(1);
  });

  it('clears stale previews and sends a preview token only after confirmation', async () => {
    const elements = new Map();
    const get = (id: string) => {
      if (!elements.has(id)) elements.set(id, {
        value: '', get valueAsNumber() { return Number(this.value); },
        append: vi.fn(), replaceChildren: vi.fn(), reportValidity: () => true,
        elements: { namedItem: (key: string) => get(key) },
      });
      return elements.get(id);
    };
    vi.stubGlobal('document', { getElementById: get, createElement: (tag: string) => get(tag) });
    const confirm = vi.fn(() => false);
    vi.stubGlobal('window', { confirm });
    const invoke = vi.fn().mockResolvedValue({ files: [{ name: 'pagehub_20200304_010203.db', size: 4096 }], token: 'fresh', kept: 5, deleted: 1 });
    const panel = archiveSettings({ invoke, blocked: () => false, setBusy: vi.fn() });
    get('archive-target').value = 'main';
    panel.configure([{ id: 'main', provider: 'onedrive', name: 'My drive', mode: 'push',
      retention: { automatic: false, recent: 5, days: 7, weeks: 4, months: 6 } }]);
    await get('archive-preview').onclick();
    expect(invoke).toHaveBeenCalledWith('manage_archives', { id: 'main', confirm: null });
    await get('archive-delete').onclick();
    expect(invoke).toHaveBeenCalledTimes(1);
    get('archive-form').oninput();
    expect(get('archive-actions').hidden).toBe(true);
    confirm.mockReturnValue(true);
    await get('archive-delete').onclick();
    expect(invoke).toHaveBeenCalledTimes(1);
    await get('archive-preview').onclick();
    await get('archive-delete').onclick();
    expect(invoke).toHaveBeenLastCalledWith('manage_archives', { id: 'main', confirm: 'fresh' });
    expect(get('archive-actions').hidden).toBe(true);
    expect(get('archive-status').textContent).toContain('已删除 1 份');
  });
});
