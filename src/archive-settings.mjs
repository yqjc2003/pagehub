export function archiveTargets(locations) {
  return locations.filter((item, index) => ['onedrive', 'baidu'].includes(item.provider)
    && (index > 0 || item.mode !== 'pull'));
}

const counts = ['recent', 'days', 'weeks', 'months'];
function size(bytes) {
  return bytes < 1048576 ? Math.ceil(bytes / 1024) + ' KiB' : (bytes / 1048576).toFixed(1) + ' MiB';
}

export function archiveSettings({ invoke, blocked, setBusy }) {
  const el = id => document.getElementById('archive-' + id);
  const form = el('form');
  const target = el('target');
  const status = el('status');
  let locations = [];
  let preview = null;
  let busy = false;
  const selected = () => locations.find(item => item.id === target.value);
  const controls = () => ({
    automatic: el('auto').checked,
    ...Object.fromEntries(counts.map(key => [key, form.elements.namedItem(key).valueAsNumber])),
  });
  function clear(message = '') {
    preview = null;
    el('actions').hidden = true;
    el('files').hidden = true;
    el('files').replaceChildren();
    status.textContent = message;
  }
  function load() {
    clear();
    if (!selected()) return;
    const policy = selected().retention;
    for (const key of counts) form.elements.namedItem(key).value = policy[key];
    el('auto').checked = policy.automatic;
  }
  target.onchange = load;
  form.oninput = () => clear();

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
  form.onsubmit = event => {
    event.preventDefault();
    const policy = controls();
    const item = selected();
    if (!item || !form.reportValidity()) return;
    if (policy.automatic && !window.confirm('保存后，「' + item.name + '」下次归档时将按此规则自动删除旧快照。确定保存？')) return;
    return perform('正在保存…', async () => {
      await invoke('save_retention', { id: item.id, policy });
      item.retention = policy;
      status.textContent = '保留策略已保存。';
    });
  };
  el('preview').onclick = () => {
    if (!form.reportValidity()) return;
    const item = selected();
    if (Object.entries(controls()).some(([key, value]) => item.retention[key] !== value)) {
      clear('请先保存修改后的策略，再预览清理结果。');
      return;
    }
    return perform('正在核对云端快照和图片…', async () => {
      preview = await invoke('manage_archives', { id: item.id, confirm: null });
      const { files, kept } = preview;
      const bytes = files.reduce((sum, f) => sum + f.size, 0);
      status.textContent = '已校验 ' + preview.verified_images + ' 张云端图片。保留 ' + kept + ' 份历史快照，' + (files.length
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
      load();
    },
  };
}
