import { logger } from '@/utils/logger';
import { create } from 'zustand';
import { persist } from 'zustand/middleware';
import type { User, AuthState, AuthActions } from '../types';
import { authApi } from '../services/authApi';
import { saveUserProfile } from '../services/userProfile';
import { hydrateUserFromServer, readCookieUser } from '../services/authUser';
import {
  isMissingRefreshCookie, isRejectedRefresh, resolveRefreshedUser,
  SESSION_EXPIRED_MESSAGE, SESSION_UNREACHABLE_MESSAGE,
} from '../services/authSession';
import { parseToken, setAuthToken, clearAuthToken } from '../services/tokenStorage';

interface AuthStore extends AuthState, AuthActions {
  /**
   * Why the session ended without the user signing out, shown on the sign-in
   * form. Null after an explicit sign-out or a new sign-in.
   */
  sessionEndedReason: string | null;
  checkAuth: () => Promise<void>;
  checkTokenExpiry: () => boolean;
  startTokenRefresh: () => void;
  stopTokenRefresh: () => void;
}

// Token refresh interval management
let authGeneration = 0;
let pendingRefresh: { generation: number; promise: Promise<void> } | null = null;

let tokenRefreshInterval: ReturnType<typeof setInterval> | null = null;

/** Name of the Web Lock that makes refreshes single-flight across tabs. */
export const REFRESH_LOCK_NAME = 'mockforge-auth-refresh';

/** How long a tab waits for another tab's refresh before refreshing anyway. */
export const REFRESH_LOCK_WAIT_MS = 12_000;

/**
 * Run a refresh while holding a browser-wide lock, so this origin's tabs never
 * present the same refresh cookie at the same time. Browsers without the Web
 * Locks API run it directly. If the lock is not granted within
 * REFRESH_LOCK_WAIT_MS (a hung tab, a stuck lock), the refresh runs once
 * without it: a session must never end because another tab stalled.
 */
async function withCrossTabRefreshLock<T>(refresh: () => Promise<T>): Promise<T> {
  const locks = typeof navigator !== 'undefined' ? navigator.locks : undefined;
  if (!locks?.request) return refresh();
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), REFRESH_LOCK_WAIT_MS);
  let started = false;
  try {
    return await (locks.request(REFRESH_LOCK_NAME, { mode: 'exclusive', signal: controller.signal }, () => {
      started = true;
      clearTimeout(timer);
      return refresh();
    }) as Promise<T>);
  } catch (error) {
    // Only a wait that was given up gets the fallback; a refresh that ran
    // and failed reports its own error.
    if (started || !controller.signal.aborted) throw error;
    logger.warn('Timed out waiting for another tab to refresh; refreshing directly');
    return refresh();
  } finally {
    clearTimeout(timer);
  }
}

export const useAuthStore = create<AuthStore>()(
  persist(
    (set, get) => ({
      user: null,
      token: null,
      refreshToken: null,
      isAuthenticated: false,
      isLoading: false,
      sessionEndedReason: null,

      login: async (username: string, password: string) => {
        const generation = ++authGeneration;
        set({ isLoading: true });

        try {
          // Call real authentication API
          const response = await authApi.login(username, password);

          if (generation !== authGeneration) return;

          // Persist tokens immediately so the hydrate call carries Authorization.
          set({
            user: response.user,
            token: response.token,
            refreshToken: response.refresh_token,
            isAuthenticated: true,
            isLoading: false,
            sessionEndedReason: null,
          });

          // Cloud login response and JWT lack role/is_verified/email; hydrate
          // them from /users/me so admins resolve to role='admin'.
          const hydrated = await hydrateUserFromServer(response.user);
          if (generation !== authGeneration) return;
          set({ user: hydrated });
          // Start automatic token refresh
          get().startTokenRefresh();
        } catch (error) {
          if (generation !== authGeneration) return;
          set({ isLoading: false });
          const errorMessage = error instanceof Error ? error.message : 'Login failed';
          logger.error('Login failed', errorMessage);
          throw new Error(errorMessage);
        }
      },

      logout: async () => {
        ++authGeneration;
        get().stopTokenRefresh();
        // Clear immediately; a delayed logout response must not clear a new login.
        set({ user: null, token: null, refreshToken: null,
          isAuthenticated: false, isLoading: false, sessionEndedReason: null });
        await authApi.logout();
      },

      refreshTokenAction: async () => {
        const generation = authGeneration;
        if (pendingRefresh?.generation === generation) return pendingRefresh.promise;
        const { refreshToken } = get();
        if (!refreshToken && !authApi.isCloud()) throw new Error('No refresh token available');

        const promise = (async () => {
          try {
            // Cloud refreshes with the HttpOnly refresh cookie only. The cookie
            // jar always holds the newest token, while this tab's copy goes
            // stale as soon as another tab rotates it, and presenting a stale
            // token signed every tab out.
            // One refresh at a time across this browser's tabs: concurrent
            // tabs presenting the same cookie would look like token reuse to
            // the server and end the session everywhere.
            const response = await withCrossTabRefreshLock(() => authApi.refreshToken(
              authApi.isCloud() ? undefined : refreshToken ?? undefined));
            if (generation !== authGeneration) return;
            const parsedUser = parseToken(response.token).user;
            const currentUser = get().user;
            const user = resolveRefreshedUser(response.user, currentUser, parsedUser);
            if (!user) throw new Error('Invalid refreshed session');
            set({ token: response.token, refreshToken: response.refresh_token,
              user, isAuthenticated: true, isLoading: false });
            const hydrated = await hydrateUserFromServer(user);
            if (generation !== authGeneration) return;
            set({ user: hydrated });
            get().startTokenRefresh();
          } catch (error) {
            if (generation !== authGeneration) return;
            const current = get();
            if (isMissingRefreshCookie(current, error)) {
              // A fresh browser has no refresh cookie. This is a normal signed-out
              // state, and must not emit an error or send a server logout request.
              // A remembered user means the cookie lapsed: say so.
              get().stopTokenRefresh();
              set({ user: null, isAuthenticated: false, isLoading: false,
                sessionEndedReason: current.user ? SESSION_EXPIRED_MESSAGE : null });
              return;
            }
            const rejected = isRejectedRefresh(error);
            if (!rejected && current.token && parseToken(current.token).user) {
              // The server could not be reached, but the access token is still
              // good: keep the user signed in and try again later.
              logger.warn('Token refresh failed; keeping the current session', error);
              throw error;
            }
            const hadSession = current.isAuthenticated || !!current.user;
            if (!rejected) {
              // The server could not be reached (network, 408, 429 or 5xx)
              // and there is no usable access token, e.g. on a reload. Sign out
              // here only: a server logout would revoke a cookie that is still
              // valid, so the next reload can restore the session.
              logger.warn('Token refresh failed; the session could not be restored', error);
              get().stopTokenRefresh();
              set({ user: null, token: null, refreshToken: null, isAuthenticated: false,
                isLoading: false, sessionEndedReason: hadSession ? SESSION_UNREACHABLE_MESSAGE : null });
              throw error;
            }
            logger.error('Token refresh failed', error);
            const ending = get().logout();
            if (hadSession) set({ sessionEndedReason: SESSION_EXPIRED_MESSAGE });
            await ending;
            throw error;
          }
        })();
        pendingRefresh = { generation, promise };
        try {
          await promise;
        } finally {
          if (pendingRefresh?.promise === promise) pendingRefresh = null;
        }
      },

      checkTokenExpiry: () => {
        // parseToken already rejects missing, malformed, and expired JWTs.
        const { expiresAt } = parseToken(get().token ?? '');
        return Number(expiresAt) - Date.now() > 5 * 60 * 1000;
      },

      checkAuth: async () => {
        const generation = authGeneration;
        const { token, refreshToken, user: existingUser } = get();
        if (!token && authApi.isCloud()) {
          const cookieUser = await readCookieUser(existingUser);
          if (generation !== authGeneration) return;
          if (cookieUser) {
            set({ user: cookieUser, isAuthenticated: true, isLoading: true });
          }
          // Cookie authentication and legacy bearer consumers both need restoration
          // to finish before protected pages mount. Refresh once in either case.
          try {
            await get().refreshTokenAction();
          } catch {
            // refreshTokenAction clears the rejected session.
          }
          return;
        }

        if (!token) {
          set({ isAuthenticated: false, isLoading: false });
          return;
        }
        set({ isLoading: true });

        try {
          // Parse token to check validity
          const { user: parsedUser, expiresAt } = parseToken(token);

          if (parsedUser && expiresAt && expiresAt > Date.now()) {
            // Token is valid — keep existing user data if available (login response has
            // full user info; JWT may only have sub/id with no username/email)
            const user = existingUser && existingUser.username ? existingUser : parsedUser;
            set({
              user,
              isAuthenticated: true,
              isLoading: false,
            });

            // Refresh role/is_verified from server in cloud mode — persisted
            // user state is stale across role changes (admin promotions, email
            // verification) since the JWT carries no role claim.
            const hydrated = await hydrateUserFromServer(user);
            if (generation !== authGeneration) return;
            set({ user: hydrated });
            // Start token refresh if not already started
            get().startTokenRefresh();
          } else if (refreshToken) {
            // Token expired, try to refresh
            try {
              await get().refreshTokenAction();
            } catch {
              // refreshTokenAction already clears the rejected session.
            }
          } else {
            // No refresh token, logout
            get().logout();
          }
        } catch (error) {
          logger.error('Auth check failed', error);
          get().logout();
        }
      },

      updateProfile: async (userData: User) => {
        set({ isLoading: true });

        try {
          const updatedUser = await saveUserProfile(get().user, userData);

          set({
            user: updatedUser,
            isLoading: false,
          });
        } catch (error) {
          set({ isLoading: false });
          const errorMessage = error instanceof Error ? error.message : 'Profile update failed';
          logger.error('Profile update failed', errorMessage);
          throw new Error(errorMessage);
        }
      },

      setAuthenticated: (user: User, token: string, refreshToken?: string) => {
        ++authGeneration;
        set({
          user,
          token,
          refreshToken: refreshToken || null,
          isAuthenticated: true,
          isLoading: false,
          sessionEndedReason: null,
        });
        // Start token refresh
        get().startTokenRefresh();
      },

      startTokenRefresh: () => {
        // Clear any existing interval
        if (tokenRefreshInterval) {
          clearInterval(tokenRefreshInterval);
        }

        // Start new interval
        tokenRefreshInterval = setInterval(async () => {
          const { token, refreshToken: refresh, isAuthenticated } = get();

          // Cloud refreshes from the HttpOnly cookie, so it needs no token copy.
          if (isAuthenticated && token && (refresh || authApi.isCloud())) {
            try {
              const { expiresAt } = parseToken(token);
              const timeUntilExpiry = expiresAt ? (expiresAt - Date.now()) / 1000 : 0;

              // Refresh if token expires in less than 5 minutes
              if (timeUntilExpiry < 300) {
                await get().refreshTokenAction();
              }
            } catch {
              // refreshTokenAction ends a rejected session itself and keeps
              // one it only failed to reach the server for.
            }
          }
        }, 60000); // Check every minute
      },

      stopTokenRefresh: () => {
        if (tokenRefreshInterval) {
          clearInterval(tokenRefreshInterval);
          tokenRefreshInterval = null;
        }
      },
    }),
    {
      name: 'mockforge-auth',
      version: 1,
      migrate: (persisted) => {
        const state = persisted as Partial<AuthState>;
        return authApi.isCloud() ? { user: state.user ?? null } : { token: state.token ?? null, refreshToken: state.refreshToken ?? null, user: state.user ?? null };
      },
      partialize: (state) => ({
        ...(authApi.isCloud() ? {} : { token: state.token, refreshToken: state.refreshToken }),
        user: state.user,
        // Do NOT persist isAuthenticated — derive it from token via checkAuth()
        // to prevent stale auth state from showing the dashboard before validation
      }),
    }
  )
);

// Sync token through the central storage module so non-store consumers see it.
useAuthStore.subscribe((state) => {
  if (state.token) {
    setAuthToken(state.token);
  } else {
    clearAuthToken();
  }
});
