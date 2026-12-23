/**
 * Recovery for code-split chunks that are gone from the server.
 *
 * A tab opened before a deploy still asks for the previous build's chunk
 * names, which now 404. React.lazy caches that rejected import, so neither a
 * re-render nor "Try Again" can load the page; only a full reload picks up
 * the new build. The reload happens at most once per guard window so a chunk
 * that is really missing shows the error instead of reloading forever.
 */

const RELOADED_AT_KEY = 'mockforge:chunk-reload-at';
export const CHUNK_RELOAD_GUARD_MS = 60_000;

const CHUNK_ERROR_PATTERNS = [
  /failed to fetch dynamically imported module/i,
  /error loading dynamically imported module/i,
  /importing a module script failed/i,
  /unable to preload css/i,
  /loading (css )?chunk [\w-]+ failed/i,
];

export function isChunkLoadError(error: unknown): boolean {
  if (!(error instanceof Error)) return false;
  if (error.name === 'ChunkLoadError') return true;
  return CHUNK_ERROR_PATTERNS.some((pattern) => pattern.test(error.message));
}

export interface ChunkReloadDeps {
  storage?: Pick<Storage, 'getItem' | 'setItem'>;
  now?: () => number;
  reload?: () => void;
}

// Set once a reload is under way, for the rest of this page's life.
let reloadPending = false;

/**
 * Whether this page is reloading to fetch the current build. Errors thrown
 * meanwhile are fallout of the missing chunk: after the preloadError handler
 * cancels Vite's rethrow, the import resolves to undefined and the lazy
 * wrapper throws a TypeError that names no chunk.
 */
export function isReloadPending(): boolean {
  return reloadPending;
}

/** Test hook: forget a reload that a mocked `reload` never performed. */
export function resetReloadPendingForTests(): void {
  reloadPending = false;
}

/**
 * Reload the page to fetch the current build, unless this tab already did so
 * within the guard window. Returns whether a reload was started.
 */
export function reloadForStaleChunk(deps: ChunkReloadDeps = {}): boolean {
  const now = (deps.now ?? Date.now)();
  const reload = deps.reload ?? (() => window.location.reload());
  try {
    const storage = deps.storage ?? window.sessionStorage;
    const last = Number(storage.getItem(RELOADED_AT_KEY));
    if (Number.isFinite(last) && last > 0 && now - last >= 0 && now - last < CHUNK_RELOAD_GUARD_MS) {
      return false;
    }
    storage.setItem(RELOADED_AT_KEY, String(now));
  } catch {
    // Without storage there is no loop guard, so do not reload on our own.
    return false;
  }
  reloadPending = true;
  reload();
  return true;
}

/** Reload once when Vite fails to preload a chunk of the running build. */
export function installChunkReloadHandler(
  target: Pick<Window, 'addEventListener'> = window,
  deps: ChunkReloadDeps = {},
): void {
  target.addEventListener('vite:preloadError', (event) => {
    // Stops Vite rethrowing the import error while the page reloads.
    if (reloadForStaleChunk(deps)) event.preventDefault();
  });
}
