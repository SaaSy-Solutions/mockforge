import type { AuthState, User } from '../types';

/** A browser with no session cookies is signed out, rather than a refresh failure. */
export function isMissingRefreshCookie(state: AuthState, error: unknown): boolean {
  return !state.token && !state.refreshToken && !state.isAuthenticated
    && error instanceof Error && error.message === 'Missing refresh token';
}

/** Prefer the server identity, preserving a hydrated profile only for the same subject. */
export function resolveRefreshedUser(serverUser: User | undefined, currentUser: User | null, tokenUser: User | null): User | null {
  return serverUser ?? (currentUser?.id === tokenUser?.id ? currentUser : tokenUser);
}

/** An auth request the server answered with an error status. */
export class AuthRequestError extends Error {
  readonly status: number;

  constructor(message: string, status: number) {
    super(message);
    this.name = 'AuthRequestError';
    this.status = status;
  }
}

const TRANSIENT_STATUSES = new Set([408, 429]);

export const SESSION_EXPIRED_MESSAGE = 'Your session expired. Please sign in again.';
export const SESSION_UNREACHABLE_MESSAGE =
  "We couldn't reach MockForge to restore your session. Please sign in again.";

/**
 * Whether a failed refresh means the session is over. The server rejecting the
 * refresh token ends it; a network failure, a 408, a 429 or a 5xx says nothing about the
 * session, so an active user must not be signed out for one.
 */
export function isRejectedRefresh(error: unknown): boolean {
  if (error instanceof AuthRequestError) {
    // A timeout or a rate limit says nothing about the session: back off.
    return error.status < 500 && !TRANSIENT_STATUSES.has(error.status);
  }
  return !(error instanceof TypeError);
}
