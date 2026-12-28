// Authentication API service
// Handles login, logout, and token refresh with the backend
// Supports both local admin mode (/__mockforge/) and cloud registry mode (/api/v1/)

import type { User } from '../types';
import { apiErrorMessage } from '@/utils/errorHandling';
import { AuthRequestError } from './authSession';
import { isCloudMode } from '../utils/cloudMode';
import { getAuthToken } from './tokenStorage';

export interface LoginResponse {
  token: string;
  refresh_token: string;
  user: User;
  expires_in: number;
}

export interface RefreshTokenRequest {
  refresh_token: string;
}

// Local admin API wraps responses in {success, data, error, timestamp}
interface LocalApiResponse<T> {
  success: boolean;
  data: T;
  error: string | null;
  timestamp: string;
}

class AuthApiService {
  private cloud = isCloudMode();

  private authHeader(): Record<string, string> {
    const token = getAuthToken();
    return token ? { Authorization: `Bearer ${token}` } : {};
  }

  private async authedFetch<T>(path: string, options: RequestInit = {}): Promise<T> {
    const response = await fetch(path, { credentials: 'include', ...options,
    headers: {
      'Content-Type': 'application/json',
      ...this.authHeader(),
      ...options.headers,
    }, });
    if (!response.ok) {
      const body = await response.json().catch(() => ({ error: 'Unknown error' }));
      throw new Error(apiErrorMessage(response, body, `HTTP ${response.status}`));
    }
    if (response.status === 204) return undefined as unknown as T;
    return response.json();
  }

  private async fetchJson<T>(url: string, options?: RequestInit): Promise<T> {
    const response = await fetch(url, { credentials: 'include', ...options,
    headers: {
      'Content-Type': 'application/json',
      ...options?.headers,
    }, });

    if (!response.ok) {
      const errorData = await response.json().catch(() => ({ error: 'Unknown error' }));
      throw new AuthRequestError(
        apiErrorMessage(response, errorData, `HTTP error! status: ${response.status}`), response.status);
    }

    if (this.cloud) {
      // Cloud registry returns flat JSON
      return response.json();
    } else {
      // Local admin wraps in {success, data, error}
      const json: LocalApiResponse<T> = await response.json();
      if (!json.success) {
        throw new Error(json.error || 'Request failed');
      }
      return json.data;
    }
  }

  async login(usernameOrEmail: string, password: string): Promise<LoginResponse> {
    if (this.cloud) {
      // Cloud registry: POST /api/v1/auth/login with {email, password}
      const raw = await this.fetchJson<{
        access_token: string;
        refresh_token: string;
        access_token_expires_at: number;
        refresh_token_expires_at: number;
        user_id: string;
        username: string;
      }>('/api/v1/auth/login', {
        method: 'POST',
        body: JSON.stringify({ email: usernameOrEmail, password }),
      });

      // Normalize to LoginResponse format
      return {
        token: raw.access_token,
        refresh_token: raw.refresh_token,
        user: {
          id: raw.user_id,
          username: raw.username,
          email: usernameOrEmail,
          role: 'user',
        },
        expires_in: raw.access_token_expires_at - Math.floor(Date.now() / 1000),
      };
    } else {
      // Local admin: POST /__mockforge/auth/login with {username, password}
      return this.fetchJson<LoginResponse>('/__mockforge/auth/login', {
        method: 'POST',
        body: JSON.stringify({ username: usernameOrEmail, password }),
      });
    }
  }

  async register(username: string, email: string, password: string): Promise<LoginResponse> {
    const raw = await this.fetchJson<{
      access_token: string;
      refresh_token: string;
      access_token_expires_at: number;
      refresh_token_expires_at: number;
      user_id: string;
      username: string;
    }>('/api/v1/auth/register', {
      method: 'POST',
      body: JSON.stringify({ username, email, password }),
    });

    return {
      token: raw.access_token,
      refresh_token: raw.refresh_token,
      user: {
        id: raw.user_id,
        username: raw.username,
        email,
        role: 'user',
      },
      expires_in: raw.access_token_expires_at - Math.floor(Date.now() / 1000),
    };
  }

  async refreshToken(refreshToken?: string): Promise<Omit<LoginResponse, 'user'> & { user?: User }> {
    if (this.cloud) {
      const raw = await this.fetchJson<{
        access_token: string;
        refresh_token: string;
        access_token_expires_at: number;
        refresh_token_expires_at: number;
      }>('/api/v1/auth/token/refresh', {
        method: 'POST',
        body: JSON.stringify({ refresh_token: refreshToken }),
      });

      return {
        token: raw.access_token,
        refresh_token: raw.refresh_token,
        expires_in: raw.access_token_expires_at - Math.floor(Date.now() / 1000),
      };
    } else {
      return this.fetchJson<LoginResponse>('/__mockforge/auth/refresh', {
        method: 'POST',
        body: JSON.stringify({ refresh_token: refreshToken } as RefreshTokenRequest),
      });
    }
  }

  async logout(): Promise<void> {
    try {
      await this.fetchJson<{ message: string }>(
        this.cloud ? '/api/v1/auth/logout' : '/__mockforge/auth/logout',
        { method: 'POST' },
      );
    } catch (error) {
      console.warn('Logout request failed:', error);
    }
  }

  /**
   * Fetch the full profile of the currently-authenticated user.
   * Cloud-mode only — local admin mode doesn't persist user state.
   */
  async getMe(): Promise<UserProfile> {
    return this.authedFetch<UserProfile>('/api/v1/users/me');
  }

  /**
   * Update the signed-in user's username. The email address is deliberately
   * not part of this payload: the registry refuses to change it here, because
   * a session alone must not be able to move the address that receives
   * password resets. It changes through `requestEmailChange` instead.
   */
  async updateProfile(patch: UpdateProfilePayload): Promise<UserProfile> {
    return this.authedFetch<UserProfile>('/api/v1/users/me', {
      method: 'PATCH',
      body: JSON.stringify(patch),
    });
  }

  /**
   * Ask to change the signed-in user's email address. Nothing on the account
   * changes yet: a confirmation link is mailed to `newEmail`, and the address
   * only moves when that link is opened. `success` is false when the mail
   * could not be sent; the change is still pending, so `resendEmailChange`
   * is the way forward.
   */
  async requestEmailChange(newEmail: string, currentPassword: string): Promise<EmailChangeResponse> {
    return this.authedFetch<EmailChangeResponse>('/api/v1/auth/email/change', {
      method: 'POST',
      body: JSON.stringify({ new_email: newEmail, current_password: currentPassword }),
    });
  }

  /** The signed-in user's pending email change, or null when there is none. */
  async getEmailChange(): Promise<EmailChangeStatus> {
    return this.authedFetch<EmailChangeStatus>('/api/v1/auth/email/change');
  }

  /** Mail a fresh confirmation link for the pending change. */
  async resendEmailChange(): Promise<EmailChangeResponse> {
    return this.authedFetch<EmailChangeResponse>('/api/v1/auth/email/change/resend', {
      method: 'POST',
    });
  }

  /** Withdraw the pending change. The link that was mailed stops working. */
  async cancelEmailChange(): Promise<CancelEmailChangeResponse> {
    return this.authedFetch<CancelEmailChangeResponse>('/api/v1/auth/email/change', {
      method: 'DELETE',
    });
  }

  /**
   * Complete a change with the token from the confirmation link. Public: the
   * link is the credential, and it is opened from the new inbox where there
   * is no session.
   */
  async confirmEmailChange(token: string): Promise<ConfirmEmailChangeResponse> {
    return this.authedFetch<ConfirmEmailChangeResponse>('/api/v1/auth/email/change/confirm', {
      method: 'POST',
      body: JSON.stringify({ token }),
    });
  }

  async changePassword(
    currentPassword: string,
    newPassword: string,
  ): Promise<{ success: boolean; message: string }> {
    return this.authedFetch<{ success: boolean; message: string }>(
      '/api/v1/auth/change-password',
      {
        method: 'POST',
        body: JSON.stringify({
          current_password: currentPassword,
          new_password: newPassword,
        }),
      },
    );
  }

  async updateNotifications(
    patch: UpdateNotificationsPayload,
  ): Promise<NotificationsPrefs> {
    return this.authedFetch<NotificationsPrefs>(
      '/api/v1/users/me/notifications',
      {
        method: 'PATCH',
        body: JSON.stringify(patch),
      },
    );
  }

  async getPreferences(): Promise<Record<string, unknown>> {
    const res = await this.authedFetch<{ preferences: Record<string, unknown> }>(
      '/api/v1/users/me/preferences',
    );
    return res.preferences ?? {};
  }

  async updatePreferences(
    patch: Record<string, unknown>,
  ): Promise<Record<string, unknown>> {
    const res = await this.authedFetch<{ preferences: Record<string, unknown> }>(
      '/api/v1/users/me/preferences',
      {
        method: 'PATCH',
        body: JSON.stringify({ preferences: patch }),
      },
    );
    return res.preferences ?? {};
  }

  async setup2FA(): Promise<TwoFactorSetup> {
    return this.authedFetch<TwoFactorSetup>('/api/v1/auth/2fa/setup');
  }

  async verify2FASetup(
    secret: string,
    code: string,
    backupCodes: string[],
  ): Promise<{ success: boolean; message: string }> {
    return this.authedFetch<{ success: boolean; message: string }>(
      '/api/v1/auth/2fa/verify-setup',
      {
        method: 'POST',
        body: JSON.stringify({ secret, code, backup_codes: backupCodes }),
      },
    );
  }

  async disable2FA(password: string): Promise<{ success: boolean; message: string }> {
    return this.authedFetch<{ success: boolean; message: string }>(
      '/api/v1/auth/2fa/disable',
      {
        method: 'POST',
        body: JSON.stringify({ password }),
      },
    );
  }

  async get2FAStatus(): Promise<{ enabled: boolean; verified_at: string | null }> {
    return this.authedFetch<{ enabled: boolean; verified_at: string | null }>(
      '/api/v1/auth/2fa/status',
    );
  }

  /**
   * Send a fresh verification email to the signed-in user's address.
   * Cloud-mode only. The registry replies 200 with `success: false` when the
   * mail could not be sent, so read `success`, not just the HTTP status.
   */
  async resendVerificationEmail(): Promise<{ success: boolean; message: string }> {
    return this.authedFetch<{ success: boolean; message: string }>(
      '/api/v1/auth/verify-email/resend',
      { method: 'POST', body: JSON.stringify({}) },
    );
  }

  async requestPasswordReset(email: string): Promise<{ success: boolean; message: string }> {
    return this.fetchJson('/api/v1/auth/password/reset-request', {
      method: 'POST', body: JSON.stringify({ email }),
    });
  }

  async resetPassword(token: string, newPassword: string): Promise<{ success: boolean; message: string }> {
    return this.fetchJson('/api/v1/auth/password/reset', {
      method: 'POST', body: JSON.stringify({ token, new_password: newPassword }),
    });
  }

  isCloud(): boolean {
    return this.cloud;
  }
}

export interface UserProfile {
  user_id: string;
  username: string;
  email: string;
  is_verified: boolean;
  is_admin: boolean;
  two_factor_enabled: boolean;
  email_notifications: boolean;
  security_alerts: boolean;
  preferences: Record<string, unknown>;
  /**
   * First owned org. Cloud pages use this for org-scoped routes
   * without an explicit selector. Null for users with no orgs.
   */
  default_org_id?: string | null;
  created_at: string;
  updated_at: string;
}

/** Only the username can be saved through the profile. See `updateProfile`. */
export interface UpdateProfilePayload {
  username?: string;
}

/** A change that was asked for and not yet confirmed or withdrawn. */
export interface PendingEmailChange {
  new_email: string;
  /** ISO timestamp. The link mailed for the change stops working after it. */
  expires_at: string;
}

export interface EmailChangeResponse {
  /** Whether the confirmation mail went out. */
  success: boolean;
  message: string;
  pending: PendingEmailChange;
}

export interface EmailChangeStatus {
  /** Null when nothing is pending, including when a change expired. */
  pending: PendingEmailChange | null;
}

export interface ConfirmEmailChangeResponse {
  success: boolean;
  message: string;
  /** The account's address now. */
  email: string;
}

export interface CancelEmailChangeResponse {
  success: boolean;
  /** Whether there was a pending change to withdraw. */
  cancelled: boolean;
  message: string;
}

export interface UpdateNotificationsPayload {
  email_notifications?: boolean;
  security_alerts?: boolean;
}

export interface NotificationsPrefs {
  email_notifications: boolean;
  security_alerts: boolean;
}

export interface TwoFactorSetup {
  secret: string;
  qr_code_url: string;
  backup_codes: string[];
}

export const authApi = new AuthApiService();
