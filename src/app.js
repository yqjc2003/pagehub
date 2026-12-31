import { bookmarkType, initContentEditor, isLinkOnlyType } from './content-editor.mjs';
import { parseBookmarks } from './bookmarks.mjs';
import { snapshotPreferences } from './cloud-preferences.mjs';
import { captureReadingPosition, readingScrollTop } from './reader-position.mjs';
import { selectionAnchor, imageAnchor, findAnnotation, annotationsAtPoint } from './annotation-anchor.mjs';
import { measureReadingText, estimateReadingProgress } from './reading-estimate.mjs';
import { tagCatalog, matchesLibraryView, matchPattern, sortLibraryResults, toggleTag, inspirationGroups, inspirationRows } from './library-filter.mjs';
import { initialBackupProvider } from './backup-provider.mjs';
import { createCloudScheduler, createReplicaScheduler, cloudSyncBlocked } from './cloud-scheduler.mjs';
import { initColumnResize } from './column-resize.mjs';
import { repeatsReaderTitle } from './reader-title.mjs';
import { readerNoticePresentation } from './reader-notice.mjs';
import { createRepairGate, repairReaderImage, retryOnOpen } from './image-archive.mjs';
import { updateAiTrace } from './ai-trace.mjs';
import { decodeBodySource, encodeBodySource } from './html-source.mjs';
import { initSettingsHub } from './settings-hub.mjs';
import { noteTime, collectionDate } from './collection-date.mjs';

const appWindow = window.__TAURI__.window.getCurrentWindow();
document.querySelector('#window-minimize').addEventListener('click', () => appWindow.minimize());
document.querySelector('#window-maximize').addEventListener('click', () => appWindow.toggleMaximize());
document.querySelector('#window-close').addEventListener('click', () => appWindow.close());
document.querySelectorAll('[data-resize]').forEach((edge) => edge.addEventListener('mousedown', (event) => {
  if (event.button === 0) appWindow.startResizeDragging(edge.dataset.resize);
}));

initColumnResize(document.querySelector('.workspace'));
initSettingsHub(document);

const libraryToolbar = document.querySelector('.library-toolbar');
for (const area of [document.querySelector('.window-drag-area'), libraryToolbar, document.querySelector('.reader-actions')]) {
  area.addEventListener('mousedown', (event) => {
    if (event.button !== 0 || event.target.closest('button, input, select, textarea, a, summary, details')) return;
    if (event.detail === 2) appWindow.toggleMaximize();
    else if (event.detail === 1) appWindow.startDragging();
  });
}

const compactNavigation = window.matchMedia('(max-width: 820px)');
const sidebar = document.querySelector('#sidebar');
const sidebarToggles = document.querySelectorAll('.sidebar-toggle');
function setSidebarOpen(open, restoreFocus = false) {
  document.body.classList.toggle('sidebar-open', open);
  sidebarToggles.forEach((button) => {
    button.setAttribute('aria-expanded', String(open));
    button.setAttribute('aria-label', open ? '关闭导航' : '打开导航');
  });
  if (open) sidebar.querySelector('.nav-item.active')?.focus();
  else if (restoreFocus && compactNavigation.matches) {
    const activeArea = document.body.classList.contains('reading-active') ? '#reader' : '#library';
    document.querySelector(`${activeArea} .sidebar-toggle`)?.focus();
  }
}
sidebarToggles.forEach((button) => button.addEventListener('click', () => setSidebarOpen(!document.body.classList.contains('sidebar-open'))));
document.addEventListener('click', (event) => {
  if (!document.body.classList.contains('sidebar-open') || sidebar.contains(event.target) || event.target.closest('.sidebar-toggle')) return;
  setSidebarOpen(false);
});
document.addEventListener('keydown', (event) => {
  if (event.key === 'Escape' && document.body.classList.contains('sidebar-open') && !document.querySelector('dialog[open]')) {
    event.preventDefault();
    setSidebarOpen(false, true);
  }
});
sidebar.addEventListener('click', (event) => {
  if (!event.target.closest('.nav-item, .tag-filter')) return;
  if (window.matchMedia('(max-width: 1000px)').matches) document.body.classList.remove('reading-active');
  if (compactNavigation.matches) setSidebarOpen(false, true);
});
compactNavigation.addEventListener('change', () => setSidebarOpen(false));

const { invoke } = window.__TAURI__.core;
const aiTraceDialog = document.querySelector('#ai-trace-dialog');
let latestAiTrace = null;
function renderAiTrace() {
  const trace = latestAiTrace;
  document.querySelector('#ai-trace-status').textContent = trace ? trace.label + ' · ' + trace.status : '本次会话暂无调用记录。';
  document.querySelector('#ai-trace-prompt').value = trace?.prompt || '';
  document.querySelector('#ai-trace-reasoning').value = trace ? (trace.reasoning || '服务尚未返回思考记录，或该服务未提供。') : '';
  document.querySelector('#ai-trace-result').value = trace?.result || '';
}
document.querySelector('#close-ai-trace').addEventListener('click', () => aiTraceDialog.close());
document.querySelector('#clear-ai-trace').addEventListener('click', () => {
  latestAiTrace = null;
  renderAiTrace();
});
document.querySelector('#open-ai-trace').addEventListener('click', () => {
  renderAiTrace();
  aiTraceDialog.showModal();
});
window.__TAURI__.event.listen('ai-call-trace', ({ payload }) => {
  latestAiTrace = updateAiTrace(latestAiTrace, payload);
  renderAiTrace();
}).catch(() => {});
const cloudAuthForm = document.querySelector('#cloud-auth-form');
const backupDialog = document.querySelector('#backup-dialog');
let baiduAuthorizationUrl = '';
const cloudEl = id => document.getElementById(id);
let locations = [];
let editing = null;
let cloudSyncRunning = false;
let restoreRunning = false;
let cloudConflict = null;
let observedClock = null;
const savedBackupProvider = localStorage.getItem('backup-provider');
const providerOf = item => item.provider;
const providerLabels = { baidu:'百度网盘', onedrive:'OneDrive', webdav:'WebDAV' };
let oneDriveClientId = '';
let oneDriveLogin = null;
let baiduLogin = null;
let locationOperations = 0;
async function locationOperation(work) {
  locationOperations++;
  try { return await work(); } finally { locationOperations--; }
}
function cancelBaiduLogin() {
  if (!baiduLogin) return;
  baiduLogin = null;
  baiduAuthorizationUrl = '';
  locationOperation(() => invoke('baidu_cancel_authorization')).catch(() => {});
}
function cancelOneDriveLogin() {
  if (!oneDriveLogin) return;
  oneDriveLogin = null;
  invoke('onedrive_cancel').catch(() => {});
  setOneDriveBusy(false);
}
backupDialog.addEventListener('close', () => {
  cancelOneDriveLogin();
  cancelBaiduLogin();
  editorOpen = false;
  editing = null;
});
let provider = initialBackupProvider(savedBackupProvider, false);
let editorOpen = false;
const backupBody = backupDialog.querySelector('.backup-body');
let syncIssue = '';
let replicaIssue = false;
let syncPending = false;
const syncMarks = {
  off: 'M5 4l14 17', busy: 'M9 12l3-3 3 3m-3-3v7',
  pending: 'M12 9v4l2 1', error: 'M12 9v4m0 2.5v.1', ok: 'M8.5 12.5l2.5 2.5 5-5',
};
function renderSyncIndicator() {
  const primary = locations[0];
  const icon = cloudEl('sync-indicator');
  const last = primary && localStorage.getItem('sync-success-' + primary.id);
  const [state, label] = cloudSyncRunning ? ['busy', '正在同步']
    : cloudConflict ? ['error', '同步冲突']
    : syncIssue ? ['error', syncIssue]
    : !primary ? ['off', '未配置云同步']
    : primary.expired ? ['error', '云同步授权已过期']
    : replicaIssue || locations.some(item => item.backupPaused) ? ['error', '从库备份异常']
    : syncPending ? ['pending', '有待同步的修改']
    : !primary.enabled ? ['off', '自动同步已关闭']
    : primary.synced != null ? ['ok', '主库已同步'] : ['pending', '等待同步'];
  icon.dataset.state = state;
  cloudEl('sync-mark').setAttribute('d', syncMarks[state]);
  icon.title = label + (last ? ' · 上次主库同步 ' + new Date(Number(last)).toLocaleString() : '');
  icon.setAttribute('aria-label', icon.title);
}
function updateBackupProvider() {
  renderSyncIndicator();
  const manual = provider === 'manual';
  cloudEl('backup-tabs').hidden = editorOpen;
  cloudEl('tab-cloud').setAttribute('aria-pressed', String(!manual));
  cloudEl('tab-local').setAttribute('aria-pressed', String(manual));
  cloudEl('backup-form').hidden = !manual;
  cloudEl('cloud-panel').hidden = manual || editorOpen;
  cloudEl('location-editor').hidden = !editorOpen;
  cloudAuthForm.hidden = provider !== 'baidu';
  cloudEl('onedrive-form').hidden = provider !== 'onedrive';
  cloudEl('webdav-form').hidden = provider !== 'webdav';
  cloudEl('sync-all').hidden = !locations.length || !cloudEl('cloud-recovery').hidden;
  cloudEl('sync-all').disabled = cloudSyncRunning || restoreRunning;
  cloudEl('restore-backup').disabled = cloudSyncRunning || restoreRunning;
  cloudEl('add-location').classList.toggle('primary', !locations.length);
  cloudEl('location-title').textContent = locations.length ? '备份位置' : '连接百度网盘、OneDrive 或 WebDAV';
}
function showBackupOverview(next = provider) {
  cancelOneDriveLogin();
  cancelBaiduLogin();
  provider = next;
  editorOpen = false;
  editing = null;
  cloudEl('webdav-password').value = '';
  cloudEl('cloud-callback').value = '';
  cloudEl('cloud-auth-step').hidden = true;
  updateBackupProvider();
  backupBody.scrollTop = 0;
}
function editLocation(item = null, selected = provider) {
  cancelOneDriveLogin();
  cancelBaiduLogin();
  editing = item;
  const k = item ? providerOf(item) : selected;
  provider = k;
  editorOpen = true;
  const form = k === 'baidu' ? cloudAuthForm : cloudEl(k+'-form');
  form.reset();
  const label = providerLabels[k];
  if (k === 'onedrive') {
    cloudEl('onedrive-authorize').hidden = !item;
    cloudEl('onedrive-save').textContent = item ? '保存设置' : '连接 OneDrive';
    cloudEl('onedrive-status').textContent = '';
    cloudEl('onedrive-client').value = item?.clientId || oneDriveClientId;
    cloudEl('onedrive-config').hidden = !!cloudEl('onedrive-client').value;
  }
  cloudEl('location-heading').textContent = item ? '编辑位置 · '+label : locations.length ? '添加从库' : '添加主库';
  cloudEl('location-types').hidden = !!item;
  cloudEl('location-actions').hidden = !item;
  cloudEl('cloud-auth-status').textContent = '';
  cloudEl('webdav-status').textContent = '';
  cloudEl('cloud-auth-step').hidden = true;
  cloudEl('cloud-authorize').classList.toggle('primary', !item);
  cloudEl('cloud-authorize').type = item ? 'button' : 'submit';
  cloudEl('baidu-save').type = item ? 'submit' : 'button';
  cloudEl('webdav-options').open = !!item?.dav?.insecure;
  cloudEl('webdav-password').placeholder = item?.dav ? '留空沿用已保存的密码' : '请输入密码';
  document.querySelectorAll('[data-provider]').forEach(button => button.setAttribute('aria-pressed', String(button.dataset.provider === k)));
  backupBody.scrollTop = 0;
  let suggested = label;
  for (let n = 2; locations.some(location => location.name === suggested); n++) suggested = label+' '+n;
  cloudEl(k+'-name').value = item?.name ?? suggested;
  cloudEl(k+'-enabled').checked = item?.enabled ?? true;
  cloudEl(k+'-mode').value = item?.mode ?? 'bidirectional';
  cloudEl(k+'-mode').closest('label').hidden = !!locations.length && item !== locations[0];
  cloudEl('baidu-save').hidden = !(item && !item.dav);
  cloudEl('cloud-authorize').textContent = item && !item.dav ? '重新授权' : '连接百度网盘';
  if (item?.dav) {
    cloudEl('webdav-url').value = item.dav.url;
    cloudEl('webdav-username').value = item.dav.username;
    cloudEl('webdav-insecure').checked = item.dav.insecure;
  }
  updateBackupProvider();
}
function chooseBackup(next) {
  localStorage.setItem('backup-provider', next);
  showBackupOverview(next);
}
cloudEl('tab-cloud').onclick = () => chooseBackup(locations.length ? providerOf(locations[0]) : 'baidu');
cloudEl('tab-local').onclick = () => chooseBackup('manual');
cloudEl('add-location').onclick = () => editLocation();
document.querySelectorAll('[data-provider]').forEach(button => {
  button.onclick = () => { if (provider !== button.dataset.provider) editLocation(null, button.dataset.provider); };
});
document.querySelectorAll('[data-backup-cancel]').forEach(button => {
  button.onclick = () => { showBackupOverview(); cloudEl('add-location').focus(); };
});
const syncResult = cloudEl('sync-result');
const contentDialog = document.querySelector('#add-dialog');
const editingLibrary = () => contentDialog.open || readerEditing || readerSaving;
const syncBlocked = () => cloudSyncBlocked({
  syncing: cloudSyncRunning, restoring: restoreRunning, libraryEditing: editingLibrary(),
  locationEditing: backupDialog.open && editorOpen, locationOperations,
  authorizing: !!oneDriveLogin || !!baiduLogin,
});
const scheduler = createCloudScheduler({
  run: () => runCloudSync(true),
  blocked: syncBlocked,
  onPending: () => {
    if (!cloudSyncRunning && !cloudConflict) syncResult.textContent = '有待同步的修改。';
  },
});
const replicaScheduler = createReplicaScheduler({
  run: () => runReplicas(null),
  blocked: syncBlocked,
});
async function runReplicas(target) {
  if (!locations.length) return;
  if (syncBlocked()) {
    if (!target) replicaScheduler.schedule(Date.now() + 5000);
    else syncResult.textContent = '正在编辑或同步，请完成当前操作后再备份。';
    return;
  }
  if (cloudConflict || editingLibrary()) {
    if (target) syncResult.textContent = cloudConflict ? '请先解决主库同步冲突。' : '请先保存或关闭编辑器。';
    return;
  }
  const primary = locations[0];
  if (!target && !primary.enabled) return;
  cloudSyncRunning = true;
  updateBackupProvider();
  syncResult.textContent = '正在备份到从库…';
  cloudEl('cloud-progress-text').textContent = '';
  try {
    const report = await invoke('cloud_replicas', { localStorage: snapshotPreferences(localStorage), primaryId: primary.id, target });
    updateReplicaStatus(report);
    replicaScheduler.schedule(report.next_replica_ms);
    replicaIssue = report.messages.some(s => s.includes('备份失败'));
    if (report.pending) {
      syncPending = true;
      scheduler.retry();
    }
    syncResult.textContent = report.messages.join('\n') || (report.pending ? '本地有修改，请先同步主库。' : '从库暂无待备份的修改。');
    if (report.messages.some(s => s.includes('备份失败'))) libraryMessage.textContent = syncResult.textContent;
  } catch (error) {
    replicaIssue = true;
    syncResult.textContent = libraryMessage.textContent = '从库备份失败：' + error;
    if (!target) replicaScheduler.schedule(/主库同步文件尚未通过校验|本机内容与主库上次确认的版本不一致/.test(String(error)) ? null : Date.now() + 300_000);
  } finally {
    cloudSyncRunning = false;
    cloudEl('cloud-progress-container').hidden = true;
    updateBackupProvider();
  }
}
function notifyEditing() {
  invoke('cloud_editing', { editing: contentDialog.open || readerEditing }).catch(error => { syncResult.textContent = String(error); });
}
new MutationObserver(notifyEditing).observe(contentDialog, { attributes: true, attributeFilter: ['open'] });
window.__TAURI__.event.listen('sync-clock-changed', ({ payload }) => {
  observedClock = payload;
  syncPending = payload !== locations[0]?.synced;
  renderSyncIndicator();
  if (!restoreRunning && !cloudConflict && payload !== locations[0]?.synced) scheduler.changed();
});
async function updateMinimized() {
  scheduler.minimize(await appWindow.isMinimized());
}
appWindow.onResized(updateMinimized);
document.addEventListener('visibilitychange', updateMinimized);
function locationDetail(item, index) {
  const label = providerLabels[providerOf(item)];
  return [item.dav?.url || (item.name === label ? '' : label),item.expired ? '授权已过期' : item.backupPaused ? '从库自动重试已暂停' : item.enabled ? '自动同步已开启' : '自动同步已关闭',index ? '只写' : ({pull:'只读',push:'只写',bidirectional:'双向'})[item.mode]].filter(Boolean).join(' · ');
}
function updateReplicaStatus(report) {
  for (const state of report.replica_status || []) {
    const index = locations.findIndex(item => item.id === state.id);
    if (index < 1) continue;
    const item = locations[index];
    item.backupPaused = state.paused;
    item.synced = state.synced;
    const row = [...cloudEl('locations').children].find(el => el.dataset.locationId === item.id);
    if (row) row.querySelector('small').textContent = locationDetail(item, index);
  }
}
async function reloadLocations() {
  oneDriveClientId = await invoke('onedrive_client_id');
  const legacy = { selected: savedBackupProvider || '', mode: localStorage.getItem('backup-mode-baidu') || 'bidirectional' };
  for (const k of ['webdav','baidu']) legacy[k] = localStorage.getItem('backup-enabled-'+k) ?? String(savedBackupProvider === k);
  const previous = locations[0]?.id;
  locations = await invoke('cloud_locations',{legacy});
  if (previous !== locations[0]?.id) {
    syncIssue = '';
    replicaIssue = syncPending = false;
  }
  cloudConflict = null;
  cloudEl('cloud-conflict').hidden = true;

  const list = cloudEl('locations');
  list.replaceChildren();
  function action(row,label,fn,openOnly = false) {
    const b = document.createElement('button');
    b.type = 'button';
    b.textContent = label;
    b.onclick = async () => {
      if ((cloudSyncRunning || restoreRunning) && !openOnly) {
        const status = editorOpen ? cloudEl(provider === 'baidu' ? 'cloud-auth-status' : provider+'-status') : syncResult;
        status.textContent = '正在同步，完成后可继续操作。'; return;
      }
      try { await fn(); } catch (e) { showBackupOverview(); syncResult.textContent = String(e); }
    };
    row.append(b);
  }
  locations.forEach((item,index) => {
    const row = document.createElement('div');
    row.className = 'cloud-location';
    row.dataset.locationId = item.id;
    const name = document.createElement('span');
    const role = document.createElement('b');
    role.textContent = index ? '从库' : '主库';
    row.append(role);
    name.textContent = item.name;
    const detail = document.createElement('small');
    detail.textContent = locationDetail(item, index);
    name.append(detail);
    row.append(name);
    const change = async remove => {
      if (remove && !window.confirm('移除此配置？云端文件会保留。')) return;
      await invoke('cloud_change',{id:item.id,remove});
      cloudEl('cloud-recovery').hidden = true;
      await reloadLocations();
      showBackupOverview();
      syncResult.textContent = remove ? '已移除配置。' : item.name+' 已设为主库，可立即同步。';
    };
    const actionsForRow = document.createElement('div');
    actionsForRow.className = 'location-buttons';
    row.append(actionsForRow);
    if (index) action(actionsForRow,'立即备份',() => runReplicas(item.id));
    action(actionsForRow,'编辑',() => {
      const actions = cloudEl('location-actions');
      actions.replaceChildren();
      if (index) action(actions,'设为主库',() => {
        if (window.confirm('将此位置设为双向同步的主库？原主库将只接收备份。')) return change(false);
      });
      if (index || locations.length === 1) action(actions,'移除位置',()=>change(true));
      editLocation(item);
    }, true);
    list.append(row);
  });

  updateBackupProvider();
  if (!locations[0]?.enabled) replicaScheduler.schedule(null);
  scheduler.configure(Boolean(locations[0]?.enabled));
}
window.__TAURI__.event.listen('cloud-sync-progress', ({ payload }) => {
  if (!cloudSyncRunning) return;
  const progress = document.querySelector('#cloud-progress');
  document.querySelector('#cloud-progress-container').hidden = false;
  document.querySelector('#cloud-progress-text').textContent = `${payload.message}…`;
  if (typeof payload.percent === 'number') {
    progress.value = payload.percent;
    document.querySelector('#cloud-progress-percent').textContent = `${payload.percent}%`;
  } else {
    progress.removeAttribute('value');
    document.querySelector('#cloud-progress-percent').textContent = '';
  }
});
async function runCloudSync(automatic = false, choice = null, startup = false, resolution = null) {
  if (!locations.length) return;
  if (syncBlocked()) {
    if (automatic) scheduler.retry();
    else syncResult.textContent = '正在编辑、授权或同步，请完成当前操作后再同步。';
    return;
  }
  scheduler.cancel();
  cloudSyncRunning = true;
  if (cloudConflict) libraryMessage.textContent = '';
  cloudConflict = null;
  cloudEl('cloud-conflict').hidden = true;
  cloudEl('cloud-recovery').hidden = true;
  updateBackupProvider();
  syncResult.textContent = startup ? '正在检查主库版本…' : '正在同步主库和从库…';
  cloudEl('cloud-progress-text').textContent = '';
  try {
    const preferences = snapshotPreferences(localStorage);
    if (choice) await invoke('baidu_recover_incomplete_snapshot',{localStorage: preferences,choice});
    const report = await invoke('cloud_sync',{localStorage: preferences,automatic,startup,resolution});
    const primary = locations[0];
    if (report.conflict) {
      replicaScheduler.schedule(null);
      scheduler.cancel();
      cloudConflict = { id: primary.id, versions: report.conflict };
      const { local, remote, base } = report.conflict;
      const reason = report.conflict_reason || (base == null ? '没有共同的同步记录' : '缺少可验证的共同快照，或版本出现回退');
      const date = ms => new Date(ms).toLocaleString();
      cloudEl('conflict-detail').textContent = `${primary.name} 与本地版本不同，${reason}。本地更新时间为 ${date(local)}，云端为 ${date(remote)}。本次未合并。选择后将用所选版本替换另一端的整份资料库。`;
      cloudEl('conflict-local').hidden = primary.mode === 'pull';
      cloudEl('conflict-cloud').hidden = primary.mode === 'push';
      cloudEl('cloud-conflict').hidden = false;
      syncResult.textContent = libraryMessage.textContent = '同步冲突，已保留两端数据。请在「备份与同步」中选择要保留的版本。';
      return;
    }
    syncIssue = '';
    syncPending = Boolean(report.pending);
    replicaIssue = report.messages.some(s => s.includes('备份失败'));
    if (report.synced != null) {
      if (!report.pending) {
        try { localStorage.setItem('sync-success-' + primary.id, String(Date.now())); } catch { /* Optional display metadata. */ }
      }
      primary.synced = report.synced;
      updateReplicaStatus(report);
      replicaScheduler.schedule(report.next_replica_ms);
      // A restore may have notified the watcher before the command completed.
      if (observedClock === report.synced) scheduler.cancel();
    }
    if (report.restored) {
      await refresh();
      if (currentItem && !editingLibrary()) {
        const item = allInspirationItems.find(item => item.id === currentItem.id);
        if (item) await openReader(item);
        else await closeReader();
      }
    }
    if (report.pending && primary.enabled) scheduler.retry();
    syncResult.textContent = report.messages.join('\n');
    if (report.pending) syncResult.textContent += primary.enabled ? '\n有待同步的修改，稍后自动重试。' : '\n本地已修改，请再次手动同步。';
    if (report.messages.some(s=>s.includes('备份失败'))) libraryMessage.textContent = syncResult.textContent;
  } catch (error) {
    syncIssue = '同步失败';
    syncResult.textContent = libraryMessage.textContent = '同步失败：'+error;
    replicaScheduler.schedule(null);
    cloudEl('cloud-recovery').hidden = !String(error).includes('云端数据库和时间文件不完整');
    cloudEl('cloud-recover-local').hidden = locations[0]?.mode === 'pull';
    if (!cloudEl('cloud-recovery').hidden && !editorOpen) backupBody.scrollTop = 0;
  } finally {
    cloudSyncRunning = false;
    cloudEl('cloud-progress-container').hidden = true;
    cloudEl('cloud-progress-text').textContent = '';
    updateBackupProvider();
  }
}
cloudEl('sync-all').onclick = () => runCloudSync();
for (const choice of ['cloud','local']) {
  cloudEl('conflict-'+choice).onclick = () => {
    const keepLocal = choice === 'local';
    if (cloudConflict && window.confirm(keepLocal ? '用本地资料库覆盖云端主库并同步从库？' : '用云端主库覆盖本地资料库并同步从库？')) {
      runCloudSync(false, null, false, { ...cloudConflict, keep_local: keepLocal });
    }
  };
}
cloudEl('cloud-recheck').onclick = () => runCloudSync();
cloudEl('cloud-recover-local').onclick = () => {
  if (window.confirm('确认本机资料库完整，并用它重建云端主库及同步从库？云端尚未合并的修改不会自动恢复。')) runCloudSync(false, 'local');
};
function editData(k) {
  return {id: editing?.id ?? null,name:cloudEl(k+'-name').value.trim(),mode:cloudEl(k+'-mode').value,enabled:cloudEl(k+'-enabled').checked};
}
async function savedLocation(message = '位置已保存。') {
  cloudEl('cloud-auth-step').hidden = true;
  await reloadLocations();
  chooseBackup(provider);
  syncResult.textContent = message;
  if (locations[0]?.enabled) { scheduler.retry(); syncResult.textContent += ' 稍后检查同步。'; }
}
async function saveLocation(k) {
  const submit = k === 'webdav' ? cloudEl('webdav-form').querySelector('[type=submit]') : cloudEl(k+'-save');
  if (submit.disabled) return;
  if (k === 'baidu' && baiduLogin) { cloudEl('cloud-auth-status').textContent = '请完成授权，或取消后再保存设置。'; return; }
  if (cloudSyncRunning || restoreRunning) {
    cloudEl(k === 'baidu' ? 'cloud-auth-status' : k+'-status').textContent = '正在同步，完成后可保存设置。'; return;
  }
  submit.disabled = true;
  const dav = k === 'webdav' ? {url:cloudEl('webdav-url').value,username:cloudEl('webdav-username').value,password:cloudEl('webdav-password').value,allow_invalid_cert:cloudEl('webdav-insecure').checked} : null;
  const status = cloudEl(k === 'baidu' ? 'cloud-auth-status' : k+'-status');
  status.textContent = dav ? '正在测试连接…' : '正在保存…';
  try {
    await locationOperation(async () => {
      await invoke('cloud_save',{edit:editData(k),dav});
      status.textContent = '';
      await savedLocation();
    });
  } catch (error) { status.textContent = '保存失败：'+error; status.scrollIntoView({block:'nearest'}); }
  finally { submit.disabled = false; }
}
cloudEl('webdav-form').onsubmit = event => {event.preventDefault(); saveLocation('webdav');};
function setOneDriveBusy(busy) {
  cloudEl('onedrive-form').querySelectorAll('input,select,button:not([data-backup-cancel])').forEach(el => { el.disabled = busy; });
}
async function authorizeOneDrive() {
  if (oneDriveLogin || !cloudEl('onedrive-form').reportValidity()) return;
  const status = cloudEl('onedrive-status');
  if (cloudSyncRunning || restoreRunning) { status.textContent = '正在同步，完成后可重新授权。'; return; }
  const login = oneDriveLogin = {};
  setOneDriveBusy(true);
  status.textContent = '请在系统浏览器中登录 Microsoft 账号，完成后返回 PageHub。';
  try {
    await locationOperation(async () => {
      await invoke('onedrive_authorize', {edit:editData('onedrive'),clientId:cloudEl('onedrive-client').value.trim()});
      if (oneDriveLogin !== login) return;
      oneDriveLogin = null;
      setOneDriveBusy(false);
      await savedLocation('OneDrive 授权成功，位置已保存。');
    });
  } catch (error) {
    if (oneDriveLogin === login) {
      oneDriveLogin = null;
      setOneDriveBusy(false);
      status.textContent = String(error);
    } else if (!oneDriveLogin && provider === 'onedrive' && !editorOpen) {
      syncResult.textContent = String(error);
    }
  }
}
cloudEl('onedrive-form').onsubmit = event => {
  event.preventDefault();
  if (editing) saveLocation('onedrive');
  else authorizeOneDrive();
};
cloudEl('onedrive-authorize').onclick = authorizeOneDrive;
window.__TAURI__.event.listen('baidu-authorization-result',async ({payload}) => {
  if (!baiduLogin) return; // A cancelled or superseded editor cannot apply a late UI callback.
  if (payload !== 'ok') { cloudEl('cloud-auth-status').textContent = '授权失败：'+payload; return; }
  baiduLogin = null;
  try { await locationOperation(() => savedLocation('百度网盘授权成功，位置已保存。')); } catch (error) { syncResult.textContent = String(error); }
});
cloudEl('cloud-authorize').onclick = () => {
  if (editing && cloudAuthForm.reportValidity()) authorizeBaidu();
};
cloudAuthForm.addEventListener('submit', event => {
  event.preventDefault();
  if (editing) saveLocation('baidu');
  else authorizeBaidu();
});
async function authorizeBaidu() {
  const status = document.querySelector('#cloud-auth-status');
  const button = cloudEl('cloud-authorize');
  if (button.disabled) return;
  if (cloudSyncRunning || restoreRunning) { status.textContent = '正在同步，完成后可重新授权。'; return; }
  const login = baiduLogin = {};
  button.disabled = true;
  status.textContent = '正在请求授权…';
  try {
    await locationOperation(async () => {
      const result = await invoke('baidu_begin_authorization',{edit:editData('baidu')});
      if (baiduLogin !== login) return; // Existing login cookies may complete OAuth before begin returns.
      baiduAuthorizationUrl = result.authorization_url;
      document.querySelector('#cloud-auth-step').hidden = false;
      status.textContent = '请在打开的窗口中完成百度授权。';
      status.scrollIntoView({block:'nearest'});
    });
  } catch (error) { if (baiduLogin === login) { baiduLogin = null; status.textContent = String(error); } }
  finally { button.disabled = false; }
}
document.querySelector('#cloud-auth-external').addEventListener('click', async () => {
  try { await invoke('open_original', { url: baiduAuthorizationUrl }); }
  catch (error) { document.querySelector('#cloud-auth-status').textContent = String(error); }
});
document.querySelector('#cloud-auth-finish').addEventListener('click', async () => {
  const status = document.querySelector('#cloud-auth-status');
  if (!baiduLogin || cloudSyncRunning || restoreRunning) return;
  try { await locationOperation(async () => {
    await invoke('baidu_finish_authorization', { callbackUrl: document.querySelector('#cloud-callback').value });
    baiduLogin = null;
    document.querySelector('#cloud-callback').value = '';
    await invoke('baidu_cancel_authorization');
    await savedLocation('百度网盘授权成功，位置已保存。');
  }); }
  catch (error) { status.textContent = String(error); }
});
const aboutDialog = document.querySelector('#about-dialog');
const aboutStatus = document.querySelector('#about-status');
document.querySelector('#open-about').addEventListener('click', async () => {
  aboutStatus.textContent = '';
  aboutDialog.showModal();
  const version = document.querySelector('#about-version');
  try { version.textContent = await window.__TAURI__.app.getVersion(); }
  catch { version.textContent = '读取失败'; }
});
document.querySelector('#close-about').addEventListener('click', () => aboutDialog.close());
for (const link of aboutDialog.querySelectorAll('a')) {
  link.title = link.href;
  link.addEventListener('click', async (event) => {
    event.preventDefault();
    aboutStatus.textContent = '';
    try { await invoke('open_original', { url: link.href }); }
    catch {
      aboutStatus.textContent = `无法打开链接，请复制到浏览器中访问：\n${link.href}`;
      aboutStatus.scrollIntoView({ block: 'nearest' });
    }
  });
}

const extensionStatus = document.querySelector('#extension-status');
document.querySelector('#open-extension').addEventListener('click', () => {
  extensionStatus.textContent = '';
  document.querySelector('#extension-dialog details').open = false;
  document.querySelector('#extension-dialog').showModal();
});
document.querySelector('#close-extension').addEventListener('click', () => document.querySelector('#extension-dialog').close());
for (const button of document.querySelectorAll('#extension-dialog [data-browser]')) {
  button.addEventListener('click', async () => {
    extensionStatus.textContent = '';
    try { await invoke('open_extension_store', { browser: button.dataset.browser }); }
    catch (error) {
      extensionStatus.textContent = String(error);
      extensionStatus.scrollIntoView({ block: 'nearest' });
    }
  });
}
document.querySelector('#export-extension').addEventListener('click', async () => {
  extensionStatus.textContent = '';
  try {
    const path = await invoke('export_browser_extension', { format: 'zip' });
    if (path) extensionStatus.textContent = `插件包已保存：${path}`;
  } catch (error) { extensionStatus.textContent = `导出失败：${error}`; }
  if (extensionStatus.textContent) extensionStatus.scrollIntoView({ block: 'nearest' });
});
const settingsForm = document.querySelector('#ai-form');
const items = document.querySelector('#items');
const libraryScroll = document.querySelector('#library-scroll');
function closeItemMenu(event) {
  const open = items.querySelector('.item-more[open]');
  if (!open || (event.type === 'click' && open.contains(event.target))) return;
  open.open = false;
  if (event.key === 'Escape') {
    event.preventDefault();
    open.querySelector('summary').focus();
  }
}
document.addEventListener('click', closeItemMenu, true);
document.addEventListener('keydown', (event) => {
  if (event.key === 'Escape') closeItemMenu(event);
});
libraryScroll.addEventListener('scroll', closeItemMenu);
window.addEventListener('resize', closeItemMenu);

function positionItemMenu(more, menu) {
  const bounds = libraryScroll.getBoundingClientRect();
  const anchor = more.getBoundingClientRect();
  const above = anchor.top - bounds.top - 4;
  const below = bounds.bottom - anchor.bottom - 4;
  menu.style.removeProperty('max-height');
  const upward = below < menu.offsetHeight && above > below;
  menu.classList.toggle('opens-up', upward);
  menu.style.maxHeight = Math.max(0, upward ? above : below) + 'px';
}
const libraryMessage = document.querySelector('#library-message');
document.querySelector('#library-notice-dismiss').addEventListener('click', () => { libraryMessage.textContent = ''; });
document.querySelector('#backup-now').addEventListener('click', () => {
  document.querySelector('#backup-form').reset();
  document.querySelector('#backup-message').textContent = '';
  document.querySelector('#backup-message').hidden = true;
  document.querySelector('#backup-result').hidden = true;
  showBackupOverview(cloudConflict ? providerOf(locations[0]) : cloudEl('cloud-recovery').hidden ? provider : 'baidu');
  backupDialog.showModal();
});
document.querySelector('#close-backup').addEventListener('click', () => backupDialog.close());
document.querySelector('#restore-backup').addEventListener('click', async () => {
  if (restoreRunning || cloudSyncRunning) return;
  const status = document.querySelector('#backup-message');
  restoreRunning = true;
  updateBackupProvider();
  status.hidden = true;
  document.querySelector('#backup-result').hidden = true;
  try {
    const result = await invoke('restore_backup', { localStorage: snapshotPreferences(localStorage, { includePositions: true }) });
    if (!result) return;
    let message = '备份已还原。';
    try {
      sessionStorage.setItem('pagehub-restored', '1');
      if (result.local_storage) {
        delete result.local_storage['ai-diagnostics-enabled'];
        localStorage.clear();
        for (const [key, value] of Object.entries(result.local_storage)) localStorage.setItem(key, value);
      }
    } catch (error) { message += `界面设置未能完全恢复：${error}`; }
    window.alert(`${message}\n还原前的数据保存在：${result.safety_backup}\n界面将重新加载。请先核对收藏，确认后可在「云端同步」中点击「同步全部」。`);
    window.location.reload();
  } catch (error) { status.textContent = `还原失败：${error}`; status.hidden = false; }
  finally { restoreRunning = false; updateBackupProvider(); }
});
document.querySelector('#backup-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const button = document.querySelector('#submit-backup');
  const status = document.querySelector('#backup-message');
  const result = document.querySelector('#backup-result');
  status.textContent = '';
  status.hidden = true;
  result.hidden = true;
  button.disabled = true;
  try {
    const path = await invoke('export_backup');
    if (path) {
      document.querySelector('#backup-path').textContent = path;
      result.hidden = false;
    }
  } catch (error) { status.textContent = `备份失败：${error}`; status.hidden = false; }
  finally { button.disabled = false; }
});
const readerOperations = document.querySelector('#reader-operations');
const readerExport = document.querySelector('#reader-export');
const readerLike = document.querySelector('#reader-like');
const readerArchive = document.querySelector('#reader-archive');
function closeReaderOperations() {
  readerExport.open = false;
  readerOperations.open = false;
}
readerOperations.addEventListener('click', (event) => {
  if (event.target.closest('.reader-operations-panel button')) {
    closeReaderOperations();
    readerOperations.querySelector('summary').focus();
  }
});
readerOperations.addEventListener('toggle', () => {
  if (!readerOperations.open) readerExport.open = false;
});
document.addEventListener('click', (event) => {
  if (readerOperations.open && !readerOperations.contains(event.target)) closeReaderOperations();
});
document.addEventListener('keydown', (event) => {
  if (event.key === 'Escape' && readerOperations.open) {
    event.preventDefault();
    const details = readerExport.open ? readerExport : readerOperations;
    details.open = false;
    details.querySelector('summary').focus();
  }
});
readerLike.addEventListener('click', () => { if (currentItem) toggleItemState(currentItem, 'liked'); });
readerArchive.addEventListener('click', () => { if (currentItem) toggleItemState(currentItem, 'archived'); });
document.querySelector('#reader-delete').addEventListener('click', () => { if (currentItem) deleteCollectionItem(currentItem); });
function loadBodySource(body, formatId, input) {
  const { format, source, marker } = decodeBodySource(body);
  const select = document.getElementById(formatId);
  select.value = format;
  select.dataset.htmlMarker = marker;
  input.value = source;
}
function encodeBody(source, formatId) {
  const select = document.getElementById(formatId);
  return encodeBodySource(source, select.value, select.dataset.htmlMarker);
}
function editedBody() { return encodeBody(readerEditorInput.value, 'reader-format'); }
document.querySelector('#reader-format').addEventListener('change', updateEditorDirty);
async function exportReaderContent(format) {
  if (!currentItem) return;
  if (readerEditing) { setReaderStatus('请先保存或取消正文编辑，再导出。'); return; }
  const version = readerVersion;
  const buttons = [document.querySelector('#export-html'), document.querySelector('#export-md'), document.querySelector('#export-pdf')];
  buttons.forEach(button => { button.disabled = true; });
  setReaderStatus('请选择保存路径……', 'info');
  try {
    const path = await invoke(format === 'pdf' ? 'export_pdf' : format === 'html' ? 'export_html' : 'export_markdown', { id: currentItem.id });
    if (version === readerVersion) setReaderStatus(path ? `已导出：${path}` : '已取消导出。', path ? 'success' : 'info');
  } catch (error) { if (version === readerVersion) setReaderStatus(`导出失败：${error}`); }
  finally { buttons.forEach(button => { button.disabled = false; }); }
}
document.querySelector('#export-html').addEventListener('click', () => exportReaderContent('html'));
document.querySelector('#export-md').addEventListener('click', () => exportReaderContent('md'));
document.querySelector('#export-pdf').addEventListener('click', () => exportReaderContent('pdf'));
function showSettingsFeedback(prefix, message = '', success = false) {
  const ok = document.querySelector(`#${prefix}-success`);
  const error = document.querySelector(`#${prefix}-message`);
  ok.hidden = !success;
  error.hidden = success || !message;
  error.textContent = success ? '' : message;
}
const aiDialog = document.querySelector('#ai-dialog');
const mcpDialog = document.querySelector('#mcp-dialog');
const readerSettingsDialog = document.querySelector('#reader-settings-dialog');
const createTagDialog = document.querySelector('#create-tag-dialog');
const createTagForm = document.querySelector('#create-tag-form');
const createTagMessage = document.querySelector('#create-tag-message');
const tagToggle = document.querySelector('#toggle-tags');
const tagFilters = document.querySelector('#tag-filters');
const tagSortMenu = document.querySelector('#tag-sort-menu');
const librarySettingsMenu = document.querySelector('#library-settings-menu');
const tagSortPanel = tagSortMenu.querySelector('.tag-sort-panel');
function positionTagSortPanel() {
  if (!tagSortMenu.open) return;
  const anchor = tagSortMenu.querySelector('summary').getBoundingClientRect();
  const margin = 8;
  const panel = tagSortPanel.getBoundingClientRect();
  tagSortPanel.style.left = Math.max(margin, Math.min(anchor.right + 6, window.innerWidth - panel.width - margin)) + 'px';
  tagSortPanel.style.top = Math.max(margin, Math.min(anchor.top, window.innerHeight - panel.height - margin)) + 'px';
}
tagSortMenu.addEventListener('toggle', positionTagSortPanel);
window.addEventListener('resize', positionTagSortPanel);
document.querySelector('.sidebar').addEventListener('scroll', positionTagSortPanel);
let tagSort = 'name';
try { tagSort = localStorage.getItem('tag-sort') || 'name'; } catch { /* 排序偏好不可用时按名称排序 */ }
if (!['name', 'oldest', 'newest', 'count', 'recent'].includes(tagSort)) tagSort = 'name';
let listSort = 'newest';
let searchSort = 'relevance';
let activeQuery = '';
let searchHighlights = null;
try { listSort = localStorage.getItem('library-sort') || 'newest'; } catch { /* 默认按最新收藏排序 */ }
if (!['newest', 'oldest'].includes(listSort)) listSort = 'newest';
function setTagsExpanded(expanded) {
  tagToggle.setAttribute('aria-expanded', String(expanded));
  tagFilters.hidden = !expanded;
  try { localStorage.setItem('tags-dropdown-expanded', String(expanded)); } catch { /* 偏好无法保存时仍允许切换 */ }
}
let tagsExpanded = true;
try { tagsExpanded = localStorage.getItem('tags-dropdown-expanded') !== 'false'; } catch { /* 默认展开标签列表 */ }
setTagsExpanded(tagsExpanded);
tagToggle.addEventListener('click', () => setTagsExpanded(tagToggle.getAttribute('aria-expanded') !== 'true'));
let editingTag = null;
let availableTags = [];
const bookmarkImportDialog = document.querySelector('#bookmark-import-dialog');
const bookmarkImportForm = document.querySelector('#bookmark-import-form');
const onlineImportForm = document.querySelector('#online-import-form');
const bookmarkImportMessage = document.querySelector('#bookmark-import-message');
const bulkSubmit = document.querySelector('#bulk-submit');
let bulkSource = 'bookmarks';
const bulkSourceDetails = {
  github: ['GitHub Star', '收录指定用户公开 Star 的仓库。', 'GitHub 用户名或个人主页链接', '例如 octocat'],
  youtube: ['YouTube 播放列表', '收录公开播放列表中的视频。', '播放列表链接或 ID', 'https://www.youtube.com/playlist?list=…'],
  bilibili: ['哔哩哔哩收藏夹', '收录公开收藏夹中的视频。', '收藏夹链接或 ID', '收藏夹链接，或 fid 后的数字'],
};
document.querySelector('#open-bookmark-import').addEventListener('click', () => { bookmarkImportMessage.textContent = ''; bookmarkImportDialog.showModal(); });
document.querySelector('#close-bookmark-import').addEventListener('click', () => bookmarkImportDialog.close());
bookmarkImportDialog.addEventListener('close', () => { document.querySelector('#youtube-api-key').value = ''; });
document.querySelectorAll('[data-bulk-source]').forEach((button) => button.addEventListener('click', () => {
  bulkSource = button.dataset.bulkSource;
  document.querySelectorAll('[data-bulk-source]').forEach((item) => { const selected = item === button; item.classList.toggle('active', selected); item.setAttribute('aria-pressed', String(selected)); });
  bookmarkImportForm.hidden = bulkSource !== 'bookmarks';
  onlineImportForm.hidden = bulkSource === 'bookmarks';
  bulkSubmit.setAttribute('form', onlineImportForm.hidden ? bookmarkImportForm.id : onlineImportForm.id);
  bookmarkImportMessage.textContent = '';
  if (bulkSource !== 'bookmarks') {
    const [title, description, label, placeholder] = bulkSourceDetails[bulkSource];
    document.querySelector('#online-import-title').textContent = title;
    document.querySelector('#online-import-description').textContent = description;
    document.querySelector('#online-import-label').textContent = label;
    const input = document.querySelector('#online-import-input'); input.value = ''; input.placeholder = placeholder;
    document.querySelector('#youtube-key-field').hidden = bulkSource !== 'youtube';
    document.querySelector('#youtube-api-key').required = bulkSource === 'youtube';
  }
}));
function showBulkResult(result) { bookmarkImportMessage.textContent = `收录完成：新增 ${result.imported} 条，跳过重复 ${result.duplicates} 条，无效链接 ${result.invalid} 条。`; }
bookmarkImportForm.addEventListener('submit', async (event) => {
  event.preventDefault();
  const button = bulkSubmit;
  const file = document.querySelector('#bookmark-file').files[0];
  if (!file) return;
  button.disabled = true;
  document.querySelectorAll('[data-bulk-source]').forEach((item) => { item.disabled = true; });
  bookmarkImportMessage.textContent = '正在读取书签文件……';
  try {
    const entries = parseBookmarks(await file.text(), document.querySelector('#bookmark-folders').checked);
    if (!entries.length) throw new Error('没有找到书签，请选择浏览器导出的书签 HTML 文件。');
    bookmarkImportMessage.textContent = `正在收录 ${entries.length} 条书签……`;
    const result = await invoke('import_bookmarks', { entries });
    await refresh(); showBulkResult(result);
  } catch (error) { bookmarkImportMessage.textContent = String(error); }
  finally { button.disabled = false; document.querySelectorAll('[data-bulk-source]').forEach((item) => { item.disabled = false; }); }
});
onlineImportForm.addEventListener('submit', async (event) => {
  event.preventDefault();
  const button = bulkSubmit;
  const source = bulkSource;
  button.disabled = true;
  document.querySelectorAll('[data-bulk-source]').forEach((item) => { item.disabled = true; });
  bookmarkImportMessage.textContent = '正在读取收藏，数量较多时可能需要一些时间……';
  try {
    const result = await invoke('import_online_collection', { source, input: document.querySelector('#online-import-input').value, apiKey: source === 'youtube' ? document.querySelector('#youtube-api-key').value : '' });
    await refresh(); showBulkResult(result);
  } catch (error) { bookmarkImportMessage.textContent = String(error); }
  finally { button.disabled = false; document.querySelectorAll('[data-bulk-source]').forEach((item) => { item.disabled = false; }); }
});
const openAddButton = document.querySelector('#open-add');
const editor = initContentEditor({ invoke, getItems: () => allInspirationItems, onSaved: contentSaved });
openAddButton.addEventListener('click', () => editor.create(currentView === 'notes' ? 'clip' : 'link', selectedTags));
document.querySelector('#add-tag').addEventListener('click', () => {
  tagSortMenu.open = false;
  editingTag = null;
  document.querySelector('#create-tag-heading').textContent = '添加标签';
  document.querySelector('#create-tag-hint').textContent = '文章、灵感和笔记都可以使用这个标签。';
  document.querySelector('#save-tag-button').textContent = '添加标签';
  document.querySelector('#new-tag-name').value = '';
  createTagForm.reset();
  createTagMessage.textContent = '';
  createTagDialog.showModal();
});
document.querySelector('#close-create-tag').addEventListener('click', () => createTagDialog.close());
document.querySelector('#cancel-create-tag').addEventListener('click', () => createTagDialog.close());
createTagForm.addEventListener('submit', async (event) => {
  event.preventDefault();
  createTagMessage.textContent = '';
  try {
    const name = document.querySelector('#new-tag-name').value;
    if (editingTag) {
      await invoke('rename_desktop_tag', { oldName: editingTag, newName: name });
      selectedTags = selectedTags.map((tag) => tag.toLowerCase() === editingTag.toLowerCase() ? name.trim() : tag);
    } else {
      await invoke('create_custom_tag', { name });
    }
    await refresh();
    createTagDialog.close();
  } catch (error) { createTagMessage.textContent = String(error); }
});
document.querySelector('#edit-selected-tag').addEventListener('click', () => {
  const tag = selectedTags.length === 1 ? selectedTags[0] : null;
  if (!tag) return;
  librarySettingsMenu.open = false;
  editingTag = tag;
  document.querySelector('#create-tag-heading').textContent = '编辑标签';
  document.querySelector('#create-tag-hint').textContent = '修改后，所有收藏中的这个标签都会一起更新。';
  document.querySelector('#save-tag-button').textContent = '保存修改';
  document.querySelector('#new-tag-name').value = tag;
  createTagMessage.textContent = '';
  createTagDialog.showModal();
});
document.querySelector('#delete-selected-tag').addEventListener('click', async () => {
  const tag = selectedTags.length === 1 ? selectedTags[0] : null;
  if (!tag || !window.confirm(`删除标签“${tag}”？该标签会从所有收藏中移除，收藏本身会保留。`)) return;
  librarySettingsMenu.open = false;
  try {
    await invoke('delete_desktop_tag', { name: tag });
    selectedTags = selectedTags.filter((value) => value.toLowerCase() !== tag.toLowerCase());
    await refresh();
  } catch (error) { libraryMessage.textContent = String(error); }
});
document.querySelectorAll('[data-tag-sort]').forEach((button) => button.addEventListener('click', () => {
  tagSort = button.dataset.tagSort;
  try { localStorage.setItem('tag-sort', tagSort); } catch { /* 排序偏好不可用时仍可排序 */ }
  tagSortMenu.open = false;
  renderItems();
}));
document.querySelectorAll('[data-list-sort]').forEach((button) => button.addEventListener('click', () => {
  if (activeQuery) {
    searchSort = button.dataset.listSort;
  } else {
    listSort = button.dataset.listSort;
    try { localStorage.setItem('library-sort', listSort); } catch { /* 列表仍可按本次选择排序 */ }
  }
  librarySettingsMenu.open = false;
  renderItems();
}));
document.addEventListener('click', (event) => {
  if (tagSortMenu.open && !tagSortMenu.contains(event.target)) tagSortMenu.open = false;
  if (librarySettingsMenu.open && !librarySettingsMenu.contains(event.target)) librarySettingsMenu.open = false;
});
async function openTagEditor(item) {
  if (!mayLeaveReaderEditor()) return;
  if (readerEditing) await leaveReaderEditor();
  try {
    const data = item.content_type === 'note' ? await invoke('get_reader_item', { id: item.id }) : null;
    editor.edit(item, data);
  } catch (error) { libraryMessage.textContent = String(error); }
}

async function contentSaved({ mode, item, note, noteId, tags }) {
  try {
    if (!item) {
      currentView = mode === 'clip' ? 'notes' : 'unread';
      if (selectedUncategorized && tags.length) selectedUncategorized = false;
      selectedTags = selectedTags.filter(tag => tags.some(value => value.toLowerCase() === tag.toLowerCase()));
      clearTimeout(searchTimer);
      document.querySelector('#search').value = '';
    }
    await refresh();
    if (!item) {
      libraryScroll.scrollTop = listSort === 'oldest' ? libraryScroll.scrollHeight : 0;
      return;
    }
    if (currentItem?.id !== item.id) return;
    if (mode === 'note') {
      window.getSelection()?.removeAllRanges();
      const notes = await refreshNotes(item.id);
      if (!notes) return;
      const savedNote = notes.find(entry => entry.id === noteId);
      if (savedNote && (!note || !readerNotesSection.hidden)) revealNote(savedNote);
    } else {
      const updated = allInspirationItems.find(entry => entry.id === item.id);
      if (updated) await openReader(updated);
    }
  } catch (error) {
    libraryMessage.textContent = '已保存，刷新失败：' + error;
  }
}
document.querySelector('#open-ai').addEventListener('click', () => {
  showSettingsFeedback('settings');
  aiDialog.showModal();
});
document.querySelector('#close-ai').addEventListener('click', () => aiDialog.close());
const httpRead = document.querySelector('#mcp-http-read');
const httpNotes = document.querySelector('#mcp-http-notes');
function updateHttpNotePermission() {
  httpNotes.disabled = !httpRead.checked;
  if (httpNotes.disabled) httpNotes.checked = false;
}
httpRead.addEventListener('change', updateHttpNotePermission);
async function showMcpSettings() {
  const settings = await invoke('get_mcp_settings');
  document.querySelector('#mcp-enabled').checked = settings.enabled;
  httpRead.checked = settings.http_read;
  httpNotes.checked = settings.http_notes;
  updateHttpNotePermission();
  document.querySelector('#mcp-stdio-notes').checked = settings.stdio_notes;
  document.querySelector('#mcp-url').value = settings.url;
  document.querySelector('#mcp-stdio-config').value = JSON.stringify({ mcpServers: { pagehub: { command: settings.stdio_command, env: { PAGEHUB_DATA_DIR: settings.data_dir } } } }, null, 2);
  document.querySelector('#mcp-data-dir').value = settings.data_dir;
  document.querySelector('#mcp-log-path').value = settings.stdio_log_path;
  showSettingsFeedback('mcp', settings.error || '');
}
document.querySelector('#open-mcp').addEventListener('click', async () => {
  mcpDialog.showModal();
  try { await showMcpSettings(); } catch (error) { showSettingsFeedback('mcp', String(error)); }
});
document.querySelector('#close-mcp').addEventListener('click', () => mcpDialog.close());
document.querySelector('#mcp-form').addEventListener('submit', async (event) => {
  event.preventDefault(); const submit = event.currentTarget.querySelector('[type="submit"]'); submit.disabled = true;
  try {
    const requested = document.querySelector('#mcp-enabled').checked;
    const permissions = {
      http_read: httpRead.checked,
      http_notes: httpNotes.checked,
      stdio_notes: document.querySelector('#mcp-stdio-notes').checked,
    };
    const result = await invoke('set_mcp_enabled', { enabled: requested, permissions });
    await showMcpSettings();
    if (result.error || result.enabled !== requested) showSettingsFeedback('mcp', result.error || '服务未能启动，请检查端口后重试。');
    else showSettingsFeedback('mcp', '', true);
  }
  catch (error) {
    try { await showMcpSettings(); } catch { /* 保留原始错误 */ }
    showSettingsFeedback('mcp', String(error));
  }
  finally { submit.disabled = false; }
});
document.querySelector('#open-reader-settings').addEventListener('click', () => {
  readerSettingsDialog.showModal();
});
document.querySelector('#close-reader-settings').addEventListener('click', () => readerSettingsDialog.close());
document.querySelector('#finish-reader-settings').addEventListener('click', () => readerSettingsDialog.close());

const modelSelect = document.querySelector('#ai-model-select');
const manualModel = document.querySelector('#manual-model');
let savedAiUrl = '';
let hasSavedAiKey = false;
let defaultAiSystemPrompt = '';
document.querySelector('#reset-ai-prompt').addEventListener('click', () => { settingsForm.elements.systemPrompt.value = defaultAiSystemPrompt; showSettingsFeedback('settings'); });
function updateApiKeyPlaceholder() {
  const current = settingsForm.elements.apiUrl.value.trim().replace(/\/+$/, '');
  settingsForm.elements.apiKey.placeholder = hasSavedAiKey && current === savedAiUrl.replace(/\/+$/, '') ? '••••••••（已保存）' : '输入 API Key';
}
function showModelOptions(models, selected = '') {
  const placeholder = document.createElement('option'); placeholder.value = ''; placeholder.textContent = '请选择模型';
  const values = [...new Set([...models, ...(selected && selected !== '__manual__' ? [selected] : [])])];
  const options = values.map((model) => { const option = document.createElement('option'); option.value = model; option.textContent = model; return option; });
  const custom = document.createElement('option'); custom.value = '__manual__'; custom.textContent = '手动输入模型';
  modelSelect.replaceChildren(placeholder, ...options, custom);
  modelSelect.value = selected;
}
function updateManualModel() {
  const manual = modelSelect.value === '__manual__';
  document.querySelector('#manual-model-label').hidden = !manual;
  manualModel.required = manual;
}
modelSelect.addEventListener('change', updateManualModel);
settingsForm.addEventListener('input', () => showSettingsFeedback('settings'));
settingsForm.addEventListener('change', () => showSettingsFeedback('settings'));
async function refreshSettings() {
  const settings = await invoke('get_ai_settings');
  savedAiUrl = settings.api_url;
  hasSavedAiKey = settings.has_key;
  defaultAiSystemPrompt = settings.default_system_prompt;
  settingsForm.elements.systemPrompt.value = settings.system_prompt;
  settingsForm.elements.apiUrl.value = settings.api_url;
  showModelOptions([], settings.model_configured ? settings.model : '');
  updateManualModel();
  updateApiKeyPlaceholder();
}
settingsForm.addEventListener('submit', async (event) => {
  event.preventDefault(); showSettingsFeedback('settings');
  const data = new FormData(settingsForm);
  try {
    const model = modelSelect.value === '__manual__' ? manualModel.value : modelSelect.value;
    await invoke('save_ai_settings', { apiUrl: data.get('apiUrl'), model, apiKey: data.get('apiKey'), systemPrompt: data.get('systemPrompt') });
    settingsForm.elements.apiKey.value = '';
    await refreshSettings();
    showSettingsFeedback('settings', '', true);
  } catch (error) { showSettingsFeedback('settings', String(error)); }
});
settingsForm.elements.apiUrl.addEventListener('input', () => {
  updateApiKeyPlaceholder();
  showModelOptions([]);
  updateManualModel();
  document.querySelector('#models-message').textContent = '';
});
document.querySelector('#fetch-models').addEventListener('click', async (event) => {
  const button = event.currentTarget;
  const status = document.querySelector('#models-message');
  const url = settingsForm.elements.apiUrl.value.trim();
  const key = settingsForm.elements.apiKey.value;
  button.disabled = true;
  status.textContent = '正在获取模型…';
  try {
    const models = await invoke('list_ai_models', { apiUrl: url, apiKey: key });
    if (url !== settingsForm.elements.apiUrl.value.trim() || key !== settingsForm.elements.apiKey.value) { status.textContent = '地址或密钥已更改，请重新获取。'; return; }
    showModelOptions(models, modelSelect.value);
    updateManualModel();
    status.textContent = models.length ? '' : '服务未返回模型，可手动输入模型名称。';
  } catch (error) { status.textContent = `${error}；也可手动输入模型名称。`; }
  finally { button.disabled = false; }
});
let refreshVersion = 0;
async function refresh() {
  const version = ++refreshVersion;
  const query = document.querySelector('#search').value.trim();
  const [result, tags, notes, full] = await Promise.all([
    invoke('list_items', { query }),
    invoke('list_desktop_tags'),
    invoke('list_all_reader_notes'),
    query ? invoke('list_items', { query: '' }) : Promise.resolve(null),
  ]);
  if (version !== refreshVersion) return;
  if (query !== activeQuery) searchSort = 'relevance';
  activeQuery = query;
  if (!cloudConflict) libraryMessage.textContent = '';
  allItems = result.items;
  allInspirationItems = full?.items || result.items;
  searchHighlights = matchPattern(result.highlights.join(' '));
  allNotes = notes;
  availableTags = tags;
  editor.setTags(tags);
  renderItems();
}
let allItems = [];
let allInspirationItems = [];
let allNotes = [];
let currentView = 'unread';
let selectedTags = [];
let selectedUncategorized = false;
let currentItem = null;
const readerFetches = new Map();
const itemStateUpdates = new Set();
function showReaderItemActions(item) {
  readerLike.textContent = item.liked ? '取消喜欢' : '喜欢';
  readerLike.setAttribute('aria-pressed', String(item.liked));
  readerArchive.textContent = item.archived ? '移回首页' : '归档';
}
async function toggleItemState(item, field) {
  const key = `${item.id}:${field}`;
  if (itemStateUpdates.has(key)) return;
  const activeItem = currentItem?.id === item.id ? currentItem : item;
  const value = !activeItem[field];
  itemStateUpdates.add(key);
  try {
    await invoke('set_item_state', { id: item.id, field, value });
    item[field] = value;
    if (currentItem?.id === item.id) {
      currentItem[field] = value;
      showReaderItemActions(currentItem);
    }
    await refresh();
  } catch (error) {
    if (currentItem?.id === item.id) setReaderStatus(error); else libraryMessage.textContent = String(error);
  } finally {
    itemStateUpdates.delete(key);
  }
}
async function deleteCollectionItem(item) {
  if (currentItem?.id === item.id && !mayLeaveReaderEditor()) return;
  if (!window.confirm(`删除“${item.title}”？`)) return;
  try {
    if (currentItem?.id === item.id && readerEditing) setReaderEditing(false);
    await invoke('delete_item', { id: item.id });
    if (currentItem?.id === item.id) await closeReader();
    try { localStorage.removeItem(positionKey(item)); } catch { /* 收藏删除已成功 */ }
    await refresh();
  } catch (error) {
    if (currentItem?.id === item.id) setReaderStatus(error); else libraryMessage.textContent = String(error);
  }
}
function clearTagFilters() {
  selectedTags = [];
  selectedUncategorized = false;
  renderItems();
}
document.querySelector('#clear-visible-filters').addEventListener('click', () => {
  clearTagFilters();
  document.querySelector('#search').focus();
});
document.querySelector('#clear-tag-filters').addEventListener('click', clearTagFilters);
function bindTagFilter(button, tag) {
  const selected = selectedTags.some(value => value.toLowerCase() === tag.toLowerCase());
  button.classList.toggle('active', selected);
  button.setAttribute('aria-pressed', String(selected));
  button.addEventListener('click', (event) => {
    selectedUncategorized = false;
    selectedTags = selected || event.shiftKey ? toggleTag(selectedTags, tag) : [tag];
    const fromSidebar = button.classList.contains('tag-filter');
    renderItems();
    if (fromSidebar && event.detail === 0) {
      [...document.querySelectorAll('#tag-filters .tag-filter')].find(
        row => row.querySelector('.tag-name')?.textContent === tag
      )?.focus();
    }
  });
}
function tagLabels(tags = [], filterable = false) {
  const container = document.createElement('div');
  container.className = filterable ? 'item-tags' : 'note-tags';
  for (const tag of filterable ? tags.slice(0, 3) : tags) {
    const label = document.createElement(filterable ? 'button' : 'span');
    label.className = 'item-tag';
    label.textContent = tag;
    if (filterable) {
      label.type = 'button';
      label.title = tag + ' · 点击筛选，按住 Shift 多选';
      bindTagFilter(label, tag);
    }
    container.append(label);
  }
  if (filterable && tags.length > 3) {
    const more = document.createElement('span');
    more.className = 'item-tags-more';
    more.textContent = '+' + (tags.length - 3);
    more.title = tags.slice(3).join('、');
    container.append(more);
  }
  return container;
}
function actionButton(label, path, active = false) {
  const button = document.createElement('button'); button.type = 'button'; button.title = label; button.setAttribute('aria-label', label);
  if (active) button.classList.add('active');
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); svg.setAttribute('viewBox', '0 0 24 24'); svg.setAttribute('aria-hidden', 'true');
  const shape = document.createElementNS('http://www.w3.org/2000/svg', 'path'); shape.setAttribute('d', path); svg.append(shape); button.append(svg);
  return button;
}

function inspirationSource(item) {
  const source = document.createElement('div');
  source.className = 'clip-source';
  const link = document.createElement('a');
  link.href = item.inspiration.url;
  link.title = link.href;
  link.textContent = item.title;
  source.append('来源：', link);
  return source;
}

function appendMatches(element, text) {
  const pattern = searchHighlights;
  if (!pattern) { element.textContent = text; return; }
  text.split(pattern).forEach((part, index) => {
    if (index % 2 === 0) { element.append(part); return; }
    const mark = document.createElement('mark');
    mark.textContent = part;
    element.append(mark);
  });
}

function updateRowSelection() {
  for (const row of items.querySelectorAll('.item')) {
    const matches = row.dataset.itemId === String(currentItem?.id)
      && (currentView !== 'notes' || row.dataset.noteId === String(currentNoteId ?? ''));
    row.classList.toggle('selected', matches);
  }
}

async function deleteNote(note) {
  if (!window.confirm('删除这条笔记？')) return;
  try {
    await invoke('delete_reader_note', { id: note.id, itemId: note.item_id });
    if (currentNoteId === note.id) currentNoteId = null;
    if (currentItem?.id === note.item_id) await refreshNotes(note.item_id);
    await refresh();
  } catch (error) {
    const status = readerNotesSection.hidden ? libraryMessage : document.querySelector('#note-message');
    status.textContent = String(error);
  }
}

function renderInspiration({ item, note, created_at }) {
  const row = document.createElement('div');
  row.className = 'item inspiration';
  row.dataset.itemId = item.id;
  row.dataset.noteId = note?.id ?? '';
  row.addEventListener('click', event => {
    if (!event.target.closest('button, a')) openReader(item, note);
  });
  const preview = document.createElement('button');
  preview.type = 'button';
  preview.className = 'clip-preview';
  appendMatches(preview, note ? note.body || note.anchor_text || '图片批注' : item.inspiration.preview);
  preview.addEventListener('click', () => openReader(item, note));
  row.append(preview);
  if (note?.anchor_text && note.body) {
    const quote = document.createElement('p');
    quote.className = 'clip-quote';
    appendMatches(quote, note.anchor_text);
    row.append(quote);
  }

  const source = document.createElement('small');
  source.className = 'item-source';
  const label = document.createElement('span');
  label.textContent = note ? '阅读笔记' : item.inspiration.url ? '网页摘录' : '灵感';
  source.append(label);
  if (note || item.inspiration.url) {
    const title = document.createElement('button');
    title.type = 'button';
    title.className = 'source-title';
    title.title = (note ? '查看原文 · ' : '打开网页 · ') + item.title;
    title.textContent = item.title;
    title.addEventListener('click', async () => {
      if (note) return openReader(item, note);
      try { await invoke('open_original', { url: item.inspiration.url }); }
      catch (error) { libraryMessage.textContent = String(error); }
    });
    source.append(title);
  }
  const date = document.createElement('span');
  date.className = 'item-time';
  date.textContent = collectionDate(created_at);
  source.append(date);
  const actions = document.createElement('div');
  actions.className = 'item-actions';
  const edit = actionButton(note ? '编辑笔记' : '编辑灵感', 'M4 20h4l11-11-4-4L4 16z M13 7l4 4');
  edit.addEventListener('click', () => note ? editor.note(item, note) : openTagEditor(item));
  const remove = actionButton(note ? '删除笔记' : '删除灵感', 'M4 7h16 M9 7V4h6v3 M6 7l1 13h10l1-13 M10 11v5 M14 11v5');
  remove.addEventListener('click', () => note ? deleteNote(note) : deleteCollectionItem(item));
  actions.append(edit, remove);
  const footer = document.createElement('div');
  footer.className = 'item-footer';
  footer.append(tagLabels((note || item).tags, true), actions);
  row.append(source, footer);
  items.append(row);
}

function renderItems() {
  document.querySelector('#list-sort-heading').textContent = currentView === 'notes' ? '排序灵感' : '排序文章';
  openAddButton.title = currentView === 'notes' ? '记录灵感' : '新增内容';
  openAddButton.setAttribute('aria-label', openAddButton.title);
  const hasFilters = selectedTags.length > 0 || selectedUncategorized;
  document.querySelector('#clear-tag-filters').hidden = !hasFilters;
  document.querySelector('#active-filters').hidden = !hasFilters;
  const chips = document.querySelector('#filter-chips');
  chips.replaceChildren();
  for (const tag of selectedUncategorized ? ['无标签'] : selectedTags) {
    const chip = document.createElement('button');
    chip.type = 'button'; chip.className = 'filter-chip';
    chip.textContent = tag + ' ×';
    chip.setAttribute('aria-label', '移除筛选：' + tag);
    chip.addEventListener('click', () => {
      if (selectedUncategorized) selectedUncategorized = false;
      else selectedTags = toggleTag(selectedTags, tag);
      renderItems();
      (chips.querySelector('button') || document.querySelector('#search')).focus();
    });
    chips.append(chip);
  }
  document.querySelector('#count-unread').textContent = allItems.filter((item) => matchesLibraryView(item, 'unread', [])).length;
  document.querySelector('#count-liked').textContent = allItems.filter((item) => item.liked && !item.archived).length;
  document.querySelector('#count-archive').textContent = allItems.filter((item) => item.archived).length;
  const matchedItemIds = new Set(allItems.map(item => item.id));
  const groupsFor = (tags = [], uncategorized = false) => inspirationGroups(allInspirationItems, allNotes, tags, uncategorized, activeQuery, matchedItemIds);
  const countGroups = groups => groups.reduce((count, group) => count + Number(group.standalone) + group.entries.length, 0);
  const baseGroups = groupsFor();
  document.querySelector('#count-notes').textContent = countGroups(baseGroups);
  const tagFilters = document.querySelector('#tag-filters');
  tagFilters.replaceChildren();
  const orderedTags = tagCatalog(availableTags, allItems, currentView, baseGroups, tagSort);
  for (const { name: tag, count: total } of orderedTags) {
    const row = document.createElement('div');
    row.className = 'tag-row';
    const button = document.createElement('button');
    button.type = 'button'; button.className = 'tag-filter';
    const name = document.createElement('span'); name.className = 'tag-name'; name.textContent = tag;
    button.title = tag + ' · 点击筛选，按住 Shift 多选';
    const count = document.createElement('span'); count.className = 'tag-count'; count.textContent = `(${total})`;
    const icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    icon.setAttribute('viewBox', '0 0 24 24'); icon.setAttribute('aria-hidden', 'true'); icon.classList.add('tag-row-icon');
    const shape = document.createElementNS('http://www.w3.org/2000/svg', 'path'); shape.setAttribute('d', 'M4 5h7l9 9-6 6-9-9z M8 8h.01'); icon.append(shape);
    button.append(icon, name, count);
    bindTagFilter(button, tag);
    row.append(button);
    tagFilters.append(row);
  }
  const uncategorizedRow = document.createElement('div');
  uncategorizedRow.className = 'tag-row';
  const uncategorizedButton = document.createElement('button');
  uncategorizedButton.type = 'button'; uncategorizedButton.className = 'tag-filter';
  const uncategorizedName = document.createElement('span'); uncategorizedName.className = 'tag-name'; uncategorizedName.textContent = '无标签';
  const uncategorizedCount = document.createElement('span'); uncategorizedCount.className = 'tag-count';
  uncategorizedCount.textContent = `(${currentView === 'notes' ? countGroups(groupsFor([], true)) : allItems.filter((item) => !item.tags.length && matchesLibraryView(item, currentView, [])).length})`;
  uncategorizedButton.append(uncategorizedName, uncategorizedCount);
  uncategorizedButton.classList.toggle('active', selectedUncategorized);
  uncategorizedButton.setAttribute('aria-pressed', String(selectedUncategorized));
  uncategorizedButton.addEventListener('click', () => {
    selectedUncategorized = !selectedUncategorized;
    selectedTags = [];
    renderItems();
  });
  uncategorizedRow.append(uncategorizedButton);
  tagFilters.append(uncategorizedRow);
  const titles = { unread: '首页', liked: '喜欢', archive: '归档', notes: '灵感' };
  const singleSelectedTag = selectedTags.length === 1 ? selectedTags[0] : null;
  document.querySelector('#list-heading').textContent = singleSelectedTag || titles[currentView];
  document.querySelector('#tag-management-actions').hidden = !singleSelectedTag;
  const order = activeQuery ? searchSort : listSort;
  document.querySelectorAll('[data-list-sort]').forEach((button) => {
    button.hidden = button.dataset.listSort === 'relevance' && !activeQuery;
    button.dataset.selected = String(button.dataset.listSort === order);
  });
  document.querySelectorAll('.nav-item').forEach((button) => {
    const active = button.dataset.view === currentView;
    button.classList.toggle('active', active);
    if (active) button.setAttribute('aria-current', 'page');
    else button.removeAttribute('aria-current');
  });
  const groups = currentView === 'notes' ? groupsFor(selectedTags, selectedUncategorized) : [];
  const result = currentView === 'notes'
    ? inspirationRows(groups, order)
    : sortLibraryResults(allItems.filter(item => matchesLibraryView(item, currentView, selectedTags)
      && (!selectedUncategorized || !item.tags.length)), order);
  document.querySelector('#reader-context').hidden = !currentItem || result.some(row => (row.item || row).id === currentItem.id);
  items.replaceChildren();
  document.querySelector('#count').textContent = result.length + ' 条';
  if (!result.length) {
    const empty = document.createElement('p');
    empty.className = 'library-empty';
    const searching = !!document.querySelector('#search').value.trim();
    const filtered = selectedTags.length > 0 || selectedUncategorized;
    empty.textContent = searching ? '没有找到匹配的收藏，请尝试其他关键词。' : filtered ? '此标签下暂无符合条件的收藏。' : ({ unread: '还没有收藏，点击上方 + 添加链接或文章。', liked: '喜欢的收藏会显示在这里。', archive: '归档后的收藏会显示在这里。', notes: '点击 ＋ 写下文字片段，也可以从网页摘录文字，或在文章中添加批注。' })[currentView];
    items.append(empty);
  }
  if (currentView === 'notes') {
    result.forEach(renderInspiration);
    updateRowSelection();
    return;
  }
  for (const item of result) {
    const row = document.createElement('div'); row.className = 'item';
    row.dataset.itemId = String(item.id);
    row.classList.toggle('selected', currentItem?.id === item.id);
    row.addEventListener('click', (event) => { if (!event.target.closest('button, details')) openReader(item); });
    const info = document.createElement('div');
    const title = document.createElement('button'); title.type = 'button'; title.className = 'item-title';
    title.title = item.title;
    title.addEventListener('click', () => openReader(item));
    const url = document.createElement('small'); url.className = 'item-source';
    const type = bookmarkType(item.content_type);
    const icons = { article: ['文章链接', 'M6 3h8l4 4v14H6z M14 3v5h4 M9 12h6 M9 16h6'], website: ['网站链接', 'M4 5h16v14H4z M4 9h16 M7 7h.1'], video: ['视频链接', 'M3 5h18v14H3z M10 9l5 3-5 3z'], repo: ['代码仓库', 'M5 3h13v18H5z M8 3v18 M11 8l-2 2 2 2 M14 8l2 2-2 2'], note: ['笔记文章', 'M5 4h14v16H5z M8 8h8 M8 12h8 M8 16h5'] };
    const [label, path] = icons[type] || icons.article;
    const icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    icon.setAttribute('viewBox', '0 0 24 24'); icon.setAttribute('role', 'img'); icon.setAttribute('aria-label', label); icon.classList.add('item-kind-icon');
    const shape = document.createElementNS('http://www.w3.org/2000/svg', 'path'); shape.setAttribute('d', path); icon.append(shape);
    const spinner = document.createElement('span'); spinner.className = 'item-refresh-spinner';
    spinner.setAttribute('role', 'img'); spinner.setAttribute('aria-label', '正在后台重新获取');
    spinner.hidden = !readerFetches.get(item.id)?.loading;
    const titleText = document.createElement('span'); appendMatches(titleText, item.title);
    if (!item.url) title.append(icon);
    title.append(spinner, titleText);
    if (item.url) {
      const address = document.createElement('span'); try { address.textContent = new URL(item.url).hostname; } catch { address.textContent = item.url; } address.title = item.url;
      url.append(icon, address);
    }
    const date = document.createElement('span'); date.className = 'item-time'; date.textContent = collectionDate(item.created_at); url.append(date);
    const summary = document.createElement('p'); appendMatches(summary, item.snippet || item.summary);
    const footer = document.createElement('div'); footer.className = 'item-footer';
    const tags = tagLabels(item.tags, true);
    const actions = document.createElement('div'); actions.className = 'item-actions';
    if (item.note_count > 0) {
      const count = document.createElement('button');
      count.type = 'button';
      count.className = 'item-note-count';
      count.title = `查看笔记，${item.note_count} 条`;
      count.setAttribute('aria-label', count.title);
      count.addEventListener('click', async () => {
        if (currentItem?.id !== item.id || !document.body.classList.contains('reading-active')) await openReader(item);
        if (currentItem?.id === item.id && !readerEditing) setNotesOpen(true);
      });
      const icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); icon.setAttribute('viewBox', '0 0 24 24'); icon.setAttribute('aria-hidden', 'true');
      const path = document.createElementNS('http://www.w3.org/2000/svg', 'path'); path.setAttribute('d', 'M5 4.5h14v11l-5 4H5zM14 19.5v-4h5M8 8h8M8 11h7'); icon.append(path);
      const number = document.createElement('span'); number.textContent = String(item.note_count); count.append(icon, number); actions.append(count);
    }
    const editLabel = item.inspiration ? '编辑灵感' : item.content_type === 'note' ? '编辑文章' : '编辑收藏';
    const editTags = actionButton(editLabel, 'M4 20h4l11-11-4-4L4 16z M13 7l4 4');
    editTags.addEventListener('click', () => openTagEditor(item));
    const like = actionButton(item.liked ? '取消喜欢' : '喜欢', 'M20.5 8.8c0 4.2-8.5 10.1-8.5 10.1S3.5 13 3.5 8.8a4.5 4.5 0 0 1 8.5-2.1 4.5 4.5 0 0 1 8.5 2.1Z', item.liked);
    like.setAttribute('aria-pressed', String(item.liked));
    like.addEventListener('click', () => toggleItemState(item, 'liked'));
    const archive = actionButton(item.archived ? '移回首页' : '归档', item.archived ? 'M4 5h16v4H4z M5.5 9v10h13V9 M9 15l3-3 3 3 M12 12v5' : 'M4 5h16v4H4z M5.5 9v10h13V9 M9 13h6');
    archive.addEventListener('click', () => toggleItemState(item, 'archived'));
    const remove = actionButton('删除', 'M4 7h16 M9 7V4h6v3 M6 7l1 13h10l1-13 M10 11v5 M14 11v5');
    remove.addEventListener('click', () => deleteCollectionItem(item));
    if (item.url) {
      const openLink = actionButton('打开原链接', 'M14 4h6v6 M20 4l-9 9 M19 13v6H5V5h6');
      openLink.addEventListener('click', async () => {
        try { await invoke('open_original', { url: item.url }); }
        catch (error) { libraryMessage.textContent = String(error); }
      });
      actions.append(openLink);
    }
    actions.append(like);
    const more = document.createElement('details'); more.className = 'item-more';
    const summaryButton = document.createElement('summary'); summaryButton.setAttribute('aria-label', '更多收藏操作'); summaryButton.title = '更多收藏操作'; summaryButton.textContent = '⋯';
    const menu = document.createElement('div'); menu.className = 'item-more-menu';
    more.name = 'item-actions';
    more.addEventListener('toggle', () => {
      if (more.open) positionItemMenu(more, menu);
    });
    const addNote = actionButton('新增笔记', 'M4 4h16v11l-5 5H4z M15 20v-5h5 M8 11h6 M11 8v6');
    addNote.addEventListener('click', () => editor.note(item));
    for (const action of [addNote, archive, editTags, remove]) {
      action.append(document.createTextNode(action.title));
      action.addEventListener('click', () => { more.open = false; });
      menu.append(action);
    }
    more.append(summaryButton, menu); actions.append(more);
    footer.append(tags, actions);
    info.append(title, url, summary, footer); row.append(info); items.append(row);
  }
}
document.querySelectorAll('.nav-item').forEach((button) => button.addEventListener('click', () => {
  currentView = button.dataset.view;
  renderItems();
}));
let searchTimer;
document.querySelector('#search').addEventListener('input', () => {
  ++refreshVersion;
  clearTimeout(searchTimer);
  searchTimer = setTimeout(() => refresh().catch((error) => { libraryMessage.textContent = String(error); }), 180);
});
refreshSettings().catch((error) => { showSettingsFeedback('settings', String(error)); });
refresh().then(() => upgradeReaderPositions().catch(() => {}))
  .catch((error) => { libraryMessage.textContent = String(error); });
reloadLocations().then(() => {
  if (!backupDialog.open && !savedBackupProvider && locations.length) showBackupOverview(providerOf(locations[0]));
  // Leave time to review the restored library before the next scheduled sync.
  if (sessionStorage.getItem('pagehub-restored')) sessionStorage.removeItem('pagehub-restored');
  else if (locations[0]?.enabled) runCloudSync(true, null, true);
}).catch(error => { syncIssue = '读取云备份位置失败'; renderSyncIndicator(); libraryMessage.textContent = '读取云备份位置失败：'+error; });
window.__TAURI__.event.listen('collection-changed', () => {
  refresh().catch((error) => { libraryMessage.textContent = String(error); });
  if (currentReaderData?.capture_pending) void refreshPendingCapture(currentItem, readerVersion);
});
window.addEventListener('focus', () => { refresh().catch((error) => { libraryMessage.textContent = String(error); }); });

const reader = document.querySelector('#reader');
const readerContent = document.querySelector('#reader-content');
const readerPlaceholder = document.querySelector('#reader-placeholder');
reader.insertBefore(document.querySelector('.reader-actions'), readerPlaceholder);
const fullscreenButton = document.querySelector('#toggle-fullscreen');
const readerStatus = document.querySelector('#reader-status');
const readerNotice = document.querySelector('#reader-notice');
function setReaderStatus(message, kind = 'warning', allowActions = false) {
  const notice = readerNoticePresentation(message, kind, allowActions);
  readerStatus.textContent = notice.text;
  document.querySelector('#reader-notice-title').textContent = notice.title;
  readerNotice.dataset.kind = kind;
  readerNotice.querySelector('.reader-notice-icon').textContent = kind === 'success' ? '✓' : kind === 'info' ? 'i' : '!';
  document.querySelector('#reader-notice-actions').hidden = !notice.showAiActions;
  readerNotice.hidden = !notice.text;
}
document.querySelector('#reader-notice-dismiss').addEventListener('click', () => {
  setReaderStatus('');
  document.querySelector('#back').focus();
});
document.querySelector('#reader-notice-ai').addEventListener('click', () => document.querySelector('#open-ai').click());
document.querySelector('#reader-notice-edit').addEventListener('click', () => { if (currentItem) openTagEditor(currentItem); });
const page = document.querySelector('#reading-page');
const readerBody = document.querySelector('#reader-body');
let readerImageObserver;
let repairGate;
function renderReaderImages(html, itemId, version) {
  readerImageObserver?.disconnect();
  const gate = repairGate;
  const data = currentReaderData;
  const isCurrent = () => version === readerVersion && currentReaderData === data && readerImageObserver === observer;
  const template = document.createElement('template');
  template.innerHTML = html;
  for (const element of template.content.querySelectorAll('[data-pagehub-style]')) {
    element.style.cssText = element.dataset.pagehubStyle;
    element.removeAttribute('data-pagehub-style');
  }
  const images = template.content.querySelectorAll('img[src^="pagehub-image:"]');
  const groups = new Map();
  const pending = new Map();
  function observe(image, hash) {
    image.dataset.assetHash = hash;
    image.hidden = false;
    image.classList.add('reader-image-placeholder');
    observer.observe(image);
  }
  async function repair(key) {
    const group = groups.get(key);
    if (!isCurrent() || group.attempted) return;
    group.attempted = true;
    const ref = await repairReaderImage(invoke, itemId, key);
    if (!isCurrent()) return;
    data.images ??= [];
    if (!data.images.some(i => i.source === ref.source)) data.images.push(ref);
    for (const image of group.images) observe(image, ref.hash);
  }
  async function load(image) {
    if (!image.isConnected || !isCurrent()) return;
    const hash = image.dataset.assetHash;
    try {
      if (!pending.has(hash)) pending.set(hash, invoke('load_reader_image', { id: itemId, hash }));
      const src = await pending.get(hash);
      if (image.isConnected && isCurrent()) {
        image.src = src;
        image.classList.remove('reader-image-placeholder');
      }
    } catch {
      if (!image.isConnected || !isCurrent()) return;
      image.hidden = true;
      if (await gate?.ready && !readerEditing) await repair(image.dataset.imageKey).catch(() => {});
    } finally {
      pending.delete(hash);
    }
  }
  const observer = new IntersectionObserver(entries => {
    for (const entry of entries) {
      if (!entry.isIntersecting) continue;
      observer.unobserve(entry.target);
      load(entry.target);
    }
  });
  readerImageObserver = observer;
  for (const image of images) {
    const key = image.getAttribute('src').slice('pagehub-image:'.length);
    image.dataset.imageKey = key;
    image.removeAttribute('src');
    if (!image.alt) image.alt = '文章图片';
    if (!groups.has(key)) groups.set(key, { images: [] });
    groups.get(key).images.push(image);
    image.hidden = true;
    image.addEventListener('error', () => {
      if (!image.isConnected || !isCurrent()) return;
      image.hidden = true;
    });
  }
  readerBody.replaceChildren(template.content);
  for (const [key, group] of groups) {
    if (!key.startsWith('missing-')) {
      for (const image of group.images) observe(image, key);
    }
  }
  if (!groups.size) return;
  gate?.ready.then(async allowed => {
    if (!allowed || !isCurrent() || readerEditing) return;
    const missing = await invoke('scan_image_archive', { id: itemId })
      .then(rows => rows[0]?.pending_hashes).catch(() => null);
    const keys = [...groups.keys()].filter(key => key.startsWith('missing-') || missing?.[key]);
    await retryOnOpen(keys, () => isCurrent() && !readerEditing, repair);
  });
}
const editReaderButton = document.querySelector('#edit-reader-body');
const readerEditor = document.querySelector('#reader-editor');
const readerEditorInput = document.querySelector('#reader-editor-input');
const saveReaderEdit = document.querySelector('#save-reader-edit');
const cancelReaderEdit = document.querySelector('#cancel-reader-edit');
const readerNotesSection = document.querySelector('.notes-section');
const toggleNotes = document.querySelector('#toggle-notes');
const newReaderNote = document.querySelector('#new-reader-note');
const noteList = document.querySelector('#notes');
let currentNoteId = null;
function setNotesOpen(open) {
  const changed = open === readerNotesSection.hidden;
  const position = changed && readerReady && reader.scrollTop && reader.clientWidth >= 700 ? capturePosition() : null;
  readerNotesSection.hidden = !open;
  toggleNotes.setAttribute('aria-expanded', String(open));
  toggleNotes.title = open ? '收起笔记' : '查看笔记';
  if (position) restorePosition(position);
  if (changed) scheduleReadingEstimate();
}
function revealNote(note) {
  setNotesOpen(true);
  currentNoteId = note.id;
  updateRowSelection();
  highlightCurrentNote();
  for (const row of noteList.children) {
    const active = row.dataset.noteId === String(note.id);
    row.classList.toggle('selected', active);
    if (active) noteList.scrollTop += row.getBoundingClientRect().top - noteList.getBoundingClientRect().top;
  }
}
function highlightCurrentNote() {
  if (!window.CSS?.highlights || !window.Highlight) return;
  const entry = resolvedAnnotations.find(({ note }) => note.id === currentNoteId);
  CSS.highlights.delete('active-annotation');
  if (entry?.target.range) CSS.highlights.set('active-annotation', new Highlight(entry.target.range));
}
document.querySelector('#close-notes').addEventListener('click', () => {
  setNotesOpen(false);
  toggleNotes.focus();
});
toggleNotes.addEventListener('click', () => setNotesOpen(readerNotesSection.hidden));
document.querySelector('#sidebar-add-note').addEventListener('click', () => editor.note(currentItem));
newReaderNote.addEventListener('mousedown', event => event.preventDefault());
newReaderNote.addEventListener('click', () => {
  editor.note(currentItem, null, selectionAnchor(annotationRoot(), window.getSelection()));
});
function annotationRoot() { return isLinkOnly(currentItem) ? readerSummaryText : readerBody; }
const readingEstimate = document.querySelector('#reading-estimate');
const readerEmpty = document.querySelector('#reader-empty');
const retryReaderContent = document.querySelector('#retry-reader-content');
const refreshReaderContent = document.querySelector('#refresh-reader-content');
const readerTitle = document.querySelector('#reader-title');
const readerUrl = document.querySelector('#reader-url');
const openReaderLink = document.querySelector('#open-reader-link');
const videoCover = document.querySelector('#video-cover');
const coverImage = document.querySelector('#video-cover-image');
const readerSummary = document.querySelector('#reader-summary');
const readerSummaryText = document.querySelector('#reader-summary-text');
const annotationMenu = document.querySelector('#annotation-context-menu');
const contextCopy = document.querySelector('#context-copy');
const contextAnnotate = document.querySelector('#context-annotate');
let resolvedAnnotations = [];
function layoutAnnotationMarkers() {
  const pageRect = page.getBoundingClientRect();
  let previousBottom = -Infinity;
  page.querySelectorAll('.annotation-marker').forEach((marker) => {
    const target = resolvedAnnotations.find((entry) => String(entry.note.id) === marker.dataset.noteId)?.target;
    const rects = target?.range ? [...target.range.getClientRects()].filter((rect) => rect.width && rect.height) : [];
    const rect = rects.at(-1) || target?.element?.getBoundingClientRect();
    if (!rect || !rect.width) { marker.hidden = true; return; }
    marker.hidden = false;
    const top = Math.max(rect.top - pageRect.top, previousBottom + 3);
    marker.style.left = '4px';
    marker.style.top = `${top}px`;
    previousBottom = top + 15;
  });
}
window.addEventListener('resize', () => requestAnimationFrame(layoutAnnotationMarkers));
new ResizeObserver(() => requestAnimationFrame(layoutAnnotationMarkers)).observe(page);
let selectedAnchor = null;
let contextRange = null;
const font = document.querySelector('#reader-font');
const size = document.querySelector('#reader-size');
const color = document.querySelector('#reader-color');
const theme = document.querySelector('#reader-theme');
let readerVersion = 0;
let layoutVersion = 0;
let readerReady = false;
let restoringPosition = false;
let positionTimer;
let currentReaderData = null;
let readerEditing = false;
let readerSaving = false;
notifyEditing();
let editorExpandedReader = false;
function updateEditorDirty() { document.querySelector('#reader-edit-dirty').textContent = editedBody() === currentReaderData?.body ? '没有未保存的修改' : '有未保存的修改'; }
readerEditorInput.addEventListener('input', updateEditorDirty);
function mayLeaveReaderEditor() {
  if (readerSaving) return false;
  return !readerEditing || editedBody() === currentReaderData?.body || window.confirm('正文有未保存的修改，确定放弃吗？');
}
function setReaderEditing(editing) {
  const linkOnly = isLinkOnly(currentItem);
  readerEditing = editing;
  notifyEditing();
  if (editing) readerTitle.hidden = false;
  readerEditor.hidden = !editing;
  readerBody.hidden = editing || linkOnly;
  if (editing) setNotesOpen(false);
  newReaderNote.hidden = toggleNotes.hidden = editing;
  readerEmpty.hidden = editing || linkOnly || !!currentReaderData?.body.trim();
  editReaderButton.hidden = editing || linkOnly;
  refreshReaderContent.hidden = editing || !currentItem?.url;
  readingEstimate.hidden = editing;
  document.body.classList.toggle('reader-editing', editing);
  if (!editing && editorExpandedReader) { editorExpandedReader = false; setReaderFullscreen(false); }
}
async function leaveReaderEditor() {
  setReaderEditing(false);
  if (currentItem && currentReaderData) await showReaderContent(currentReaderData, currentItem, readerVersion);
}
editReaderButton.addEventListener('click', () => {
  if (!currentItem || !currentReaderData || readerEditing) return;
  if (currentItem.inspiration) return openTagEditor(currentItem);
  clearTimeout(positionTimer); saveReaderPosition();
  readerReady = false;
  closeAnnotationMenu();
  loadBodySource(currentReaderData.body, 'reader-format', readerEditorInput);
  document.querySelector('#reader-edit-message').textContent = '';
  setReaderStatus('');
  editorExpandedReader = !document.body.classList.contains('reader-fullscreen');
  if (editorExpandedReader) setReaderFullscreen(true);
  setReaderEditing(true);
  updateEditorDirty();
  readerEditorInput.focus();
});
cancelReaderEdit.addEventListener('click', async () => {
  if (mayLeaveReaderEditor()) await leaveReaderEditor();
});
readerEditor.addEventListener('submit', async (event) => {
  event.preventDefault();
  if (!currentItem || !currentReaderData || readerSaving) return;
  const item = currentItem; const version = readerVersion; const body = editedBody();
  document.querySelector('#reader-edit-message').textContent = '正在保存正文和新增图片…';
  saveReaderEdit.textContent = '正在保存…';
  readerEditorInput.readOnly = document.querySelector('#reader-format').disabled = true;
  readerSaving = true; saveReaderEdit.disabled = true; cancelReaderEdit.disabled = true;
  try {
    const result = await invoke('update_reader_body', { id: item.id, expectedBody: currentReaderData.body, body });
    if (version !== readerVersion) return;
    currentReaderData = result;
    setReaderEditing(false);
    await showReaderContent(result, item, version);
    await refresh().catch((error) => { libraryMessage.textContent = String(error); });
    if (version === readerVersion) setReaderStatus('正文已保存。', 'success');
  } catch (error) { if (version === readerVersion) { if (readerEditing) document.querySelector('#reader-edit-message').textContent = String(error); else setReaderStatus(error); } }
  finally {
    saveReaderEdit.textContent = '保存修改';
    readerSaving = saveReaderEdit.disabled = cancelReaderEdit.disabled = false;
    readerEditorInput.readOnly = document.querySelector('#reader-format').disabled = false;
  }
});
window.addEventListener('beforeunload', (event) => {
  if (editor.hasChanges() || (readerEditing && editedBody() !== currentReaderData?.body)) { event.preventDefault(); event.returnValue = ''; }
});
let readingBlocks = [];
let estimateFrame = 0;
function updateReadingEstimate() {
  estimateFrame = 0;
  if (!currentItem || !readingBlocks.length) { readingEstimate.hidden = true; return; }
  const rectangles = [...readerBody.children].map((element) => element.getBoundingClientRect());
  const viewportTop = reader.getBoundingClientRect().top + document.querySelector('.reader-actions').offsetHeight;
  const { totalChars, remainingMinutes } = estimateReadingProgress(readingBlocks, rectangles, viewportTop);
  readingEstimate.hidden = !totalChars;
  readingEstimate.textContent = `共 ${totalChars.toLocaleString()} 字 · ${remainingMinutes <= 0 ? '已读完' : `剩余约 ${Math.max(1, Math.ceil(remainingMinutes))} 分钟`}`;
  readingEstimate.title = '估算速度：中文约每分钟 400 字，其他文字约每分钟 200 词';
}
function scheduleReadingEstimate() {
  if (!estimateFrame) estimateFrame = requestAnimationFrame(updateReadingEstimate);
}
async function upgradeReaderPositions() {
  const keys = Object.keys(localStorage).filter(key => /^reader-position:\d+:/.test(key));
  if (!keys.length) return;
  for (const [oldKey, newKey] of await invoke('upgrade_position_keys', { keys })) {
    const position = localStorage.getItem(oldKey);
    if (position != null && !localStorage.getItem(newKey)) localStorage.setItem(newKey, position);
    localStorage.removeItem(oldKey);
  }
}
function positionKey(item) {
  return `reader-position:${item.id}:${item.url}`;
}
function capturePosition() {
  const rectangles = [...readerBody.children].map((paragraph) => paragraph.getBoundingClientRect());
  return captureReadingPosition(rectangles, reader.getBoundingClientRect().top + document.querySelector('.reader-actions').offsetHeight, reader.scrollTop);
}
function saveReaderPosition() {
  if (!currentItem || !readerReady || restoringPosition) return;
  try { localStorage.setItem(positionKey(currentItem), JSON.stringify(capturePosition())); } catch { /* 阅读不应因本地设置存储失败而中断 */ }
}
function restorePosition(position) {
  const rectangles = [...readerBody.children].map((paragraph) => paragraph.getBoundingClientRect());
  const next = readingScrollTop(position, rectangles, reader.getBoundingClientRect().top + document.querySelector('.reader-actions').offsetHeight, reader.scrollTop);
  if (next !== null) reader.scrollTop = next;
}
function loadReaderPosition(item) {
  try { return JSON.parse(localStorage.getItem(positionKey(item)) || 'null'); } catch { return null; }
}
const readerBackToTop = document.querySelector('#reader-back-to-top');
readerBackToTop.addEventListener('click', () => {
  const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  reader.scrollTo({ top: 0, behavior: reducedMotion ? 'instant' : 'smooth' });
});
reader.addEventListener('scroll', () => {
  readerBackToTop.hidden = reader.scrollTop <= 300;
  const extent = reader.scrollHeight - reader.clientHeight;
  document.querySelector('#reader-progress-fill').style.width = `${extent > 0 ? Math.min(100, reader.scrollTop / extent * 100) : 0}%`;
  scheduleReadingEstimate();
  if (!restoringPosition && !readerEditing && (readerReady || currentReaderData?.content_type === 'video')) repairGate?.scroll();
  if (!readerReady || restoringPosition) return;
  clearTimeout(positionTimer);
  positionTimer = setTimeout(saveReaderPosition, 200);
}, { passive: true });
window.addEventListener('resize', scheduleReadingEstimate);
function closeAnnotationMenu() { annotationMenu.hidden = true; }
for (const root of [readerBody, readerSummaryText]) root.addEventListener('contextmenu', (event) => {
  if (root !== annotationRoot()) return;
  const selection = window.getSelection();
  const image = event.target instanceof HTMLImageElement ? event.target : null;
  const anchor = image ? imageAnchor(root, image) : selectionAnchor(root, selection);
  if (!anchor) { closeAnnotationMenu(); return; }
  event.preventDefault();
  selectedAnchor = anchor;
  contextRange = !image && selection.rangeCount ? selection.getRangeAt(0).cloneRange() : null;
  readerBody.querySelectorAll('.annotation-selected-image').forEach((node) => node.classList.remove('annotation-selected-image'));
  if (image) image.classList.add('annotation-selected-image');
  contextCopy.hidden = !!image;
  annotationMenu.hidden = false;
  const rect = contextRange?.getBoundingClientRect();
  const x = event.clientX || rect?.left || 0; const y = event.clientY || rect?.bottom || 0;
  annotationMenu.style.left = `${Math.max(0, Math.min(x, window.innerWidth - annotationMenu.offsetWidth - 8))}px`;
  annotationMenu.style.top = `${Math.max(0, Math.min(y, window.innerHeight - annotationMenu.offsetHeight - 8))}px`;
});
annotationMenu.addEventListener('mousedown', (event) => event.preventDefault());
contextAnnotate.addEventListener('click', () => {
  closeAnnotationMenu();
  if (selectedAnchor && currentItem) editor.note(currentItem, null, selectedAnchor);
});
document.querySelector('#add-dialog').addEventListener('close', () => {
  selectedAnchor = null;
  readerBody.querySelectorAll('.annotation-selected-image').forEach(image => image.classList.remove('annotation-selected-image'));
});
contextCopy.addEventListener('click', async () => {
  closeAnnotationMenu();
  try {
    let copied = false;
    if (navigator.clipboard?.writeText) {
      try { await navigator.clipboard.writeText(selectedAnchor.text); copied = true; } catch { /* WebView 可能禁用 Clipboard API */ }
    }
    if (!copied) {
      if (contextRange) { const selection = window.getSelection(); selection.removeAllRanges(); selection.addRange(contextRange); }
      if (!document.execCommand('copy')) throw new Error('复制失败');
    }
  } catch { setReaderStatus('复制失败，请使用 Ctrl+C 重试。'); }
});
document.addEventListener('pointerdown', (event) => {
  if (!annotationMenu.contains(event.target)) closeAnnotationMenu();
  if (!readerNotesSection.hidden && reader.clientWidth < 700 && reader.contains(event.target)
    && !readerNotesSection.contains(event.target) && !toggleNotes.contains(event.target)) setNotesOpen(false);
});
reader.addEventListener('scroll', closeAnnotationMenu, { passive: true });
document.addEventListener('keydown', (event) => {
  if (event.key !== 'Escape' || event.defaultPrevented || document.querySelector('dialog[open]')) return;
  if (!annotationMenu.hidden) {
    event.preventDefault();
    closeAnnotationMenu();
  } else if (!readerNotesSection.hidden) {
    event.preventDefault();
    setNotesOpen(false);
    toggleNotes.focus();
  }
});
function jumpToAnnotation(note) {
  revealNote(note);
  if (note.start_offset == null) return;
  const target = findAnnotation(annotationRoot(), note);
  if (!target) { setReaderStatus('原文内容已变化，无法准确定位这条批注；批注内容仍然保留。'); return; }
  if (reader.clientWidth < 700) setNotesOpen(false);
  readerBody.querySelectorAll('.annotation-selected-image').forEach((image) => image.classList.remove('annotation-selected-image'));
  if (target.element) {
    target.element.classList.add('annotation-selected-image'); target.element.scrollIntoView({ block: 'center' });
  } else {
    const rect = target.range.getBoundingClientRect();
    reader.scrollTop += rect.top - reader.getBoundingClientRect().top - reader.clientHeight / 3;
  }
}
window.addEventListener('pagehide', saveReaderPosition);
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'hidden') { clearTimeout(positionTimer); saveReaderPosition(); }
});
let preferences = {};
try { preferences = JSON.parse(localStorage.getItem('reader-settings') || '{}'); } catch { preferences = {}; }
if (['serif', 'sans', 'kai'].includes(preferences.font)) font.value = preferences.font;
if (Number(preferences.size) >= 14 && Number(preferences.size) <= 30) size.value = preferences.size;
if (/^#[0-9a-f]{6}$/i.test(preferences.color || '')) color.value = preferences.color;
if (['white', 'eye', 'paper', 'kindle'].includes(preferences.theme)) theme.value = preferences.theme;
function applyReaderSettings() {
  page.dataset.font = font.value;
  document.documentElement.dataset.theme = theme.value;
  page.style.setProperty('--reader-size', `${size.value}px`);
  page.style.setProperty('--reader-color', color.value);
  document.querySelector('#size-value').textContent = `${size.value} px`;
  document.querySelectorAll('[data-reader-font]').forEach((button) => button.setAttribute('aria-pressed', String(button.dataset.readerFont === font.value)));
  document.querySelectorAll('[data-reader-theme]').forEach((button) => button.setAttribute('aria-pressed', String(button.dataset.readerTheme === theme.value)));
  document.querySelectorAll('[data-reader-color]').forEach((button) => button.setAttribute('aria-pressed', String(button.dataset.readerColor === color.value)));
  localStorage.setItem('reader-settings', JSON.stringify({ font: font.value, size: size.value, color: color.value, theme: theme.value }));
  scheduleReadingEstimate();
}
[font, size, color, theme].forEach((control) => control.addEventListener('input', applyReaderSettings));
document.querySelectorAll('[data-reader-font]').forEach((button) => button.addEventListener('click', () => { font.value = button.dataset.readerFont; applyReaderSettings(); }));
document.querySelectorAll('[data-reader-theme]').forEach((button) => button.addEventListener('click', () => { theme.value = button.dataset.readerTheme; applyReaderSettings(); }));
document.querySelectorAll('[data-reader-color]').forEach((button) => button.addEventListener('click', () => { color.value = button.dataset.readerColor; applyReaderSettings(); }));
applyReaderSettings();
function isLinkOnly(item) {
  return !!item?.url && isLinkOnlyType(item.content_type);
}
function showReaderKind(item) {
  const linkOnly = isLinkOnly(item);
  const kind = document.querySelector('#reader-kind');
  kind.hidden = !linkOnly || item.content_type === 'video';
  kind.textContent = ({video:'视频',website:'网站',repo:'代码仓库'})[bookmarkType(item.content_type)] || '链接';
  document.querySelector('#reader-link-actions').hidden = !linkOnly;
  openReaderLink.textContent = item.content_type === 'video' ? '打开视频 ↗' : '打开原网页 ↗';
  page.classList.toggle('clip-page', !!item.inspiration);
  readerSummary.hidden = !!item.inspiration || (!linkOnly && !item.summary.trim());
  readerSummary.classList.toggle('link-summary', linkOnly);
  document.querySelector('#reading-page').classList.toggle('link-page', linkOnly);
  readerSummaryText.textContent = item.summary.trim() || '暂无简介';
  readerBody.hidden = linkOnly;

  editReaderButton.title = item.inspiration ? '编辑灵感' : '编辑原文';
  editReaderButton.setAttribute('aria-label', editReaderButton.title);
  editReaderButton.hidden = linkOnly;
  readerExport.hidden = linkOnly;
  if (linkOnly) readerExport.open = false;
  refreshReaderContent.hidden = !item.url;
  refreshReaderContent.textContent = '更新';
}
function showReaderFetchStatus(item) {
  const state = readerFetches.get(item.id);
  retryReaderContent.disabled = refreshReaderContent.disabled = !!state?.loading;
  if (state?.loading) {
    editReaderButton.disabled = true;
    setReaderStatus('正在后台读取网页；若需登录或验证，将显示收录窗口……', 'info');
  } else if (state?.error) {
    setReaderStatus(state.error);
  }
}
function updateItemFetchSpinner(id) {
  const spinner = items.querySelector(`[data-item-id="${id}"] .item-refresh-spinner`);
  if (spinner) spinner.hidden = !readerFetches.get(id)?.loading;
}
async function openReader(item, annotation = null) {
  closeReaderOperations();
  if (!mayLeaveReaderEditor()) return;
  if (readerEditing) setReaderEditing(false);
  clearTimeout(positionTimer);
  saveReaderPosition();
  readerReady = false;
  restoringPosition = false;
  repairGate?.cancel();
  repairGate = createRepairGate();
  const version = ++readerVersion;
  currentItem = item;
  showReaderItemActions(item);
  resolvedAnnotations = [];
  currentReaderData = null;
  editReaderButton.disabled = true;
  readingBlocks = [];
  readingEstimate.hidden = true;
  selectedAnchor = null;
  closeAnnotationMenu();
  if (window.CSS?.highlights) CSS.highlights.delete('reader-annotations');
  window.CSS?.highlights?.delete('active-annotation');
  readerPlaceholder.hidden = true;
  readerContent.hidden = false;
  document.body.classList.add('reading-active');
  currentNoteId = annotation?.id ?? null;
  updateRowSelection();
  readerTitle.textContent = item.title;
  readerTitle.hidden = !!item.inspiration;
  document.querySelector('#reader-context').hidden = true;
  const host = document.querySelector('#reader-host');
  try { host.textContent = item.url ? new URL(item.url).hostname : ''; } catch { host.textContent = ''; }
  document.querySelector('#reader-date').textContent = item.created_at ? noteTime(item.created_at) : '';
  readerUrl.textContent = isLinkOnly(item) ? item.url : '在原站打开 ↗';
  document.querySelector('#reader-url-container').hidden = !item.url;
  if (item.url) readerUrl.href = item.url;
  else readerUrl.removeAttribute('href');
  showReaderKind(item);
  videoCover.hidden = true;
  document.querySelector('#reader-empty p').textContent = !item.url ? '暂无正文，可通过“编辑文章”填写文章内容。' : '暂无保存的正文，请通过标题下的链接访问原网页。';
  retryReaderContent.hidden = !item.url;
  readerBody.textContent = '正在读取正文……';
  readerEmpty.hidden = true;
  setReaderStatus('');
  showReaderFetchStatus(item);
  document.querySelector('#notes').replaceChildren();
  document.querySelector('#note-message').textContent = '';
  document.querySelector('#sidebar-notes-count').textContent = '0';
  setNotesOpen(false);
  document.querySelector('#notes-count').textContent = '0';
  toggleNotes.setAttribute('aria-label', '笔记，0 条');
  reader.scrollTop = 0;
  try {
    const result = await invoke('get_reader_item', { id: item.id });
    if (version !== readerVersion) return;
    await showReaderContent(result, item, version, annotation);
  } catch (error) {
    if (version === readerVersion) setReaderStatus(error);
  }
}
async function loadVideoCover(data, version) {
  const gate = repairGate;
  const current = () => version === readerVersion && data === currentReaderData && !videoCover.hidden;
  const display = async (image) => {
    const src = await invoke('load_reader_image', { id: data.id, hash: image.hash });
    if (!current()) return;
    coverImage.src = src;
    await coverImage.decode();
    if (current()) coverImage.hidden = false;
  };
  const cached = data.images?.[0];
  if (cached) {
    try { return await display(cached); } catch { /* 缓存缺失或无法解码 */ }
  }
  if (!current() || !(await gate?.ready) || !current() || readerEditing) return;
  try {
    const image = await invoke('repair_video_cover', { id: data.id, failedHash: cached?.hash ?? null });
    if (!current()) return;
    data.images = [image];
    await display(image);
  } catch { /* 保留本地占位图，仍可打开原视频 */ }
}

async function refreshPendingCapture(item, version) {
  try {
    const result = await invoke('get_reader_item', { id: item.id });
    if (version !== readerVersion || result.capture_pending || readerEditing || !currentReaderData?.capture_pending) return;
    item.title = result.title;
    readerTitle.textContent = result.title;
    await showReaderContent(result, item, version);
  } catch (error) {
    if (version === readerVersion) setReaderStatus(error);
  }
}

async function showReaderContent(result, item, version, annotation = null) {
  resolvedAnnotations = [];
  currentReaderData = result;
  editReaderButton.disabled = true;
  readerReady = false;
  restoringPosition = false;
  readingBlocks = [];
  readingEstimate.hidden = true;
  readerBody.replaceChildren();
  item.content_type = result.content_type;
  item.inspiration = result.inspiration;
  readerTitle.hidden = !!item.inspiration;
  item.summary = result.summary;
  showReaderKind(item);
  setReaderStatus(isLinkOnly(item) ? '' : result.source_note, 'warning', true);
  showReaderFetchStatus(item);
  videoCover.hidden = item.content_type !== 'video' || !isLinkOnly(item);
  coverImage.hidden = true;
  coverImage.removeAttribute('src');
  if (result.capture_pending) {
    setReaderStatus('网页已保存，正在后台整理正文和简介…', 'info');
    readerEmpty.hidden = true;
    retryReaderContent.disabled = refreshReaderContent.disabled = true;
    await refreshNotes(item.id);
    return;
  }
  if (!videoCover.hidden) void loadVideoCover(result, version);
  if (isLinkOnly(item)) {
    readerEmpty.hidden = true;
    await refreshNotes(item.id);
    if (version === readerVersion && annotation) jumpToAnnotation(annotation);
    return;
  }
  readerEmpty.hidden = !!result.body.trim();
  if (!result.body.trim()) {
    editReaderButton.disabled = !!readerFetches.get(item.id)?.loading;
    await refreshNotes(item.id);
    if (version === readerVersion && annotation) jumpToAnnotation(annotation);
    return;
  }
  readerBody.classList.toggle('wechat-article', /^https?:\/\/mp\.weixin\.qq\.com\//i.test(result.url));
  const html = await invoke('render_markdown', { body: result.body, images: result.images || [], url: result.url });
  if (version !== readerVersion) return;
  // 两种正文格式均由 Rust 白名单清理后再插入。
  renderReaderImages(html, item.id, version);
  const firstHeading = readerBody.firstElementChild;
  if (item.inspiration?.url) readerBody.querySelector('p')?.replaceWith(inspirationSource(item));
  readerTitle.hidden = !!item.inspiration || repeatsReaderTitle(item.title, firstHeading?.textContent || '', firstHeading?.tagName);
  readingBlocks = [...readerBody.children].map((element) => measureReadingText(element.textContent || ''));
  scheduleReadingEstimate();
  await refreshNotes(item.id);
  if (version !== readerVersion) return;
  const savedPosition = loadReaderPosition(item);
  requestAnimationFrame(() => {
    if (version !== readerVersion) return;
    restoringPosition = true;
    restorePosition(savedPosition);
    requestAnimationFrame(() => {
      if (version !== readerVersion) return;
      restoringPosition = false;
      readerReady = true;
      editReaderButton.disabled = !!readerFetches.get(item.id)?.loading;
      if (annotation) jumpToAnnotation(annotation);
    });
  });
}
async function retrieveReaderContent(force) {
  if (!currentItem || readerEditing) return;
  const item = currentItem;
  if (readerFetches.get(item.id)?.loading) return;
  const linkOnly = isLinkOnly(item);
  if (force && !window.confirm('重新获取会重新判断网页类型，并更新正文和简介。继续吗？')) return;
  readerFetches.set(item.id, { loading: true });
  updateItemFetchSpinner(item.id);
  showReaderFetchStatus(item);
  let result;
  try {
    result = await invoke('fetch_reader_content', { id: item.id, force });
    readerFetches.delete(item.id);
  } catch (error) {
    readerFetches.set(item.id, { error: `${linkOnly ? '无法更新简介' : '无法获取正文'}：${String(error)}` });
  } finally {
    updateItemFetchSpinner(item.id);
  }
  if (currentItem?.id === item.id) {
    showReaderFetchStatus(currentItem);
    if (result) {
      const version = ++readerVersion;
      currentItem.title = result.title;
      readerTitle.textContent = result.title;
      try { await showReaderContent(result, currentItem, version); }
      catch (error) { if (version === readerVersion) setReaderStatus(error); }
    } else {
      editReaderButton.disabled = !currentReaderData || linkOnly;
    }
  }
  if (result) await refresh().catch((error) => { libraryMessage.textContent = String(error); });
}
retryReaderContent.addEventListener('click', () => retrieveReaderContent(false));
refreshReaderContent.addEventListener('click', () => retrieveReaderContent(true));
for (const root of [readerBody, readerSummaryText]) root.addEventListener('click', async (event) => {
  const selection = window.getSelection();
  if (selection?.isCollapsed) {
    const notes = annotationsAtPoint(resolvedAnnotations, event.clientX, event.clientY, event.target);
    if (notes.length) {
      event.preventDefault();
      revealNote(notes[0]);
      return;
    }
  }
  const link = event.target.closest('a');
  if (!link) return;
  event.preventDefault();
  try { await invoke('open_original', { url: link.href }); }
  catch (error) { setReaderStatus(error); }
});
function setReaderFullscreen(enabled) {
  const position = readerReady ? capturePosition() : null;
  saveReaderPosition();
  const version = readerVersion;
  const layout = ++layoutVersion;
  restoringPosition = true;
  document.body.classList.toggle('reader-fullscreen', enabled);
  fullscreenButton.setAttribute('aria-pressed', String(enabled));
  fullscreenButton.setAttribute('aria-label', enabled ? '退出阅读区全屏' : '展开阅读区');
  fullscreenButton.title = enabled ? '退出阅读区全屏' : '展开阅读区';
  requestAnimationFrame(() => {
    if (version !== readerVersion || layout !== layoutVersion) return;
    restorePosition(position);
    requestAnimationFrame(() => {
      if (version !== readerVersion || layout !== layoutVersion) return;
      restoringPosition = false;
      saveReaderPosition();
    });
  });
}
fullscreenButton.addEventListener('click', () => {
  setReaderFullscreen(!document.body.classList.contains('reader-fullscreen'));
});
document.addEventListener('keydown', (event) => {
  if (!event.defaultPrevented && event.key === 'Escape' && document.body.classList.contains('reader-fullscreen') && !document.querySelector('dialog[open]')) {
    event.preventDefault();
    setReaderFullscreen(false);
  }
});
async function closeReader() {
  if (!mayLeaveReaderEditor()) return;
  closeReaderOperations();
  if (readerEditing) setReaderEditing(false);
  clearTimeout(positionTimer);
  saveReaderPosition();
  if (document.body.classList.contains('reader-fullscreen')) setReaderFullscreen(false);
  readerImageObserver?.disconnect();
  repairGate?.cancel();
  repairGate = null;
  readerVersion++;
  readerReady = false;
  restoringPosition = false;
  currentItem = null;
  document.querySelector('#reader-context').hidden = true;
  resolvedAnnotations = [];
  currentReaderData = null;
  readingBlocks = [];
  readingEstimate.hidden = true;
  readerContent.hidden = true;
  readerPlaceholder.hidden = false;
  document.body.classList.remove('reading-active');
  currentNoteId = null;
  setNotesOpen(false);
  updateRowSelection();
}
document.querySelector('#back').addEventListener('click', closeReader);
async function refreshNotes(itemId) {
  const notes = await invoke('list_reader_notes', { itemId });
  if (!currentItem || currentItem.id !== itemId || readerContent.hidden) return;
  const container = document.querySelector('#notes');
  document.querySelector('#notes-count').textContent = String(notes.length);
  toggleNotes.setAttribute('aria-label', `笔记，${notes.length} 条`);
  document.querySelector('#sidebar-notes-count').textContent = String(notes.length);
  container.replaceChildren();
  document.querySelector('#note-message').textContent = '';
  if (!notes.length) {
    const empty = document.createElement('p');
    empty.className = 'notes-empty';
    empty.textContent = '点击「新增笔记」记录想法，或选中文字后右键添加笔记。';
    container.append(empty);
  }
  page.querySelectorAll('.annotation-marker').forEach((marker) => marker.remove());
  readerBody.querySelectorAll('.annotated-image').forEach((image) => image.classList.remove('annotated-image'));
  const ranges = [];
  resolvedAnnotations = [];
  for (const note of notes) {
    const target = findAnnotation(annotationRoot(), note);
    if (target) resolvedAnnotations.push({ note, target });
    if (target?.range) ranges.push(target.range);
    if (target?.element) target.element.classList.add('annotated-image');
  }
  if (window.CSS?.highlights && window.Highlight) CSS.highlights.set('reader-annotations', new Highlight(...ranges));
  highlightCurrentNote();
  let annotationNumber = 0;
  for (const note of notes) {
    const row = document.createElement('div'); row.className = 'note'; row.dataset.noteId = note.id;
    if (!note.anchor_text) { const label = document.createElement('strong'); label.textContent = '笔记'; row.append(label); }
    if (note.anchor_text) {
      const number = document.createElement('strong'); number.className = 'annotation-number'; number.textContent = String(++annotationNumber); row.append(number);
      if (resolvedAnnotations.some((entry) => entry.note.id === note.id)) {
        const marker = document.createElement('button'); marker.type = 'button'; marker.className = 'annotation-marker'; marker.dataset.noteId = note.id; marker.textContent = String(annotationNumber); marker.setAttribute('aria-label', `查看笔记 ${annotationNumber}`);
        marker.addEventListener('click', () => revealNote(note));
        page.append(marker);
      }
      const quote = document.createElement('button'); quote.type = 'button'; quote.className = 'note-quote'; quote.textContent = note.anchor_text;
      quote.title = '定位原文'; quote.addEventListener('click', () => jumpToAnnotation(note)); row.append(quote);
    }
    if (note.body) { const text = document.createElement('p'); text.textContent = note.body; row.append(text); }
    const date = document.createElement('small');
    date.textContent = (note.updated_at ? '修改于 ' : '') + collectionDate(note.updated_at || note.created_at);
    date.title = noteTime(note.updated_at || note.created_at);
    const edit = document.createElement('button'); edit.type = 'button'; edit.className = 'text-button'; edit.textContent = '编辑'; edit.addEventListener('click', () => editor.note(currentItem, note));
    const remove = document.createElement('button'); remove.type = 'button'; remove.className = 'text-button'; remove.textContent = '删除';
    remove.addEventListener('click', () => deleteNote(note));
    const metadata = document.createElement('div');
    metadata.className = 'note-actions';
    metadata.append(date, edit, remove);
    row.classList.toggle('selected', currentNoteId === note.id);
    row.append(tagLabels(note.tags), metadata);
    container.append(row);
  }
  requestAnimationFrame(layoutAnnotationMarkers);
  return notes;
}
readerUrl.addEventListener('click', async (event) => {
  event.preventDefault();
  try { await invoke('open_original', { url: currentItem.url }); }
  catch (error) { setReaderStatus(error); }
});
videoCover.addEventListener('click', () => openReaderLink.click());
openReaderLink.addEventListener('click', async () => {
  try { await invoke('open_original', { url: currentItem.url }); }
  catch (error) { setReaderStatus(error); }
});
document.querySelector('#reader-add-note').addEventListener('click', () => editor.note(currentItem));
