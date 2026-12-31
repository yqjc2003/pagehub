// Only the local restore safety copy needs this device's reading positions.
export function snapshotPreferences(storage, { includePositions = false } = {}) {
  const snapshot = {};
  for (let i = 0; i < storage.length; i++) {
    const key = storage.key(i);
    if (key == null || key === 'ai-diagnostics-enabled' || key.startsWith('sync-success-')) continue;
    if (!includePositions && key.startsWith('reader-position:')) continue;
    snapshot[key] = storage.getItem(key);
  }
  return snapshot;
}
