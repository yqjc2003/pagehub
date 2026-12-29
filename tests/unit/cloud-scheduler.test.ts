import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createCloudScheduler, createReplicaScheduler, cloudSyncBlocked } from '../../src/cloud-scheduler.mjs';

describe('desktop cloud sync scheduling', () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  function setup() {
    const run = vi.fn();
    const blocked = vi.fn(() => false);
    const scheduler = createCloudScheduler({ run, blocked, onPending: vi.fn() });
    scheduler.configure(true);
    return { run, blocked, scheduler };
  }

  it('coalesces changes even across the hourly check', () => {
    const { run, scheduler } = setup();
    vi.advanceTimersByTime(3_550_000);
    scheduler.changed();
    vi.advanceTimersByTime(40_000);
    scheduler.changed();
    vi.advanceTimersByTime(59_999);
    expect(run).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(run).toHaveBeenCalledTimes(1);
  });

  it('only accelerates pending writes on minimize', () => {
    const { run, scheduler } = setup();
    scheduler.minimize(true);
    vi.advanceTimersByTime(5000);
    expect(run).not.toHaveBeenCalled();
    scheduler.minimize(false);
    scheduler.changed();
    vi.advanceTimersByTime(10_000);
    scheduler.minimize(true);
    vi.advanceTimersByTime(4999);
    expect(run).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(run).toHaveBeenCalledTimes(1);
    vi.advanceTimersByTime(60_000);
    expect(run).toHaveBeenCalledTimes(1);
  });

  it('defers while editing, restoring or syncing and resumes once unblocked', () => {
    const { run, blocked, scheduler } = setup();
    blocked.mockReturnValue(true);
    scheduler.changed();
    vi.advanceTimersByTime(90_000);
    expect(run).not.toHaveBeenCalled();
    blocked.mockReturnValue(false);
    vi.advanceTimersByTime(5000);
    expect(run).toHaveBeenCalledTimes(1);
  });

  it('retries a concurrent edit without restarting an existing countdown', () => {
    const { run, scheduler } = setup();
    scheduler.changed();
    vi.advanceTimersByTime(50_000);
    scheduler.retry();
    vi.advanceTimersByTime(10_000);
    expect(run).toHaveBeenCalledTimes(1);
    scheduler.retry();
    vi.advanceTimersByTime(60_000);
    expect(run).toHaveBeenCalledTimes(2);
  });

  it('defers primary and replica timers while editing or authorizing, then resumes after cancellation/save', () => {
    const run = vi.fn(); const replica = vi.fn();
    const state = { syncing: false, restoring: false, libraryEditing: false, locationEditing: true, locationOperations: 0, authorizing: false };
    const blocked = () => cloudSyncBlocked(state);
    const primary = createCloudScheduler({ run, blocked, onPending: vi.fn() }); primary.configure(true);
    const copies = createReplicaScheduler({ run: replica, blocked });
    primary.changed(); copies.schedule(Date.now() + 5000);
    vi.advanceTimersByTime(60_000);
    expect(run).not.toHaveBeenCalled(); expect(replica).not.toHaveBeenCalled();
    state.authorizing = true; state.locationEditing = false;
    vi.advanceTimersByTime(20_000);
    expect(run).not.toHaveBeenCalled(); expect(replica).not.toHaveBeenCalled();
    state.locationOperations = 1; state.authorizing = false;
    vi.advanceTimersByTime(10_000);
    expect(run).not.toHaveBeenCalled(); expect(replica).not.toHaveBeenCalled();
    state.locationOperations = 0;
    vi.advanceTimersByTime(5000);
    expect(run).toHaveBeenCalledTimes(1); expect(replica).toHaveBeenCalledTimes(1);
  });

  it('retains hourly checks and stops all triggers when disabled', () => {
    const { run, scheduler } = setup();
    vi.advanceTimersByTime(3_600_000);
    expect(run).toHaveBeenCalledTimes(1);
    scheduler.changed();
    scheduler.configure(false);
    scheduler.changed();
    vi.advanceTimersByTime(7_200_000);
    expect(run).toHaveBeenCalledTimes(1);
  });
});

describe('replica schedule', () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });
  it('replaces the deadline and retries independently after editing', () => {
    const primary = vi.fn();
    const run = vi.fn();
    const blocked = vi.fn(() => true);
    const scheduler = createCloudScheduler({ run: primary, blocked, onPending: vi.fn() });
    scheduler.configure(true);
    const replicas = createReplicaScheduler({ run, blocked });
    replicas.schedule(Date.now() + 1000);
    replicas.schedule(Date.now() + 300_000);
    vi.advanceTimersByTime(300_000);
    expect(run).not.toHaveBeenCalled();
    blocked.mockReturnValue(false);
    vi.advanceTimersByTime(5000);
    expect(run).toHaveBeenCalledTimes(1);
    expect(primary).not.toHaveBeenCalled();
    replicas.schedule(Date.now() + 1000);
    replicas.schedule(null);
    vi.advanceTimersByTime(2000);
    expect(run).toHaveBeenCalledTimes(1);
  });
});
