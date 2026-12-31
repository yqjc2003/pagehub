import { describe, expect, it, vi } from 'vitest';
import { createRepairGate, readerNotice, repairReaderImage, retryOnOpen } from '../../src/image-archive.mjs';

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

  it('重复打开文章共用下载，失败后可再次重试', async () => {
    const invoke = vi.fn().mockRejectedValueOnce('下载失败').mockResolvedValueOnce({ hash: 'ok' });
    const first = repairReaderImage(invoke, 8, 'missing-key');
    expect(repairReaderImage(invoke, 8, 'missing-key')).toBe(first);
    await expect(first).rejects.toBe('下载失败');
    await expect(repairReaderImage(invoke, 8, 'missing-key')).resolves.toEqual({ hash: 'ok' });
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(invoke).toHaveBeenLastCalledWith('repair_reader_image', { id: 8, key: 'missing-key' });
  });

  it('重试失败保持静默，继续加载其他图片，下次打开再次尝试', async () => {
    const repair = vi.fn().mockRejectedValue('offline');
    for (let i = 0; i < 2; i++) await retryOnOpen(['a','b','c','d','e'], () => true, repair);
    expect(repair).toHaveBeenCalledTimes(10);
  });

  it('隐藏图片归档提示，保留其他正文提示', () => {
    expect(readerNotice('正文不完整。有 2 张图片无法保存（下载失败），正文中将显示替代文字。')).toBe('正文不完整。');
    expect(readerNotice('有 5 张图片无法保存。')).toBe('');
  });
});

describe('阅读后补图', () => {
  it.each(['scroll-first', 'time-first', 'cancel'])('%s', async order => {
    vi.useFakeTimers();
    try {
      const gate = createRepairGate();
      const start = vi.fn();
      gate.ready.then(allowed => { if (allowed) start(); });
      if (order !== 'time-first') gate.scroll();
      await vi.advanceTimersByTimeAsync(4999);
      expect(start).not.toHaveBeenCalled();
      if (order === 'cancel') gate.cancel();
      await vi.advanceTimersByTimeAsync(1);
      expect(start).toHaveBeenCalledTimes(order === 'scroll-first' ? 1 : 0);
      gate.scroll();
      gate.scroll();
      await vi.advanceTimersByTimeAsync(5000);
      expect(start).toHaveBeenCalledTimes(order === 'cancel' ? 0 : 1);
    } finally { vi.useRealTimers(); }
  });
});
