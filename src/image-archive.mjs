const activeImages = new Map();

// Reopening an article or rendering a repeated image shares the same download.
export function repairReaderImage(invoke, id, key) {
  if (!activeImages.has(id)) activeImages.set(id, new Map());
  const jobs = activeImages.get(id);
  if (!jobs.has(key)) {
    const job = invoke('repair_reader_image', { id, key }).finally(() => {
      jobs.delete(key);
      if (!jobs.size) activeImages.delete(id);
    });
    jobs.set(key, job);
  }
  return jobs.get(key);
}

export async function retryOnOpen(keys, isCurrent, repair) {
  const queue = new Set(keys).values();
  async function worker() {
    while (isCurrent()) {
      const next = queue.next();
      if (next.done) return;
      try { await repair(next.value); } catch { /* Retry on the next open. */ }
    }
  }
  await Promise.all(Array.from({ length: 4 }, worker));
}

export function readerNotice(note = '') {
  return (note || '').replace(/有\s*\d+\s*张图片无法保存(?:（[^。]*?）)?(?:，正文中将显示替代文字)?。/gu, '').trim();
}
