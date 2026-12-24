import { describe, expect, it, vi } from 'vitest';
import { missingImages, offlineCount, repairImages, repairReaderImage, retryOnOpen } from '../../src/image-archive.mjs';

describe('正文图片离线归档', () => {
  it('自动补图合并相同地址，限制并发，切走时不再启动下一次下载', async () => {
    const requests: string[] = [];
    let current = true;
    const run = retryOnOpen(['a', 'a', 'b', 'c', 'd', 'e'], () => current, async (key: string) => {
      requests.push(key);
    });
    current = false;
    await run;
    expect(requests).toEqual(['a', 'b', 'c', 'd']);
  });

  it('打开文章与点击占位图共用下载，失败后可手动重试', async () => {
    const invoke = vi.fn().mockRejectedValueOnce('下载失败').mockResolvedValueOnce({ hash: 'ok' });
    const first = repairReaderImage(invoke, 8, 'missing-key');
    expect(repairReaderImage(invoke, 8, 'missing-key')).toBe(first);
    await expect(first).rejects.toBe('下载失败');
    await expect(repairReaderImage(invoke, 8, 'missing-key')).resolves.toEqual({ hash: 'ok' });
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(invoke).toHaveBeenLastCalledWith('repair_reader_image', { id: 8, key: 'missing-key' });
  });

  it('批量补图等本文正在下载的单图写入完成后再检查', async () => {
    let finish!: () => void;
    const pending = new Promise<void>(resolve => { finish = resolve; });
    const invoke = vi.fn().mockReturnValueOnce(pending).mockResolvedValueOnce({ saved: 2 });
    const single = repairReaderImage(invoke, 42, 'missing-key');
    const batch = repairImages([{ id: 42, total: 2, saved: 0 }], invoke, vi.fn(), () => false);
    expect(invoke).toHaveBeenCalledTimes(1);
    finish();
    await Promise.all([single, batch]);
    expect(invoke).toHaveBeenLastCalledWith('repair_article_images', { id: 42 });
  });

  it('同一文件被多个图片地址引用时，云端补齐一次即可更新全部计数', () => {
    const row = { total: 5, saved: 1, pending_hashes: { one: 2, two: 1 } };
    expect(offlineCount(row, new Set(['one', 'one', 'other']))).toBe(3);
    expect(offlineCount(row, new Set(['one', 'two']))).toBe(4);
  });

  it('跳过完整文章，某一篇失败时继续处理，重试只处理剩余缺图', async () => {
    const rows = [{ id: 1, total: 3, saved: 1 }, { id: 2, total: 1, saved: 1 }, { id: 3, total: 5, saved: 0 }];
    const invoke = vi.fn().mockRejectedValueOnce('正文已更改').mockResolvedValueOnce({ saved: 5 });
    const progress = vi.fn();
    await repairImages(rows, invoke, progress, () => false);
    expect(invoke.mock.calls).toEqual([['repair_article_images', { id: 1 }], ['repair_article_images', { id: 3 }]]);
    expect(rows[0]).toMatchObject({ error: '正文已更改' });
    expect(missingImages(rows)).toBe(2);
    expect(progress).toHaveBeenLastCalledWith(rows[2], 2, 2, false);
    invoke.mockResolvedValueOnce({ saved: 3 });
    await repairImages(rows, invoke, progress, () => false);
    expect(invoke).toHaveBeenCalledTimes(3);
    expect(invoke).toHaveBeenLastCalledWith('repair_article_images', { id: 1 });
    expect(missingImages(rows)).toBe(0);
  });

  it('停止后保留已完成结果，不发起下一篇下载', async () => {
    const rows = [{ id: 1, total: 2, saved: 0 }, { id: 2, total: 2, saved: 0 }];
    const invoke = vi.fn().mockResolvedValue({ saved: 1 });
    await repairImages(rows, invoke, vi.fn(), () => invoke.mock.calls.length > 0);
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(missingImages(rows)).toBe(3);
  });
});
