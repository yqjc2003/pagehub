export function archiveTargets(locations) {
  return locations.filter((item, index) => ['onedrive', 'baidu'].includes(item.provider)
    && (index > 0 || item.mode !== 'pull'));
}

function size(bytes) {
  return bytes < 1048576 ? Math.ceil(bytes / 1024) + ' KiB' : (bytes / 1048576).toFixed(1) + ' MiB';
}

export function archiveSettings({ invoke, blocked, setBusy }) {
  const el = id => document.getElementById('archive-' + id);
  const target = el('target');
  const status = el('status');
  let locations = [];
  let preview = null;
  let busy = false;
  const selected = () => locations.find(item => item.id === target.value);
  function clear(message = '') {
    preview = null;
    el('actions').hidden = true;
    el('files').hidden = true;
    el('files').replaceChildren();
    status.textContent = message;
  }
  target.onchange = () => clear();

  async function perform(message, action) {
    if (busy || !selected()) return;
    if (blocked()) {
      status.textContent = '请先完成当前同步、还原或冲突处理。';
      return;
    }
    busy = true;
    el('fields').disabled = true;
    setBusy(true);
    clear(message);
    try {
      await action();
    } catch (error) {
      clear(String(error) + '。如已开始清理，请重新预览剩余文件。');
    } finally {
      busy = false;
      el('fields').disabled = false;
      setBusy(false);
    }
  }
  el('preview').onclick = () => {
    const item = selected();
    return perform('正在核对云端快照…', async () => {
      preview = await invoke('manage_archives', { id: item.id, confirm: null });
      const { files, kept } = preview;
      const bytes = files.reduce((sum, f) => sum + f.size, 0);
      status.textContent = '保留 ' + kept + ' 份历史快照，' + (files.length
        ? '将删除 ' + files.length + ' 份，共 ' + size(bytes) + '。' : '没有需要删除的文件。');
      const list = el('files');
      for (const file of files) {
        const row = document.createElement('li');
        const amount = document.createElement('span');
        amount.textContent = size(file.size);
        row.append(file.name, amount);
        list.append(row);
      }
      list.hidden = el('actions').hidden = !files.length;
    });
  };
  el('delete').onclick = () => {
    if (!preview?.files.length) return;
    const item = selected();
    const token = preview.token;
    if (!window.confirm('确定从「' + item.name + '」删除以上 ' + preview.files.length + ' 份历史快照？PageHub 无法撤销此操作。')) return;
    return perform('正在重新核对并清理…', async () => {
      const result = await invoke('manage_archives', { id: item.id, confirm: token });
      status.textContent = '已删除 ' + result.deleted + ' 份历史快照，保留 ' + result.kept + ' 份。';
    });
  };
  return {
    configure(items) {
      const last = target.value;
      locations = archiveTargets(items);
      el('settings').hidden = !locations.length;
      target.replaceChildren();
      for (const item of locations) {
        const option = document.createElement('option');
        option.value = item.id;
        option.textContent = item.name + (item === items[0] ? ' · 主库' : ' · 从库');
        target.append(option);
      }
      if (locations.some(item => item.id === last)) target.value = last;
      clear();
    },
  };
}
