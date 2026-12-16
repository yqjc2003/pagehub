export function isBackupProvider(value) {
  return value === 'manual' || value === 'baidu' || value === 'onedrive' || value === 'webdav';
}

export function initialBackupProvider(saved, connected) {
  return isBackupProvider(saved) ? saved : connected ? 'baidu' : 'manual';
}

export function canSyncBackup(provider, connected, running) {
  return isBackupProvider(provider) && provider !== 'manual' && connected && !running;
}
