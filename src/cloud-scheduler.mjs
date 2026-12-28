const minute = 60_000;

// An editor or OAuth flow owns the settings until it completes or is cancelled.
// Existing transfers may finish; neither automatic timer can start another one.
export function cloudSyncBlocked({ syncing, restoring, libraryEditing, locationEditing, locationOperations, authorizing }) {
  return Boolean(syncing || restoring || libraryEditing || locationEditing || locationOperations || authorizing);
}

// A periodic check never cuts short the quiet period after a write.
export function createCloudScheduler({ run, blocked, onPending }) {
  let enabled = false;
  let hourly;
  let timer;
  let pending = false;
  let minimized = false;
  let due = 0;

  function schedule(delay) {
    clearTimeout(timer);
    due = Date.now() + delay;
    timer = setTimeout(attempt, delay);
  }

  function attempt() {
    if (!enabled) return;
    if (blocked()) {
      schedule(5000);
      return;
    }
    clearTimeout(timer);
    timer = undefined;
    pending = false;
    run();
  }

  function cancel() {
    clearTimeout(timer);
    timer = undefined;
    pending = false;
  }

  return {
    configure(active) {
      if (enabled === active) return;
      enabled = active;
      cancel();
      clearInterval(hourly);
      if (active) hourly = setInterval(() => {
        if (timer === undefined) attempt();
      }, 60 * minute);
    },
    changed() {
      if (!enabled) return;
      pending = true;
      schedule(minimized ? 5000 : minute);
      onPending();
    },
    retry() {
      if (enabled && !pending) {
        pending = true;
        schedule(minimized ? 5000 : minute);
      }
    },
    minimize(value) {
      minimized = value;
      if (pending && value && due > Date.now() + 5000) schedule(5000);
    },
    cancel,
  };
}

// A failed or deferred replica has its own deadline. Edits and hourly
// primary checks keep their existing quiet period.
export function createReplicaScheduler({ run, blocked }) {
  let timer;
  function schedule(at) {
    clearTimeout(timer);
    if (at == null) return;
    timer = setTimeout(() => {
      if (blocked()) schedule(Date.now() + 5000);
      else run();
    }, Math.max(0, at - Date.now()));
  }
  return { schedule };
}
