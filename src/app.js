import { parseBookmarks } from './bookmarks.mjs';
import { captureReadingPosition, readingScrollTop } from './reader-position.mjs';
import { selectionAnchor, imageAnchor, findAnnotation, annotationsAtPoint, annotationPopoverPosition } from './annotation-anchor.mjs';
import { measureReadingText, estimateReadingProgress } from './reading-estimate.mjs';
import { countTagItems, matchesLibraryView, matchPattern, sortLibraryResults, toggleTag } from './library-filter.mjs';
import { initialBackupProvider } from './backup-provider.mjs';
import { initColumnResize } from './column-resize.mjs';
import { repeatsReaderTitle } from './reader-title.mjs';
import { readerNoticePresentation } from './reader-notice.mjs';
import { AI_DIAGNOSTICS_PREFERENCE, readAiDiagnosticsPreference, shouldCaptureAiTrace } from './ai-diagnostics-preference.mjs';

const appWindow = window.__TAURI__.window.getCurrentWindow();
document.querySelector('#window-minimize').addEventListener('click', () => appWindow.minimize());
document.querySelector('#window-maximize').addEventListener('click', () => appWindow.toggleMaximize());
document.querySelector('#window-close').addEventListener('click', () => appWindow.close());
document.querySelectorAll('[data-resize]').forEach((edge) => edge.addEventListener('mousedown', (event) => {
  if (event.button === 0) appWindow.startResizeDragging(edge.dataset.resize);
}));

initColumnResize(document.querySelector('.workspace'));

const brand = document.querySelector('.brand-button');
brand.addEventListener('mousedown', (event) => {
  if (event.button === 0 && event.detail === 1) appWindow.startDragging();
});
const libraryToolbar = document.querySelector('.library-toolbar');
for (const area of [libraryToolbar, document.querySelector('.reader-actions')]) {
  area.addEventListener('mousedown', (event) => {
    if (event.button !== 0 || event.target.closest('button, input, select, textarea, a, summary, details')) return;
    if (event.detail === 2) appWindow.toggleMaximize();
    else if (event.detail === 1) appWindow.startDragging();
  });
}
new ResizeObserver(() => {
  libraryToolbar.style.setProperty('--brand-height', `${brand.getBoundingClientRect().height}px`);
}).observe(brand);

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
const aiTraceSelect = document.querySelector('#ai-trace-select');
const aiTraces = new Map();
const aiDiagnosticsCheckbox = document.querySelector('#ai-diagnostics-enabled');
const aiDiagnosticsStatus = document.querySelector('#ai-diagnostics-status');
const openAiTrace = document.querySelector('#open-ai-trace');
let aiDiagnosticsEnabled = false;
function renderAiTrace() {
  const trace = aiTraces.get(aiTraceSelect.value);
  document.querySelector('#ai-trace-status').textContent = trace?.status || '本次会话暂无调用记录。';
  document.querySelector('#ai-trace-prompt').value = trace?.prompt || '';
  document.querySelector('#ai-trace-reasoning').value = trace ? (trace.reasoning || '服务尚未返回思考记录，或该服务未提供。') : '';
  document.querySelector('#ai-trace-result').value = trace?.result || '';
}
aiTraceSelect.addEventListener('change', renderAiTrace);
document.querySelector('#close-ai-trace').addEventListener('click', () => aiTraceDialog.close());
document.querySelector('#clear-ai-trace').addEventListener('click', () => { aiTraces.clear(); aiTraceSelect.replaceChildren(); renderAiTrace(); });
openAiTrace.addEventListener('click', () => { if (aiDiagnosticsEnabled) { renderAiTrace(); if (!aiTraceDialog.open) aiTraceDialog.showModal(); } });
window.__TAURI__.event.listen('ai-call-trace', ({ payload }) => {
  if (!shouldCaptureAiTrace(aiDiagnosticsEnabled, payload)) return;
  if (payload.stage === 'started') {
    const trace = { prompt: payload.prompt || '', reasoning: '', result: '', thinkingDisabled: !!payload.thinking_disabled, status: payload.thinking_disabled ? '模型输出额度耗尽，正在关闭思考后重试…' : '调用中…' };
    aiTraces.set(payload.id, trace);
    const option = document.createElement('option'); option.value = payload.id;
    option.textContent = `${new Date().toLocaleTimeString()}  ${payload.model || 'AI 调用'}`;
    aiTraceSelect.prepend(option); aiTraceSelect.value = payload.id;
    while (aiTraces.size > 20) { const oldest = aiTraces.keys().next().value; aiTraces.delete(oldest); [...aiTraceSelect.options].find((item) => item.value === oldest)?.remove(); }
    renderAiTrace();
    if (!aiTraceDialog.open) aiTraceDialog.showModal();
    return;
  }
  const trace = aiTraces.get(payload.id);
  if (!trace) return;
  if (payload.stage === 'response') { trace.reasoning = payload.reasoning || ''; trace.result = payload.content || ''; trace.status = `已收到模型结果（结束状态：${payload.finish_reason || '未知'}${trace.thinkingDisabled ? '；关闭思考后重试' : ''}）`; }
  if (payload.stage === 'failed' || payload.stage === 'parse_failed') { trace.status = payload.error || '调用未完成。'; if (payload.stage === 'failed') trace.result = payload.error || ''; }
  if (aiTraceSelect.value === payload.id) renderAiTrace();
}).catch(() => {});
async function applyAiDiagnostics(enabled, persist) {
  const previous = aiDiagnosticsEnabled;
  aiDiagnosticsEnabled = false;
  aiDiagnosticsCheckbox.disabled = true;
  aiDiagnosticsStatus.textContent = '';
  if (!enabled) {
    aiTraces.clear(); aiTraceSelect.replaceChildren(); renderAiTrace();
    if (aiTraceDialog.open) aiTraceDialog.close();
  }
  try {
    await invoke('set_ai_diagnostics_enabled', { enabled });
    aiDiagnosticsEnabled = enabled;
    aiDiagnosticsCheckbox.checked = enabled;
    openAiTrace.hidden = !enabled;
    if (persist) {
      try { localStorage.setItem(AI_DIAGNOSTICS_PREFERENCE, String(enabled)); }
      catch { aiDiagnosticsStatus.textContent = '本次已生效，但无法保存下次启动的设置。'; }
    }
  } catch {
    aiDiagnosticsEnabled = previous;
    aiDiagnosticsCheckbox.checked = previous;
    openAiTrace.hidden = !previous;
    aiDiagnosticsStatus.textContent = '无法更新 AI 诊断设置，请重试。';
  } finally { aiDiagnosticsCheckbox.disabled = false; }
}
aiDiagnosticsCheckbox.addEventListener('change', () => { applyAiDiagnostics(aiDiagnosticsCheckbox.checked, true); });
applyAiDiagnostics(readAiDiagnosticsPreference(localStorage), false);
const cloudAuthForm = document.querySelector('#cloud-auth-form');
const backupDialog = document.querySelector('#backup-dialog');
let baiduAuthorizationUrl = '';
const cloudEl = id => document.getElementById(id);
let locations = [];
let editing = null;
let cloudSyncRunning = false;
let cloudSyncTimer;
const savedBackupProvider = localStorage.getItem('backup-provider');
const providerOf = item => item.provider;
const providerLabels = { baidu:'百度网盘', onedrive:'OneDrive', webdav:'WebDAV' };
let oneDriveClientId = '';
let oneDriveLogin = null;
function cancelOneDriveLogin() {
  if (!oneDriveLogin) return;
  oneDriveLogin = null;
  invoke('onedrive_cancel').catch(() => {});
  setOneDriveBusy(false);
}
backupDialog.addEventListener('close', cancelOneDriveLogin);
let provider = initialBackupProvider(savedBackupProvider, false);
let editorOpen = false;
const backupBody = backupDialog.querySelector('.backup-body');
function updateBackupProvider() {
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
  cloudEl('sync-all').disabled = cloudSyncRunning;
  cloudEl('add-location').classList.toggle('primary', !locations.length);
  cloudEl('location-title').textContent = locations.length ? '备份位置' : '连接百度网盘、OneDrive 或 WebDAV';
}
function showBackupOverview(next = provider) {
  cancelOneDriveLogin();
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
function scheduleSync() {
  clearTimeout(cloudSyncTimer);
  if (locations[0]?.enabled) cloudSyncTimer = setTimeout(() => runCloudSync(true),3600000);
}
async function reloadLocations() {
  oneDriveClientId = await invoke('onedrive_client_id');
  const legacy = { selected: savedBackupProvider || '', mode: localStorage.getItem('backup-mode-baidu') || 'bidirectional' };
  for (const k of ['webdav','baidu']) legacy[k] = localStorage.getItem('backup-enabled-'+k) ?? String(savedBackupProvider === k);
  locations = await invoke('cloud_locations',{legacy});

  const list = cloudEl('locations');
  list.replaceChildren();
  function action(row,label,fn) {
    const b = document.createElement('button');
    b.type = 'button';
    b.textContent = label;
    b.onclick = async () => {
      if (cloudSyncRunning) { showBackupOverview(); syncResult.textContent = '正在同步，请稍后再操作。'; return; }
      try { await fn(); } catch (e) { showBackupOverview(); syncResult.textContent = String(e); }
    };
    row.append(b);
  }
  locations.forEach((item,index) => {
    const row = document.createElement('div');
    row.className = 'cloud-location';
    const name = document.createElement('span');
    const role = document.createElement('b');
    role.textContent = index ? '从库' : '主库';
    row.append(role);
    name.textContent = item.name;
    const detail = document.createElement('small');
    const label = providerLabels[providerOf(item)];
    detail.textContent = [item.dav?.url || (item.name === label ? '' : label),item.expired ? '授权已过期' : item.enabled ? '自动同步已开启' : '自动同步已关闭',index ? '只写' : ({pull:'只读',push:'只写',bidirectional:'双向'})[item.mode]].filter(Boolean).join(' · ');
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
    action(row,'编辑',() => {
      const actions = cloudEl('location-actions');
      actions.replaceChildren();
      if (index) action(actions,'设为主库',() => {
        if (window.confirm('将此位置设为双向同步的主库？原主库将只接收备份。')) return change(false);
      });
      if (index || locations.length === 1) action(actions,'移除位置',()=>change(true));
      editLocation(item);
    });
    list.append(row);
  });

  updateBackupProvider();
  scheduleSync();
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
async function runCloudSync(automatic = false, choice = null) {
  if (cloudSyncRunning || !locations.length) return;
  cloudSyncRunning = true;
  cloudEl('cloud-recovery').hidden = true;
  updateBackupProvider();
  syncResult.textContent = '正在同步主库和从库…';
  cloudEl('cloud-progress-text').textContent = '';
  try {
    const localStorage = snapshotLocalStorage();
    if (choice) await invoke('baidu_recover_incomplete_snapshot',{localStorage,choice});
    const results = await invoke('cloud_sync',{localStorage,automatic});
    syncResult.textContent = results.join('\n');
    if (results.some(s=>s.includes('备份失败'))) libraryMessage.textContent = syncResult.textContent;
  } catch (error) {
    syncResult.textContent = libraryMessage.textContent = '同步失败：'+error;
    cloudEl('cloud-recovery').hidden = !String(error).includes('云端数据库和时间文件不完整');
    if (!cloudEl('cloud-recovery').hidden && !editorOpen) backupBody.scrollTop = 0;
  } finally {
    cloudSyncRunning = false;
    cloudEl('cloud-progress-container').hidden = true;
    cloudEl('cloud-progress-text').textContent = '';
    updateBackupProvider();
    scheduleSync();
  }
}
cloudEl('sync-all').onclick = () => runCloudSync();
for (const choice of ['cloud','local']) {
  cloudEl('cloud-recover-'+choice).onclick = () => {
    if (window.confirm(choice === 'cloud' ? '以云端为准还原本地并同步从库？' : '以本地为准修复主库并同步从库？')) runCloudSync(false,choice);
  };
}
function editData(k) {
  return {id: editing?.id ?? null,name:cloudEl(k+'-name').value.trim(),mode:cloudEl(k+'-mode').value,enabled:cloudEl(k+'-enabled').checked};
}
async function savedLocation() {
  cloudEl('cloud-auth-step').hidden = true;
  await reloadLocations();
  chooseBackup(provider);
  syncResult.textContent = '位置已保存。';
  if (locations[0]?.enabled) await runCloudSync(true);
}
async function saveLocation(k) {
  const submit = k === 'webdav' ? cloudEl('webdav-form').querySelector('[type=submit]') : cloudEl(k+'-save');
  if (submit.disabled) return;
  submit.disabled = true;
  const dav = k === 'webdav' ? {url:cloudEl('webdav-url').value,username:cloudEl('webdav-username').value,password:cloudEl('webdav-password').value,allow_invalid_cert:cloudEl('webdav-insecure').checked} : null;
  const status = cloudEl(k === 'baidu' ? 'cloud-auth-status' : k+'-status');
  status.textContent = dav ? '正在测试连接…' : '正在保存…';
  try {
    await invoke('cloud_save',{edit:editData(k),dav});
    status.textContent = '';
    await savedLocation();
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
  const login = oneDriveLogin = {};
  setOneDriveBusy(true);
  status.textContent = '请在系统浏览器中登录 Microsoft 账号，完成后返回 PageHub。';
  try {
    await invoke('onedrive_authorize', {edit:editData('onedrive'),clientId:cloudEl('onedrive-client').value.trim()});
    if (oneDriveLogin !== login) return;
    oneDriveLogin = null;
    setOneDriveBusy(false);
    await savedLocation();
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
  if (payload !== 'ok') { cloudEl('cloud-auth-status').textContent = '授权失败：'+payload; return; }
  try { await savedLocation(); } catch (error) { syncResult.textContent = String(error); }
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
  button.disabled = true;
  status.textContent = '正在请求授权…';
  try {
    const result = await invoke('baidu_begin_authorization',{edit:editData('baidu')});
    baiduAuthorizationUrl = result.authorization_url;
    document.querySelector('#cloud-auth-step').hidden = false;
    status.textContent = '请在打开的窗口中完成百度授权。';
    status.scrollIntoView({block:'nearest'});
  } catch (error) { status.textContent = String(error); }
  finally { button.disabled = false; }
}
document.querySelector('#cloud-auth-external').addEventListener('click', async () => {
  try { await invoke('open_original', { url: baiduAuthorizationUrl }); }
  catch (error) { document.querySelector('#cloud-auth-status').textContent = String(error); }
});
document.querySelector('#cloud-auth-finish').addEventListener('click', async () => {
  const status = document.querySelector('#cloud-auth-status');
  try { await invoke('baidu_finish_authorization', { callbackUrl: document.querySelector('#cloud-callback').value }); document.querySelector('#cloud-callback').value = ''; await savedLocation(); }
  catch (error) { status.textContent = String(error); }
});
const aboutDialog = document.querySelector('#about-dialog');
const aboutStatus = document.querySelector('#about-status');
document.querySelector('#open-about').addEventListener('click', async () => {
  document.querySelector('#settings-menu').open = false;
  document.querySelector('#settings-menu summary').focus();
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
  document.querySelector('#settings-menu').open = false;
  extensionStatus.textContent = '';
  document.querySelector('#extension-dialog details').open = false;
  document.querySelector('#extension-dialog').showModal();
});
document.querySelector('#close-extension').addEventListener('click', () => document.querySelector('#extension-dialog').close());
document.querySelector('#open-edge-extension').addEventListener('click', async () => {
  extensionStatus.textContent = '';
  try { await invoke('open_edge_extension'); }
  catch (error) { extensionStatus.textContent = String(error); }
});
document.querySelector('#export-extension').addEventListener('click', async () => {
  extensionStatus.textContent = '';
  try {
    const path = await invoke('export_browser_extension', { format: 'zip' });
    if (path) extensionStatus.textContent = `插件包已保存：${path}`;
  } catch (error) { extensionStatus.textContent = `导出失败：${error}`; }
});
function snapshotLocalStorage() {
  const snapshot = {};
  for (let i = 0; i < localStorage.length; i++) {
    const key = localStorage.key(i);
    if (key !== AI_DIAGNOSTICS_PREFERENCE) snapshot[key] = localStorage.getItem(key);
  }
  return snapshot;
}
const form = document.querySelector('#add-form');
const settingsForm = document.querySelector('#ai-form');
const items = document.querySelector('#items');
const message = document.querySelector('#message');
const libraryMessage = document.querySelector('#library-message');
document.querySelector('#library-notice-dismiss').addEventListener('click', () => { libraryMessage.textContent = ''; });
document.querySelector('#backup-now').addEventListener('click', () => {
  document.querySelector('#settings-menu').open = false;
  document.querySelector('#backup-form').reset();
  document.querySelector('#backup-message').textContent = '';
  document.querySelector('#backup-message').hidden = true;
  document.querySelector('#backup-result').hidden = true;
  showBackupOverview(cloudEl('cloud-recovery').hidden ? provider : 'baidu');
  backupDialog.showModal();
});
document.querySelector('#close-backup').addEventListener('click', () => backupDialog.close());
document.querySelector('#restore-backup').addEventListener('click', async (event) => {
  if (!window.confirm('还原会替换当前收藏和阅读设置。应用会先保存一份当前数据，是否继续？')) return;
  const button = event.currentTarget;
  const status = document.querySelector('#backup-message');
  button.disabled = true;
  status.hidden = true;
  document.querySelector('#backup-result').hidden = true;
  try {
    const result = await invoke('restore_backup', { localStorage: snapshotLocalStorage() });
    if (!result) return;
    await invoke('mark_collection_read');
    if (result.local_storage) {
      const diagnostics = localStorage.getItem(AI_DIAGNOSTICS_PREFERENCE);
      delete result.local_storage[AI_DIAGNOSTICS_PREFERENCE];
      localStorage.clear();
      if (diagnostics !== null) localStorage.setItem(AI_DIAGNOSTICS_PREFERENCE, diagnostics);
      for (const [key, value] of Object.entries(result.local_storage)) localStorage.setItem(key, value);
    }
    window.alert(`备份已还原。还原前的数据保存在：${result.safety_backup}\n界面将重新加载。`);
    window.location.reload();
  } catch (error) { status.textContent = `还原失败：${error}`; status.hidden = false; }
  finally { button.disabled = false; }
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
async function exportReaderContent(format) {
  if (!currentItem) return;
  if (readerEditing) { setReaderStatus('请先保存或取消正文编辑，再导出。'); return; }
  const version = readerVersion;
  const buttons = [document.querySelector('#export-md'), document.querySelector('#export-pdf')];
  buttons.forEach(button => { button.disabled = true; });
  setReaderStatus('请选择保存路径……', 'info');
  try {
    const path = await invoke(format === 'pdf' ? 'export_pdf' : 'export_markdown', { id: currentItem.id });
    if (version === readerVersion) setReaderStatus(path ? `已导出：${path}` : '已取消导出。', path ? 'success' : 'info');
  } catch (error) { if (version === readerVersion) setReaderStatus(`导出失败：${error}`); }
  finally { buttons.forEach(button => { button.disabled = false; }); }
}
document.querySelector('#export-md').addEventListener('click', () => exportReaderContent('md'));
document.querySelector('#export-pdf').addEventListener('click', () => exportReaderContent('pdf'));
function showSettingsFeedback(prefix, message = '', success = false) {
  const ok = document.querySelector(`#${prefix}-success`);
  const error = document.querySelector(`#${prefix}-message`);
  ok.hidden = !success;
  error.hidden = success || !message;
  error.textContent = success ? '' : message;
}
const analyzeButton = document.querySelector('#analyze');
const saveButton = document.querySelector('#add-dialog button[form="add-form"]');
const aiDialog = document.querySelector('#ai-dialog');
const mcpDialog = document.querySelector('#mcp-dialog');
const readerSettingsDialog = document.querySelector('#reader-settings-dialog');
const addDialog = document.querySelector('#add-dialog');
const createTagDialog = document.querySelector('#create-tag-dialog');
const editTagsDialog = document.querySelector('#edit-tags-dialog');
const createTagForm = document.querySelector('#create-tag-form');
const editTagsForm = document.querySelector('#edit-tags-form');
const editTagsInput = document.querySelector('#edit-tags-input');
const createTagMessage = document.querySelector('#create-tag-message');
const editTagsMessage = document.querySelector('#edit-tags-message');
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
let editingItem = null;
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
document.querySelector('#open-bookmark-import').addEventListener('click', () => { document.querySelector('#settings-menu').open = false; bookmarkImportMessage.textContent = ''; bookmarkImportDialog.showModal(); });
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
document.querySelector('#open-add').addEventListener('click', () => { renderTagChoices(form.elements.tags, document.querySelector('#add-tag-choices')); addDialog.showModal(); });
document.querySelector('#close-add').addEventListener('click', () => addDialog.close());
document.querySelector('#cancel-add').addEventListener('click', () => addDialog.close());
document.querySelector('#add-tag').addEventListener('click', () => {
  tagSortMenu.open = false;
  editingTag = null;
  document.querySelector('#create-tag-heading').textContent = '添加标签';
  document.querySelector('#create-tag-hint').textContent = '创建后可在文章的“编辑收藏”中使用。';
  document.querySelector('#save-tag-button').textContent = '添加标签';
  document.querySelector('#new-tag-name').value = '';
  createTagForm.reset();
  createTagMessage.textContent = '';
  createTagDialog.showModal();
});
document.querySelector('#close-create-tag').addEventListener('click', () => createTagDialog.close());
document.querySelector('#close-edit-tags').addEventListener('click', () => editTagsDialog.close());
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
function parsedTags(value) {
  return value.split(/[,，]/).map((tag) => tag.trim()).filter(Boolean);
}
function renderTagChoices(input = editTagsInput, choices = document.querySelector('#edit-tag-choices')) {
  const selected = parsedTags(input.value);
  choices.replaceChildren();
  const tags = [...availableTags];
  for (const tag of selected) {
    if (!tags.some((candidate) => candidate.toLowerCase() === tag.toLowerCase())) tags.push(tag);
  }
  for (const tag of tags) {
    const active = selected.some((candidate) => candidate.toLowerCase() === tag.toLowerCase());
    const button = document.createElement('button');
    button.type = 'button'; button.textContent = tag; button.classList.toggle('active', active);
    button.setAttribute('aria-pressed', String(active));
    button.addEventListener('click', () => {
      const current = parsedTags(input.value);
      const exists = current.some((candidate) => candidate.toLowerCase() === tag.toLowerCase());
      input.value = (exists ? current.filter((candidate) => candidate.toLowerCase() !== tag.toLowerCase()) : [...current, tag]).join(', ');
      renderTagChoices(input, choices);
      [...choices.children].find((choice) => choice.textContent === tag)?.focus();
    });
    choices.append(button);
  }
}
editTagsInput.addEventListener('input', () => renderTagChoices());
form.elements.tags.addEventListener('input', () => renderTagChoices(form.elements.tags, document.querySelector('#add-tag-choices')));
async function openTagEditor(item) {
  if (!mayLeaveReaderEditor()) return;
  if (readerEditing) await leaveReaderEditor();
  editingItem = item;
  document.querySelector('#edit-item-title').value = item.title;
  document.querySelector('#edit-item-summary').value = item.summary;
  editTagsInput.value = item.tags.join(', ');
  editTagsMessage.textContent = '';
  document.querySelector('#edit-note-body-field').hidden = item.content_type !== 'note';
  if (item.content_type === 'note') {
    try { document.querySelector('#edit-note-body').value = (await invoke('get_reader_item', { id: item.id })).body; }
    catch (error) { libraryMessage.textContent = String(error); return; }
  }
  renderTagChoices();
  editTagsDialog.showModal();
}
editTagsForm.addEventListener('submit', async (event) => {
  event.preventDefault();
  if (!editingItem) return;
  editTagsMessage.textContent = '';
  try {
    const item = { id: editingItem.id, title: document.querySelector('#edit-item-title').value, summary: document.querySelector('#edit-item-summary').value, tags: parsedTags(editTagsInput.value), body: editingItem.content_type === 'note' ? document.querySelector('#edit-note-body').value : null };
    await invoke('edit_item', { item });
    if (currentItem?.id === item.id) {
      currentItem = { ...currentItem, title: item.title.trim(), summary: item.summary.trim(), tags: item.tags };
      readerTitle.textContent = currentItem.title;
      if (isLinkOnly(currentItem)) showReaderKind(currentItem);
      if (item.body !== null) await openReader(currentItem);
    }
    await refresh();
    editTagsDialog.close();
  } catch (error) { editTagsMessage.textContent = String(error); }
});
document.querySelector('#open-ai').addEventListener('click', () => {
  document.querySelector('#settings-menu').open = false;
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
  document.querySelector('#settings-menu').open = false;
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
  document.querySelector('#settings-menu').open = false;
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
let lastAnalyzedUrl = '';
let pendingBody = '';
let pendingSourceNote = '';
let pendingImages = [];
let pendingSourceIncomplete = false;
let pendingContentType = null;
let classificationVersion = 0;
let classificationTimer;
const contentKindHint = document.querySelector('#content-kind-hint');
function setAddMode() {
  const note = form.elements.mode.value === 'note';
  document.querySelector('#link-fields').hidden = note;
  document.querySelector('#note-body-field').hidden = !note;
  document.querySelector('#collection-note-field').hidden = note;
  document.querySelectorAll('[data-add-mode]').forEach((button) => button.setAttribute('aria-pressed', String(button.dataset.addMode === form.elements.mode.value)));
  form.elements.url.required = !note;
  form.elements.url.disabled = note;
  message.textContent = '';
}
form.elements.mode.addEventListener('change', setAddMode);
document.querySelectorAll('[data-add-mode]').forEach((button) => button.addEventListener('click', () => { form.elements.mode.value = button.dataset.addMode; setAddMode(); }));
setAddMode();
const contentHints = {
  article: '将读取网页来判断类型。文章提取正文，其他网站只生成简介。',
  website: '已识别为网站，仅保存标题、链接和简介。',
  repo: '识别为代码仓库：根据公开项目信息生成简介。',
  github_repo: '识别为 GitHub 项目：保存 README 正文并生成简介。',
  profile: '识别为 GitHub 用户：根据公开资料生成简介。',
  video: '识别为视频：保存视频简介，正文页提供观看入口。',
};
async function showContentKind(url) {
  const version = ++classificationVersion;
  if (!url || !form.elements.url.checkValidity()) {
    contentKindHint.textContent = '文章提取正文，门户、资源站等网站只生成简介。';
    return;
  }
  try {
    const kind = await invoke('classify_url', { url });
    if (version === classificationVersion && form.elements.url.value.trim() === url) {
      contentKindHint.textContent = contentHints[kind] || contentHints.article;
    }
  } catch {
    if (version === classificationVersion) contentKindHint.textContent = '请输入有效的 HTTP 或 HTTPS 网址。';
  }
}
async function analyzeUrl() {
  if (analyzeButton.disabled) return;
  const url = form.elements.url.value.trim();
  if (!url || !form.elements.url.reportValidity()) return;
  const existing = allItems.find(item => item.url === new URL(url).href);
  if (existing) {
    message.textContent = '该链接已收录，请在收藏列表中打开已有内容。';
    return;
  }
  analyzeButton.disabled = true;
  saveButton.disabled = true;
  const initial = { title: form.elements.title.value, summary: form.elements.summary.value, tags: form.elements.tags.value };
  message.textContent = '正在读取网页并生成摘要，请稍候……';
  try {
    const result = await invoke('analyze_url', { url });
    if (form.elements.mode.value !== 'link' || form.elements.url.value.trim() !== url) return;
    if (form.elements.title.value === initial.title) form.elements.title.value = result.title;
    if (form.elements.summary.value === initial.summary) form.elements.summary.value = result.summary;
    if (!initial.tags.trim() && form.elements.tags.value === initial.tags) {
      form.elements.tags.value = result.tags.join(', ');
      renderTagChoices(form.elements.tags, document.querySelector('#add-tag-choices'));
    }
    pendingBody = result.body;
    pendingSourceNote = result.warning || '';
    pendingImages = result.images || [];
    pendingSourceIncomplete = !!result.source_incomplete;
    pendingContentType = result.content_type;
    classificationVersion++;
    clearTimeout(classificationTimer);
    if (result.deleted) {
      contentKindHint.textContent = '';
    } else {
      contentKindHint.textContent = result.content_type === 'article' && result.body.trim()
        ? '已识别为文章，收录时会保存正文。'
        : contentHints[result.content_type];
    }
    lastAnalyzedUrl = url;
    message.textContent = result.warning || '解析完成，可以检查或修改后保存。';
  } catch (error) {
    if (form.elements.url.value.trim() === url) {
      lastAnalyzedUrl = url;
      message.textContent = `${String(error)}；可手工填写标题、简介和标签后保存。`;
    }
  }
  finally { analyzeButton.disabled = false; saveButton.disabled = false; }
}
analyzeButton.addEventListener('click', analyzeUrl);
form.elements.url.addEventListener('input', () => {
  clearTimeout(classificationTimer);
  classificationVersion++;
  const url = form.elements.url.value.trim();
  classificationTimer = setTimeout(() => showContentKind(url), 150);
  if (lastAnalyzedUrl && form.elements.url.value.trim() !== lastAnalyzedUrl) {
    form.elements.title.value = '';
    form.elements.summary.value = '';
    form.elements.tags.value = '';
    renderTagChoices(form.elements.tags, document.querySelector('#add-tag-choices'));
    pendingBody = '';
    pendingSourceNote = '';
    pendingImages = [];
    pendingSourceIncomplete = false;
    pendingContentType = null;
    lastAnalyzedUrl = '';
  }
});
form.elements.url.addEventListener('blur', () => {
  const url = form.elements.url.value.trim();
  if (url && url !== lastAnalyzedUrl && form.elements.url.checkValidity()) analyzeUrl();
});
let refreshVersion = 0;
async function refresh() {
  const version = ++refreshVersion;
  const query = document.querySelector('#search').value.trim();
  const [result, tags, notes] = await Promise.all([
    invoke('list_items', { query }),
    invoke('list_desktop_tags'),
    invoke('list_all_reader_notes'),
  ]);
  if (version !== refreshVersion) return;
  if (query !== activeQuery) searchSort = 'relevance';
  activeQuery = query;
  libraryMessage.textContent = '';
  allItems = result.items;
  searchHighlights = matchPattern(result.highlights.join(' '));
  allNotes = notes;
  availableTags = tags;
  if (addDialog.open) renderTagChoices(form.elements.tags, document.querySelector('#add-tag-choices'));
  renderItems();
}
let allItems = [];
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
document.querySelector('#clear-tag-filters').addEventListener('click', () => {
  selectedTags = [];
  selectedUncategorized = false;
  renderItems();
});
function noteTime(value) {
  const date = new Date(`${value.replace(' ', 'T')}Z`);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}
function collectionDate(value) {
  const date = new Date(`${value.replace(' ', 'T')}Z`);
  if (Number.isNaN(date.getTime())) return value;
  return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, '0')}-${String(date.getDate()).padStart(2, '0')}`;
}
function renderItems() {
  document.querySelector('#clear-tag-filters').hidden = selectedTags.length === 0 && !selectedUncategorized;
  document.querySelector('#count-unread').textContent = allItems.filter((item) => !item.archived).length;
  document.querySelector('#count-liked').textContent = allItems.filter((item) => item.liked && !item.archived).length;
  document.querySelector('#count-archive').textContent = allItems.filter((item) => item.archived).length;
  document.querySelector('#count-notes').textContent = allItems.filter((item) => item.note_count > 0 || item.content_type === 'note').length;
  const tagFilters = document.querySelector('#tag-filters');
  tagFilters.replaceChildren();
  const tagDates = (tag) => allItems.filter((item) => item.tags.some((value) => value.toLowerCase() === tag.toLowerCase()))
    .map((item) => item.created_at || '').sort();
  const orderedTags = [...availableTags].sort((a, b) => {
    if (tagSort === 'count') return countTagItems(allItems, currentView, b) - countTagItems(allItems, currentView, a) || a.localeCompare(b);
    if (tagSort === 'oldest') return (tagDates(a)[0] || '').localeCompare(tagDates(b)[0] || '') || a.localeCompare(b);
    if (tagSort === 'newest') return (tagDates(b)[0] || '').localeCompare(tagDates(a)[0] || '') || a.localeCompare(b);
    if (tagSort === 'recent') return (tagDates(b).at(-1) || '').localeCompare(tagDates(a).at(-1) || '') || a.localeCompare(b);
    return a.localeCompare(b, undefined, { sensitivity: 'base' });
  });
  for (const tag of orderedTags) {
    const row = document.createElement('div');
    row.className = 'tag-row';
    const button = document.createElement('button');
    button.type = 'button'; button.className = 'tag-filter';
    const name = document.createElement('span'); name.className = 'tag-name'; name.textContent = tag;
    const count = document.createElement('span'); count.className = 'tag-count'; count.textContent = `(${countTagItems(allItems, currentView, tag)})`;
    const icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    icon.setAttribute('viewBox', '0 0 24 24'); icon.setAttribute('aria-hidden', 'true'); icon.classList.add('tag-row-icon');
    const shape = document.createElementNS('http://www.w3.org/2000/svg', 'path'); shape.setAttribute('d', 'M4 5h7l9 9-6 6-9-9z M8 8h.01'); icon.append(shape);
    button.append(icon, name, count);
    const selected = selectedTags.some((value) => value.toLowerCase() === tag.toLowerCase());
    button.classList.toggle('active', selected);
    button.setAttribute('aria-pressed', String(selected));
    button.addEventListener('click', (event) => {
      selectedUncategorized = false;
      selectedTags = selected || event.shiftKey ? toggleTag(selectedTags, tag) : [tag];
      renderItems();
    });
    row.append(button);
    tagFilters.append(row);
  }
  const uncategorizedRow = document.createElement('div');
  uncategorizedRow.className = 'tag-row';
  const uncategorizedButton = document.createElement('button');
  uncategorizedButton.type = 'button'; uncategorizedButton.className = 'tag-filter';
  const uncategorizedName = document.createElement('span'); uncategorizedName.className = 'tag-name'; uncategorizedName.textContent = '无标签';
  const uncategorizedCount = document.createElement('span'); uncategorizedCount.className = 'tag-count';
  uncategorizedCount.textContent = `(${allItems.filter((item) => !item.tags.length && matchesLibraryView(item, currentView, [])).length})`;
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
  const titles = { unread: '首页', liked: '喜欢', archive: '归档', notes: '笔记' };
  const singleSelectedTag = selectedTags.length === 1 ? selectedTags[0] : null;
  document.querySelector('#list-heading').textContent = singleSelectedTag || titles[currentView];
  document.querySelector('#tag-management-actions').hidden = !singleSelectedTag;
  const order = activeQuery ? searchSort : listSort;
  document.querySelectorAll('[data-list-sort]').forEach((button) => {
    button.hidden = button.dataset.listSort === 'relevance' && !activeQuery;
    button.dataset.selected = String(button.dataset.listSort === order);
  });
  document.querySelectorAll('.nav-item').forEach((button) => button.classList.toggle('active', button.dataset.view === currentView));
  const result = allItems.filter((item) => matchesLibraryView(item, currentView, selectedTags)
    && (!selectedUncategorized || !item.tags.length));
  sortLibraryResults(result, order);
  document.querySelector('#reader-context').hidden = !currentItem || result.some((item) => item.id === currentItem.id);
  items.replaceChildren();
  document.querySelector('#count').textContent = `${result.length} 条`;
  if (!result.length) {
    const empty = document.createElement('p');
    empty.className = 'library-empty';
    const searching = !!document.querySelector('#search').value.trim();
    const filtered = selectedTags.length > 0 || selectedUncategorized;
    empty.textContent = searching ? '没有找到匹配的收藏，请尝试其他关键词。' : filtered ? '此标签下暂无符合条件的收藏。' : ({ unread: '还没有收藏，点击上方 + 添加链接或文章。', liked: '喜欢的收藏会显示在这里。', archive: '归档后的收藏会显示在这里。', notes: '手写文章和阅读批注会显示在这里。' })[currentView];
    items.append(empty);
  }
  if (currentView === 'notes') {
    for (const item of result) {
      const group = document.createElement('section'); group.className = 'annotation-group';
      const heading = document.createElement('button'); heading.type = 'button'; heading.className = 'annotation-group-title'; heading.textContent = item.title;
      heading.addEventListener('click', () => openReader(item)); group.append(heading);
      const itemNotes = allNotes.filter((entry) => entry.item_id === item.id);
      const meta = document.createElement('p'); meta.className = 'annotation-group-meta';
      meta.textContent = `${item.content_type === 'note' ? '手写文章' : '收藏文章'} · ${itemNotes.length} 条阅读笔记`; group.append(meta);
      for (const note of itemNotes) {
        const button = document.createElement('button'); button.type = 'button'; button.className = 'annotation-list-entry';
        if (note.anchor_text) {
          const quote = document.createElement('span'); quote.className = 'annotation-list-quote'; quote.textContent = note.anchor_text; button.append(quote);
        }
        const date = document.createElement('small'); date.textContent = noteTime(note.created_at);
        if (note.body) { const text = document.createElement('span'); text.className = 'annotation-list-body'; text.textContent = note.body; button.append(text); }
        button.append(date); button.addEventListener('click', () => openReader(item, note)); group.append(button);
      }
      items.append(group);
    }
    return;
  }
  const pattern = searchHighlights;
  function appendMatches(element, text) {
    if (!pattern) { element.textContent = text; return; }
    text.split(pattern).forEach((part, index) => {
      if (index % 2 === 0) { element.append(part); return; }
      const mark = document.createElement('mark');
      mark.textContent = part;
      element.append(mark);
    });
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
    const type = ['profile', 'github_repo'].includes(item.content_type) ? 'repo' : item.content_type;
    const icons = { article: ['文章链接', 'M6 3h8l4 4v14H6z M14 3v5h4 M9 12h6 M9 16h6'], website: ['网站链接', 'M4 5h16v14H4z M4 9h16 M7 7h.1'], video: ['视频链接', 'M3 5h18v14H3z M10 9l5 3-5 3z'], repo: ['代码库', 'M5 3h13v18H5z M8 3v18 M11 8l-2 2 2 2 M14 8l2 2-2 2'], note: ['笔记文章', 'M5 4h14v16H5z M8 8h8 M8 12h8 M8 16h5'] };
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
    const tags = document.createElement('div'); tags.className = 'item-tags';
    for (const name of item.tags.slice(0, 3)) {
      const tag = document.createElement('span'); tag.className = 'item-tag'; tag.classList.toggle('is-filtered', selectedTags.some((value) => value.toLowerCase() === name.toLowerCase())); tag.textContent = name; tag.title = name; tags.append(tag);
    }
    if (item.tags.length > 3) {
      const more = document.createElement('span'); more.className = 'item-tags-more'; more.textContent = `+${item.tags.length - 3}`;
      more.title = item.tags.slice(3).join('、'); more.setAttribute('aria-label', `还有 ${item.tags.length - 3} 个标签：${more.title}`); tags.append(more);
    }
    const actions = document.createElement('div'); actions.className = 'item-actions';
    if (item.note_count > 0) {
      const count = document.createElement('span'); count.className = 'item-note-count';
      count.setAttribute('role', 'img'); count.setAttribute('aria-label', `笔记，${item.note_count} 条`); count.title = `笔记 ${item.note_count} 条`;
      const icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); icon.setAttribute('viewBox', '0 0 24 24'); icon.setAttribute('aria-hidden', 'true');
      const path = document.createElementNS('http://www.w3.org/2000/svg', 'path'); path.setAttribute('d', 'M5 4.5h14v11l-5 4H5zM14 19.5v-4h5M8 8h8M8 11h7'); icon.append(path);
      const number = document.createElement('span'); number.textContent = String(item.note_count); count.append(icon, number); actions.append(count);
    }
    function actionButton(label, path, active = false) {
      const button = document.createElement('button'); button.type = 'button'; button.title = label; button.setAttribute('aria-label', label);
      if (active) button.classList.add('active');
      const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); svg.setAttribute('viewBox', '0 0 24 24'); svg.setAttribute('aria-hidden', 'true');
      const shape = document.createElementNS('http://www.w3.org/2000/svg', 'path'); shape.setAttribute('d', path); svg.append(shape); button.append(svg);
      return button;
    }
    const editTags = actionButton('编辑收藏', 'M4 20h4l11-11-4-4L4 16z M13 7l4 4');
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
    const addNote = actionButton('新增笔记', 'M4 4h16v11l-5 5H4z M15 20v-5h5 M8 11h6 M11 8v6');
    addNote.addEventListener('click', async () => {
      await openReader(item);
      if (currentItem?.id !== item.id) return;
      setNotesOpen(true);
      if (!readerNotesSection.hidden) document.querySelector('#note-input').focus();
    });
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
  invoke('mark_collection_read').catch(() => {});
  currentView = button.dataset.view;
  renderItems();
}));
document.querySelector('#tag-filters').addEventListener('click', () => { invoke('mark_collection_read').catch(() => {}); });
let searchTimer;
document.querySelector('#search').addEventListener('input', () => {
  ++refreshVersion;
  clearTimeout(searchTimer);
  searchTimer = setTimeout(() => refresh().catch((error) => { libraryMessage.textContent = String(error); }), 180);
});
form.addEventListener('submit', async (event) => {
  event.preventDefault(); message.textContent = '';
  const data = new FormData(form);
  if (data.get('mode') === 'note') {
    try {
      await invoke('create_note_article', { note: { title: data.get('title'), summary: data.get('summary'), tags: parsedTags(data.get('tags')), body: data.get('body') } });
      form.reset(); setAddMode(); lastAnalyzedUrl = ''; pendingBody = ''; pendingSourceNote = ''; pendingImages = []; pendingSourceIncomplete = false; pendingContentType = null; classificationVersion++; await refresh(); addDialog.close();
    } catch (error) { message.textContent = String(error); }
    return;
  }
  const item = { url: data.get('url'), title: data.get('title'), summary: data.get('summary'), tags: data.get('tags').split(/[,，]/).map((tag) => tag.trim()).filter(Boolean), body: pendingBody, source_note: pendingSourceNote, images: pendingImages, source_incomplete: pendingSourceIncomplete, content_type: pendingContentType };
  try { await invoke('save_item', { item, note: data.get('collectionNote') }); form.reset(); setAddMode(); lastAnalyzedUrl = ''; pendingBody = ''; pendingSourceNote = ''; pendingImages = []; pendingSourceIncomplete = false; pendingContentType = null; classificationVersion++; await showContentKind(''); await refresh(); addDialog.close(); }
  catch (error) { message.textContent = String(error); }
});
refreshSettings().catch((error) => { showSettingsFeedback('settings', String(error)); });
refresh().catch((error) => { libraryMessage.textContent = String(error); });
reloadLocations().then(() => {
  if (!backupDialog.open && !savedBackupProvider && locations.length) showBackupOverview(providerOf(locations[0]));
  if (locations[0]?.enabled) runCloudSync(true);
}).catch(error => { libraryMessage.textContent = '读取云备份位置失败：'+error; });
window.__TAURI__.event.listen('collection-changed', () => { refresh().catch((error) => { libraryMessage.textContent = String(error); }); });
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
function renderReaderImages(html, itemId, version) {
  readerImageObserver?.disconnect();
  const template = document.createElement('template');
  template.innerHTML = html;
  const images = template.content.querySelectorAll('img[src^="pagehub-image:"]');
  const pending = new Map();
  async function load(image) {
    if (!image.isConnected || version !== readerVersion) return;
    const hash = image.dataset.assetHash;
    try {
      if (!pending.has(hash)) pending.set(hash, invoke('load_reader_image', { id: itemId, hash }));
      const src = await pending.get(hash);
      if (image.isConnected && version === readerVersion) {
        image.src = src;
        image.classList.remove('reader-image-placeholder');
      }
    } catch (error) {
      if (!image.isConnected || version !== readerVersion) return;
      const retry = document.createElement('button');
      retry.type = 'button';
      retry.textContent = '图片未加载，重试';
      retry.title = String(error);
      retry.addEventListener('click', () => { retry.remove(); load(image); }, { once: true });
      image.after(retry);
    } finally {
      pending.delete(hash);
    }
  }
  readerImageObserver = new IntersectionObserver((entries, observer) => {
    for (const entry of entries) {
      if (!entry.isIntersecting) continue;
      observer.unobserve(entry.target);
      load(entry.target);
    }
  });
  for (const image of images) {
    image.dataset.assetHash = image.getAttribute('src').slice('pagehub-image:'.length);
    image.removeAttribute('src');
    image.classList.add('reader-image-placeholder');
    if (!image.alt) image.alt = '文章图片';
    readerImageObserver.observe(image);
  }
  readerBody.replaceChildren(template.content);
}
const editReaderButton = document.querySelector('#edit-reader-body');
const readerEditor = document.querySelector('#reader-editor');
const readerEditorInput = document.querySelector('#reader-editor-input');
const saveReaderEdit = document.querySelector('#save-reader-edit');
const cancelReaderEdit = document.querySelector('#cancel-reader-edit');
const readerNotesSection = document.querySelector('.notes-section');
const toggleNotes = document.querySelector('#toggle-notes');
const MIN_NOTES_READER_WIDTH = 700;
let notesRequested = false;
function syncNotesAvailability() {
  const narrow = reader.clientWidth < MIN_NOTES_READER_WIDTH;
  const open = notesRequested && !narrow;
  readerNotesSection.hidden = !open;
  toggleNotes.setAttribute('aria-expanded', String(open));
  toggleNotes.title = narrow ? '拉宽阅读区以显示笔记' : '显示或隐藏笔记';
}
function setNotesOpen(open) { notesRequested = open; syncNotesAvailability(); }
document.querySelector('#close-notes').addEventListener('click', () => setNotesOpen(false));
new ResizeObserver(syncNotesAvailability).observe(reader);
toggleNotes.addEventListener('click', () => {
  if (reader.clientWidth < MIN_NOTES_READER_WIDTH) { setNotesOpen(true); return; }
  setNotesOpen(!notesRequested);
});
function annotationRoot() { return isLinkOnly(currentItem) ? readerSummaryText : readerBody; }
const readingEstimate = document.querySelector('#reading-estimate');
const readerEmpty = document.querySelector('#reader-empty');
const retryReaderContent = document.querySelector('#retry-reader-content');
const refreshReaderContent = document.querySelector('#refresh-reader-content');
const readerTitle = document.querySelector('#reader-title');
const readerUrl = document.querySelector('#reader-url');
const openReaderLink = document.querySelector('#open-reader-link');
const readerSummary = document.querySelector('#reader-summary');
const readerSummaryText = document.querySelector('#reader-summary-text');
const annotationDialog = document.querySelector('#annotation-dialog');
const annotationForm = document.querySelector('#annotation-form');
const annotationMenu = document.querySelector('#annotation-context-menu');
const contextCopy = document.querySelector('#context-copy');
const contextAnnotate = document.querySelector('#context-annotate');
const annotationPopover = document.querySelector('#annotation-popover');
const annotationPopoverContent = document.querySelector('#annotation-popover-content');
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
let editingAnnotation = null;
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
let editorExpandedReader = false;
function updateEditorDirty() { document.querySelector('#reader-edit-dirty').textContent = readerEditorInput.value === currentReaderData?.body ? '没有未保存的修改' : '有未保存的修改'; }
readerEditorInput.addEventListener('input', updateEditorDirty);
function mayLeaveReaderEditor() {
  if (readerSaving) return false;
  return !readerEditing || readerEditorInput.value === currentReaderData?.body || window.confirm('正文有未保存的修改，确定放弃吗？');
}
function setReaderEditing(editing) {
  const linkOnly = isLinkOnly(currentItem);
  readerEditing = editing;
  if (editing) readerTitle.hidden = false;
  readerEditor.hidden = !editing;
  readerBody.hidden = editing || linkOnly;
  if (editing) setNotesOpen(false);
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
  clearTimeout(positionTimer); saveReaderPosition();
  readerReady = false;
  closeAnnotationMenu();
  readerEditorInput.value = currentReaderData.body;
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
  const item = currentItem; const version = readerVersion; const body = readerEditorInput.value;
  document.querySelector('#reader-edit-message').textContent = '';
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
  finally { readerSaving = false; saveReaderEdit.disabled = false; cancelReaderEdit.disabled = false; }
});
window.addEventListener('beforeunload', (event) => {
  if (readerEditing && readerEditorInput.value !== currentReaderData?.body) { event.preventDefault(); event.returnValue = ''; }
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
reader.addEventListener('scroll', () => {
  const extent = reader.scrollHeight - reader.clientHeight;
  document.querySelector('#reader-progress-fill').style.width = `${extent > 0 ? Math.min(100, reader.scrollTop / extent * 100) : 0}%`;
  scheduleReadingEstimate();
  if (!readerReady || restoringPosition) return;
  clearTimeout(positionTimer);
  positionTimer = setTimeout(saveReaderPosition, 200);
}, { passive: true });
window.addEventListener('resize', scheduleReadingEstimate);
function closeAnnotationMenu() { annotationMenu.hidden = true; }
function closeAnnotationPopover() { annotationPopover.hidden = true; }
document.querySelector('#close-annotation-popover').addEventListener('click', closeAnnotationPopover);
function showAnnotationPopover(notes, x, y) {
  const itemId = currentItem.id;
  closeAnnotationMenu();
  annotationPopoverContent.replaceChildren();
  for (const note of notes) {
    const entry = document.createElement('div'); entry.className = 'annotation-popover-entry';
    const body = document.createElement('p'); body.textContent = note.body || '仅收藏原文';
    const date = document.createElement('small'); date.textContent = note.updated_at ? `${noteTime(note.created_at)} · 修改于 ${noteTime(note.updated_at)}` : noteTime(note.created_at);
    const edit = document.createElement('button'); edit.type = 'button'; edit.className = 'text-button'; edit.textContent = '编辑';
    edit.addEventListener('click', () => { closeAnnotationPopover(); openAnnotationEditor(note); });
    const remove = document.createElement('button'); remove.type = 'button'; remove.className = 'text-button'; remove.textContent = '删除';
    remove.addEventListener('click', async () => {
      if (!window.confirm('删除这条笔记？')) return;
      try { await invoke('delete_reader_note', { id: note.id, itemId }); closeAnnotationPopover(); await refreshNotes(itemId); await refresh(); }
      catch (error) { setReaderStatus(error); }
    });
    entry.append(body, date, edit, remove); annotationPopoverContent.append(entry);
  }
  annotationPopover.hidden = false;
  const position = annotationPopoverPosition(x, y, annotationPopover.offsetWidth, annotationPopover.offsetHeight, window.innerWidth, window.innerHeight);
  annotationPopover.style.left = `${position.left}px`;
  annotationPopover.style.top = `${position.top}px`;
  annotationPopover.style.setProperty('--annotation-arrow-x', `${position.arrowX}px`);
  annotationPopover.dataset.placement = position.placement;
}
for (const root of [readerBody, readerSummaryText]) root.addEventListener('contextmenu', (event) => {
  const selection = window.getSelection();
  const image = event.target instanceof HTMLImageElement ? event.target : null;
  const anchor = image ? imageAnchor(root, image) : selectionAnchor(root, selection);
  if (!anchor) { closeAnnotationMenu(); return; }
  event.preventDefault();
  closeAnnotationPopover();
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
contextAnnotate.addEventListener('click', () => { closeAnnotationMenu(); if (selectedAnchor && currentItem) openAnnotationEditor(); });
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
  if (!annotationPopover.contains(event.target)) closeAnnotationPopover();
});
reader.addEventListener('scroll', () => { closeAnnotationMenu(); closeAnnotationPopover(); }, { passive: true });
document.addEventListener('keydown', (event) => {
  if (!annotationMenu.hidden && event.key === 'Escape') { event.preventDefault(); closeAnnotationMenu(); }
  else if (!annotationPopover.hidden && event.key === 'Escape') { event.preventDefault(); event.stopImmediatePropagation(); closeAnnotationPopover(); }
});
function openAnnotationEditor(note = null) {
  editingAnnotation = note;
  document.querySelector('#annotation-heading').textContent = note ? '编辑笔记' : '添加批注';
  document.querySelector('#annotation-quote').textContent = note ? (note.anchor_text || '普通阅读笔记') : selectedAnchor.text;
  document.querySelector('#annotation-input').value = note?.body || '';
  document.querySelector('#annotation-input').required = !!note && note.start_offset === null;
  document.querySelector('#annotation-message').textContent = '';
  annotationDialog.showModal();
}
document.querySelector('#close-annotation').addEventListener('click', () => annotationDialog.close());
annotationForm.addEventListener('submit', async (event) => {
  event.preventDefault();
  if (!currentItem) return;
  const itemId = currentItem.id;
  const body = document.querySelector('#annotation-input').value;
  const submit = annotationForm.querySelector('[type="submit"]');
  submit.disabled = true;
  try {
    if (editingAnnotation) await invoke('edit_reader_note', { id: editingAnnotation.id, itemId, body });
    else await invoke('add_annotation', { itemId, body, anchor: selectedAnchor });
    annotationDialog.close();
    selectedAnchor = null;
    readerBody.querySelectorAll('.annotation-selected-image').forEach((image) => image.classList.remove('annotation-selected-image'));
    await refreshNotes(itemId); await refresh();
  } catch (error) { document.querySelector('#annotation-message').textContent = String(error); }
  finally { submit.disabled = false; }
});
function jumpToAnnotation(note) {
  if (note.start_offset === null || note.start_offset === undefined) {
    document.querySelector('#notes').scrollIntoView({ block: 'start' });
    return;
  }
  const target = findAnnotation(annotationRoot(), note);
  if (!target) { setReaderStatus('原文内容已变化，无法准确定位这条批注；批注内容仍然保留。'); return; }
  readerBody.querySelectorAll('.annotation-selected-image').forEach((image) => image.classList.remove('annotation-selected-image'));
  if (target.element) {
    target.element.classList.add('annotation-selected-image'); target.element.scrollIntoView({ block: 'center' });
  } else {
    const selection = window.getSelection(); selection.removeAllRanges(); selection.addRange(target.range);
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
  return !!item?.url && ['website', 'repo', 'profile', 'video'].includes(item.content_type);
}
function showReaderKind(item) {
  const linkOnly = isLinkOnly(item);
  const kind = document.querySelector('#reader-kind');
  kind.hidden = !linkOnly || item.content_type === 'video';
  kind.textContent = ({video:'视频',website:'网站',repo:'代码仓库',profile:'主页'})[item.content_type] || '链接';
  document.querySelector('#reader-link-actions').hidden = !linkOnly;
  openReaderLink.textContent = item.content_type === 'video' ? '打开视频 ↗' : '打开原网页 ↗';
  readerSummary.hidden = !linkOnly && !item.summary.trim();
  readerSummary.classList.toggle('link-summary', linkOnly);
  document.querySelector('#reading-page').classList.toggle('link-page', linkOnly);
  readerSummaryText.textContent = item.summary.trim() || '暂无简介';
  readerBody.hidden = linkOnly;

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
    setReaderStatus(isLinkOnly(item) ? '正在读取网页并更新简介……' : '正在后台读取网页；若需登录或验证，将显示收录窗口……', 'info');
  } else if (state?.error) {
    setReaderStatus(state.error);
  }
}
function updateItemFetchSpinner(id) {
  const spinner = items.querySelector(`[data-item-id="${id}"] .item-refresh-spinner`);
  if (spinner) spinner.hidden = !readerFetches.get(id)?.loading;
}
async function openReader(item, annotation = null) {
  invoke('mark_collection_read').catch(() => {});
  closeReaderOperations();
  if (!mayLeaveReaderEditor()) return;
  if (readerEditing) setReaderEditing(false);
  clearTimeout(positionTimer);
  saveReaderPosition();
  readerReady = false;
  restoringPosition = false;
  const version = ++readerVersion;
  currentItem = item;
  showReaderItemActions(item);
  closeAnnotationPopover();
  resolvedAnnotations = [];
  currentReaderData = null;
  editReaderButton.disabled = true;
  readingBlocks = [];
  readingEstimate.hidden = true;
  selectedAnchor = null;
  closeAnnotationMenu();
  if (window.CSS?.highlights) CSS.highlights.delete('reader-annotations');
  readerPlaceholder.hidden = true;
  readerContent.hidden = false;
  document.body.classList.add('reading-active');
  document.querySelectorAll('.item').forEach((row) => row.classList.toggle('selected', row.dataset.itemId === String(item.id)));
  readerTitle.textContent = item.title;
  readerTitle.hidden = false;
  document.querySelector('#reader-context').hidden = true;
  const host = document.querySelector('#reader-host');
  try { host.textContent = item.url ? new URL(item.url).hostname : ''; } catch { host.textContent = ''; }
  document.querySelector('#reader-date').textContent = item.created_at ? noteTime(item.created_at) : '';
  readerUrl.textContent = isLinkOnly(item) ? item.url : '在原站打开 ↗';
  document.querySelector('#reader-url-container').hidden = !item.url;
  if (item.url) readerUrl.href = item.url;
  else readerUrl.removeAttribute('href');
  showReaderKind(item);
  document.querySelector('#video-cover').hidden = true;
  document.querySelector('#reader-empty p').textContent = !item.url ? '暂无正文，可通过“编辑收藏”填写文章内容。' : '暂无保存的正文，请通过标题下的链接访问原网页。';
  retryReaderContent.hidden = !item.url;
  readerBody.textContent = '正在读取正文……';
  readerEmpty.hidden = true;
  setReaderStatus('');
  showReaderFetchStatus(item);
  document.querySelector('#notes').replaceChildren();
  document.querySelector('#note-message').textContent = '';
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
async function showReaderContent(result, item, version, annotation = null) {
  closeAnnotationPopover();
  resolvedAnnotations = [];
  currentReaderData = result;
  editReaderButton.disabled = true;
  readerReady = false;
  restoringPosition = false;
  readingBlocks = [];
  readingEstimate.hidden = true;
  readerBody.replaceChildren();
  item.content_type = result.content_type;
  item.summary = result.summary;
  showReaderKind(item);
  setReaderStatus(isLinkOnly(item) ? '' : result.source_note || '', 'warning', true);
  showReaderFetchStatus(item);
  if (isLinkOnly(item)) {
    readerEmpty.hidden = true;
    const cover = document.querySelector('#video-cover');
    const coverImage = document.querySelector('#video-cover-image');
    const fallback = document.querySelector('#video-cover-fallback');
    cover.hidden = item.content_type !== 'video'; coverImage.hidden = true; fallback.hidden = false; coverImage.removeAttribute('src');
    if (!cover.hidden && result.images?.length) {
      try {
        const data = await invoke('load_reader_image', { id: item.id, hash: result.images[0].hash });
        if (version !== readerVersion) return;
        coverImage.src = data; coverImage.hidden = false; fallback.hidden = true;
      } catch { /* 使用兜底封面 */ }
    }
    await refreshNotes(item.id);
    if (version === readerVersion && annotation) { setNotesOpen(true); jumpToAnnotation(annotation); }
    return;
  }
  readerEmpty.hidden = !!result.body.trim();
  if (!result.body.trim()) { editReaderButton.disabled = !!readerFetches.get(item.id)?.loading; await refreshNotes(item.id); if (version === readerVersion && annotation) { setNotesOpen(true); jumpToAnnotation(annotation); } return; }
  readerBody.classList.toggle('wechat-article', /^https?:\/\/mp\.weixin\.qq\.com\//i.test(result.url));
  const html = await invoke('render_markdown', { body: result.body, images: result.images || [], url: result.url });
  if (version !== readerVersion) return;
  // HTML 由 Rust 的 Markdown 渲染器和白名单清理器共同生成。
  renderReaderImages(html, item.id, version);
  const firstHeading = readerBody.firstElementChild;
  readerTitle.hidden = repeatsReaderTitle(item.title, firstHeading?.textContent || '', firstHeading?.tagName);
  readingBlocks = [...readerBody.children].map((element) => measureReadingText(element.textContent || ''));
  scheduleReadingEstimate();
  refreshNotes(item.id).catch((error) => { document.querySelector('#note-message').textContent = String(error); });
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
      if (annotation) { setNotesOpen(true); jumpToAnnotation(annotation); }
    });
  });
}
async function retrieveReaderContent(force) {
  if (!currentItem || readerEditing) return;
  const item = currentItem;
  if (readerFetches.get(item.id)?.loading) return;
  const linkOnly = isLinkOnly(item);
  if (force && !window.confirm(linkOnly ? '重新读取网页并更新简介。继续吗？' : '重新获取会重新判断网页类型，并更新正文和简介。继续吗？')) return;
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
      setNotesOpen(true);
      document.querySelector(`[data-note-id="${notes[0].id}"]`)?.scrollIntoView({ block: 'nearest' });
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
  readerVersion++;
  readerReady = false;
  restoringPosition = false;
  currentItem = null;
  document.querySelector('#reader-context').hidden = true;
  closeAnnotationPopover();
  resolvedAnnotations = [];
  currentReaderData = null;
  readingBlocks = [];
  readingEstimate.hidden = true;
  readerContent.hidden = true;
  readerPlaceholder.hidden = false;
  document.body.classList.remove('reading-active');
  document.querySelectorAll('.item.selected').forEach((row) => row.classList.remove('selected'));
}
document.querySelector('#back').addEventListener('click', closeReader);
document.querySelector('#show-library').addEventListener('click', () => {
  if (!readerContent.hidden) closeReader();
});
async function refreshNotes(itemId) {
  const notes = await invoke('list_reader_notes', { itemId });
  if (!currentItem || currentItem.id !== itemId || readerContent.hidden) return;
  const container = document.querySelector('#notes');
  document.querySelector('#notes-count').textContent = String(notes.length);
  toggleNotes.setAttribute('aria-label', `笔记，${notes.length} 条`);
  document.querySelector('#sidebar-notes-count').textContent = String(notes.length);
  container.replaceChildren();
  if (!notes.length) { const empty = document.createElement('p'); empty.className = 'notes-empty'; empty.textContent = '还没有笔记。选中正文添加批注，或在下方写下想法。'; container.append(empty); }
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
  let annotationNumber = 0;
  for (const note of notes) {
    const row = document.createElement('div'); row.className = 'note'; row.dataset.noteId = note.id;
    if (!note.anchor_text) { const label = document.createElement('strong'); label.textContent = '笔记'; row.append(label); }
    if (note.anchor_text) {
      const number = document.createElement('strong'); number.className = 'annotation-number'; number.textContent = String(++annotationNumber); row.append(number);
      if (resolvedAnnotations.some((entry) => entry.note.id === note.id)) {
        const marker = document.createElement('button'); marker.type = 'button'; marker.className = 'annotation-marker'; marker.dataset.noteId = note.id; marker.textContent = String(annotationNumber); marker.setAttribute('aria-label', `查看笔记 ${annotationNumber}`);
        marker.addEventListener('click', () => { setNotesOpen(true); if (!readerNotesSection.hidden) row.scrollIntoView({ block: 'nearest' }); });
        page.append(marker);
      }
      const quote = document.createElement('button'); quote.type = 'button'; quote.className = 'note-quote'; quote.textContent = note.anchor_text;
      quote.title = '定位原文'; quote.addEventListener('click', () => jumpToAnnotation(note)); row.append(quote);
    }
    if (note.body) { const text = document.createElement('p'); text.textContent = note.body; row.append(text); }
    const date = document.createElement('small'); date.textContent = note.updated_at ? `${noteTime(note.created_at)} · 修改于 ${noteTime(note.updated_at)}` : noteTime(note.created_at);
    const edit = document.createElement('button'); edit.type = 'button'; edit.className = 'text-button'; edit.textContent = '编辑'; edit.addEventListener('click', () => openAnnotationEditor(note));
    const remove = document.createElement('button'); remove.type = 'button'; remove.className = 'text-button'; remove.textContent = '删除笔记';
    remove.addEventListener('click', async () => {
      if (!window.confirm('删除这条笔记？')) return;
      try { await invoke('delete_reader_note', { id: note.id, itemId }); await refreshNotes(itemId); await refresh(); }
      catch (error) { document.querySelector('#note-message').textContent = String(error); }
    });
    row.append(date, edit, remove); container.append(row);
  }
  requestAnimationFrame(layoutAnnotationMarkers);
}
document.querySelector('#note-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const itemId = currentItem.id;
  const input = document.querySelector('#note-input');
  try {
    await invoke('add_reader_note', { itemId, body: input.value });
    input.value = '';
    document.querySelector('#note-message').textContent = '笔记已保存。';
    await refreshNotes(itemId);
    await refresh();
  } catch (error) { document.querySelector('#note-message').textContent = String(error); }
});
readerUrl.addEventListener('click', async (event) => {
  event.preventDefault();
  try { await invoke('open_original', { url: currentItem.url }); }
  catch (error) { setReaderStatus(error); }
});
openReaderLink.addEventListener('click', async () => {
  try { await invoke('open_original', { url: currentItem.url }); }
  catch (error) { setReaderStatus(error); }
});
document.querySelector('#reader-add-note').addEventListener('click', () => {
  setNotesOpen(true);
  if (!readerNotesSection.hidden) document.querySelector('#note-input').focus();
});
