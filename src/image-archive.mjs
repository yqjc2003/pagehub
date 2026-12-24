export function offlineCount(row, loaded) {
  let count = row.saved;
  for (const hash of loaded) count += row.pending_hashes[hash] || 0;
  return count;
}

export function missingImages(rows) {
  return rows.reduce((sum, row) => sum + row.total - row.saved, 0);
}

const activeImages = new Map();
const activeBatches = new Set();

// Reopening an article or clicking a repeated image shares the same download.
export function repairReaderImage(invoke, id, key) {
  if (activeBatches.has(id)) return Promise.reject(new Error('正在批量补齐本文图片'));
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
      await repair(next.value);
    }
  }
  await Promise.all(Array.from({ length: 4 }, worker));
}

// Each article is its own commit. The next run only queues remaining gaps.
export async function repairImages(rows, invoke, onProgress, shouldStop) {
  const queue = rows.filter(row => row.saved < row.total);
  for (const [index, row] of queue.entries()) {
    if (shouldStop()) break;
    onProgress(row, index, queue.length, true);
    activeBatches.add(row.id);
    try {
      // Don't start a competing article-wide transaction while a single
      // download is still writing the corresponding image reference.
      const jobs = activeImages.get(row.id);
      if (jobs) await Promise.allSettled(jobs.values());
      const result = await invoke('repair_article_images', { id: row.id });
      Object.assign(row, result, { error: '' });
    } catch (error) {
      row.error = String(error);
    } finally {
      activeBatches.delete(row.id);
    }
    onProgress(row, index + 1, queue.length, false);
  }
}

export function initImageArchive(invoke, onUpdated) {
  const byId = id => document.getElementById(id);
  const dialog = byId('image-archive-dialog');
  const summary = byId('image-archive-summary');
  const menu = byId('open-image-archive');
  const list = byId('image-archive-list');
  const progress = byId('image-archive-progress');
  const start = byId('start-image-repair');
  const rescan = byId('rescan-images');
  const readerInfo = byId('reader-image-archive');
  const count = byId('reader-image-count');
  const repair = byId('repair-reader-images');
  let readerId = null;
  let generation = 0;
  let scope = null;
  let rows = [];
  let running = false;
  let stopping = false;
  let lastArticle = false;
  let scanVersion = 0;
  let unread = false;

  function watchReader(id) {
    const version = ++generation;
    readerId = id;
    readerInfo.hidden = true;
    count.removeAttribute('title');
    if (id == null) return;
    const loaded = new Set();
    let row;
    function show() {
      if (generation !== version || !row?.total) return;
      const saved = offlineCount(row, loaded);
      readerInfo.hidden = false;
      count.textContent = `已离线保存 ${saved}/${row.total} 张图片`;
      repair.hidden = saved === row.total;
    }
    const ready = invoke('scan_image_archive', { id }).then(([result]) => {
      row = result;
      show();
      return row?.pending_hashes;
    }).catch(error => {
      if (generation !== version) return;
      readerInfo.hidden = repair.hidden = false;
      count.textContent = '无法检查离线图片';
      count.title = String(error);
    });
    function markLoaded(hash) {
      loaded.add(hash);
      if (row?.pending_hashes[hash]) show();
    }
    return { ready, markLoaded };
  }

  function renderRow(row, active = false) {
    const entry = row.entry;
    entry.toggleAttribute('data-active', active);
    const title = document.createElement('strong');
    title.textContent = row.title;
    const status = document.createElement('span');
    status.textContent = active ? '正在补齐…' : `已离线 ${row.saved}/${row.total}`;
    entry.replaceChildren(title, status);
    if (!active && row.saved < row.total) {
      const detail = document.createElement('small');
      detail.textContent = row.error || Object.entries(row.failures).map(([reason, n]) => `${reason} ${n} 张`).join('，');
      if (detail.textContent) entry.append(detail);
    }
  }

  async function check() {
    const version = ++scanVersion;
    rows = [];
    start.disabled = rescan.disabled = true;
    start.textContent = scope == null ? '批量补齐' : '补齐图片';
    progress.hidden = list.hidden = true;
    list.replaceChildren();
    summary.textContent = '正在检查正文和本地图片…';
    try {
      const result = await invoke('scan_image_archive', { id: scope });
      if (version !== scanVersion) return;
      rows = result.filter(row => row.total > row.saved);
      const missing = missingImages(rows);
      summary.textContent = missing ? `${rows.length} 篇文章有 ${missing} 张图片待补齐` : '未发现缺失或损坏的正文图片。';
      for (const row of rows) {
        row.entry = document.createElement('li');
        renderRow(row);
        list.append(row.entry);
      }
      list.hidden = !missing;
      if (!missing) start.textContent = '完成';
      start.disabled = false;
    } catch (error) {
      if (version === scanVersion) summary.textContent = '检查失败，' + String(error);
    } finally {
      if (version === scanVersion) rescan.disabled = false;
    }
  }

  function open(id) {
    dialog.showModal();
    if (running) return;
    menu.textContent = '离线图片';
    if (unread && scope === id) { unread = false; return; }
    unread = false;
    scope = id;
    byId('image-archive-heading').textContent = id == null ? '离线图片' : '本文离线图片';
    check();
  }

  start.addEventListener('click', async () => {
    if (running) {
      if (lastArticle) { dialog.close(); return; }
      stopping = start.disabled = true;
      summary.textContent = '处理完当前文章后停止，已保存的图片会保留。';
      return;
    }
    const before = missingImages(rows);
    if (!before) { dialog.close(); return; }
    running = rescan.disabled = true;
    stopping = progress.hidden = false;
    menu.textContent = '离线图片 · 补齐中';
    await repairImages(rows, invoke, (row, done, total, active) => {
      if (active) {
        lastArticle = done + 1 === total;
        start.textContent = lastArticle ? '在后台继续' : '停止';
      }
      renderRow(row, active);
      progress.max = total;
      progress.value = done;
      if (!stopping) summary.textContent = `已处理 ${done}/${total} 篇，已补齐 ${before - missingImages(rows)} 张图片`;
      if (!active && !row.error && row.id === readerId) onUpdated(row.id);
    }, () => stopping);
    const remaining = missingImages(rows);
    summary.textContent = `${stopping ? '已停止，' : ''}已补齐 ${before - remaining} 张图片` +
      (remaining ? `，还有 ${remaining} 张未保存。` : '，全部可离线阅读。');
    running = rescan.disabled = false;
    start.disabled = false;
    start.textContent = remaining ? (stopping ? '继续补齐' : '重试未保存的图片') : '完成';
    unread = !dialog.open;
    menu.textContent = unread ? '离线图片 · 查看结果' : '离线图片';
  });
  menu.addEventListener('click', () => {
    byId('settings-menu').open = false;
    open(null);
  });
  repair.addEventListener('click', () => open(readerId));
  rescan.addEventListener('click', check);
  byId('close-image-archive').addEventListener('click', () => dialog.close());
  return watchReader;
}
