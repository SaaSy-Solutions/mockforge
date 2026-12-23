import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  CHUNK_RELOAD_GUARD_MS,
  installChunkReloadHandler,
  isChunkLoadError,
  isReloadPending,
  reloadForStaleChunk,
  resetReloadPendingForTests,
} from '../chunkReload';

beforeEach(() => {
  resetReloadPendingForTests();
});

function memoryStorage() {
  const values = new Map<string, string>();
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => void values.set(key, value),
  };
}

describe('isChunkLoadError', () => {
  it.each([
    'Failed to fetch dynamically imported module: https://app.example/assets/FAQPage-abc123.js',
    'error loading dynamically imported module',
    'Importing a module script failed.',
    'Unable to preload CSS for /assets/SupportPage-x.css',
  ])('recognises %s', (message) => {
    expect(isChunkLoadError(new Error(message))).toBe(true);
  });

  it('ignores other errors and non-errors', () => {
    expect(isChunkLoadError(new Error('Cannot read properties of undefined'))).toBe(false);
    expect(isChunkLoadError('Failed to fetch dynamically imported module')).toBe(false);
    expect(isChunkLoadError(undefined)).toBe(false);
  });
});

describe('reloadForStaleChunk', () => {
  it('reloads once, then lets the error show while the guard holds', () => {
    const storage = memoryStorage();
    const reload = vi.fn();
    let now = 1_000_000;
    const deps = { storage, reload, now: () => now };

    expect(isReloadPending()).toBe(false);
    expect(reloadForStaleChunk(deps)).toBe(true);
    expect(reload).toHaveBeenCalledTimes(1);
    expect(isReloadPending()).toBe(true);

    // After the reload the chunk is still missing: no second reload.
    now += 5_000;
    expect(reloadForStaleChunk(deps)).toBe(false);
    expect(reload).toHaveBeenCalledTimes(1);

    // A later deploy in the same tab gets its own reload.
    now += CHUNK_RELOAD_GUARD_MS;
    expect(reloadForStaleChunk(deps)).toBe(true);
    expect(reload).toHaveBeenCalledTimes(2);
  });

  it('does not reload when storage for the guard is unavailable', () => {
    const reload = vi.fn();
    const storage = {
      getItem: () => {
        throw new Error('SecurityError');
      },
      setItem: () => undefined,
    };
    expect(reloadForStaleChunk({ storage, reload })).toBe(false);
    expect(reload).not.toHaveBeenCalled();
    expect(isReloadPending()).toBe(false);
  });

  it('treats a guard timestamp from the future or garbage as no guard', () => {
    const reload = vi.fn();
    const storage = memoryStorage();
    storage.setItem('mockforge:chunk-reload-at', 'not-a-number');
    expect(reloadForStaleChunk({ storage, reload, now: () => 10 })).toBe(true);
  });
});

describe('installChunkReloadHandler', () => {
  it('reloads on vite:preloadError and keeps Vite from rethrowing', () => {
    const target = new EventTarget();
    const reload = vi.fn();
    installChunkReloadHandler(target as unknown as Window, { storage: memoryStorage(), reload });

    const first = new Event('vite:preloadError', { cancelable: true });
    target.dispatchEvent(first);
    expect(reload).toHaveBeenCalledTimes(1);
    expect(first.defaultPrevented).toBe(true);

    // Inside the guard window the error is left to the error boundary.
    const second = new Event('vite:preloadError', { cancelable: true });
    target.dispatchEvent(second);
    expect(reload).toHaveBeenCalledTimes(1);
    expect(second.defaultPrevented).toBe(false);
  });
});
