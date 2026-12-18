import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { User } from '../../types';
import { authApi } from '../authApi';
import { saveUserProfile } from '../userProfile';

vi.mock('../../utils/cloudMode', () => ({ isCloudMode: () => true }));
vi.mock('../authApi', () => ({
  authApi: { isCloud: vi.fn(() => true), updateProfile: vi.fn() },
}));

const current: User = {
  id: 'fixture',
  username: 'Fixture',
  email: 'owner@example.com',
  role: 'user',
  is_verified: true,
};

describe('saving the profile', () => {
  beforeEach(() => vi.clearAllMocks());

  it('sends the username and never an email address', async () => {
    vi.mocked(authApi.updateProfile).mockResolvedValue({
      user_id: 'fixture',
      username: 'Renamed',
      email: 'owner@example.com',
      is_verified: true,
      is_admin: false,
      two_factor_enabled: false,
      email_notifications: true,
      security_alerts: true,
      preferences: {},
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    });

    // Even if the client-side address drifted, it is not written: the
    // registry only moves the address through its confirmed change flow.
    const saved = await saveUserProfile(current, { ...current, username: 'Renamed', email: 'moved@example.com' });

    expect(authApi.updateProfile).toHaveBeenCalledTimes(1);
    expect(authApi.updateProfile).toHaveBeenCalledWith({ username: 'Renamed' });
    expect(Object.keys(vi.mocked(authApi.updateProfile).mock.calls[0][0])).toEqual(['username']);
    expect(saved).toMatchObject({ username: 'Renamed', email: 'owner@example.com' });
  });

  it('sends nothing when only the address differs', async () => {
    const saved = await saveUserProfile(current, { ...current, email: 'moved@example.com' });

    expect(authApi.updateProfile).not.toHaveBeenCalled();
    // The typed address is kept client-side only where there is no account.
    expect(saved.email).toBe('moved@example.com');
  });

  it('sends nothing when nothing changed', async () => {
    await saveUserProfile(current, current);

    expect(authApi.updateProfile).not.toHaveBeenCalled();
  });

  it('keeps local mode client-side', async () => {
    vi.mocked(authApi.isCloud).mockReturnValue(false);

    const saved = await saveUserProfile(current, { ...current, username: 'Renamed', email: 'local@example.com' });

    expect(authApi.updateProfile).not.toHaveBeenCalled();
    expect(saved).toMatchObject({ username: 'Renamed', email: 'local@example.com' });
  });
});
