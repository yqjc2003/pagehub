// Either condition may arrive first. Each opened article gets its own gate.
export function createRepairGate() {
  let elapsed = false;
  let scrolled = false;
  let finish;
  const ready = new Promise(resolve => { finish = resolve; });
  const timer = setTimeout(() => {
    elapsed = true;
    if (scrolled) finish(true);
  }, 5000);
  return {
    ready,
    scroll() {
      scrolled = true;
      if (elapsed) finish(true);
    },
    cancel() {
      clearTimeout(timer);
      finish(false);
    },
  };
}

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
  // Older versions prefixed image failures with the same warning used for
  // missing body text. Remove that prefix together with its image report.
  return (note || '')
    .replace(/(?:本次获取的内容不完整，已保留原有正文和图片。)?有\s*\d+\s*张图片无法保存(?:（[^。]*?）)?(?:，正文中将显示替代文字)?。/gu, '')
    .replace(/正文较长，已保留本地转换的完整 Markdown；AI 分析了正文中的部分片段。|AI 摘要为空或过长；已保留提取的内容，可手工填写摘要和标签。|AI 格式结果不完整或修改了原文，已保留本地转换的 Markdown。|未配置 AI，已(?:保留原简介|使用网页提供的信息作为简介)。/gu, '')
    .trim();
}
