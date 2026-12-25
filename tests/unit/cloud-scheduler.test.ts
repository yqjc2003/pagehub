import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createCloudScheduler } from '../../src/cloud-scheduler.mjs';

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
