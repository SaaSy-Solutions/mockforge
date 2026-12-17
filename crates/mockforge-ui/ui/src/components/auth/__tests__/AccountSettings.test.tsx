import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { AccountSettings } from '../AccountSettings';
import { authApi, type UserProfile } from '@/services/authApi';
import { verifiedOwnerGateCopy } from '@/services/verifiedOwnerGate';

const session = vi.hoisted(() => ({
  user: { id: 'user-1', username: 'dana', email: 'dana@example.com', role: 'user' },
}));

vi.mock('../../../stores/useAuthStore', () => ({
  useAuthStore: Object.assign(() => session, { getState: () => session }),
}));
vi.mock('@/services/authApi', () => ({
  // isCloud off keeps the email change section (#1904) out of these banner tests.
  authApi: { getMe: vi.fn(), updateNotifications: vi.fn(), isCloud: () => false },
}));
vi.mock('@/services/tokenStorage', () => ({ getAuthToken: () => 'synthetic-test-token' }));

/** What GET /api/v1/users/me answers. */
function profile(overrides: Partial<UserProfile> = {}): UserProfile {
  return {
    user_id: 'user-1',
    username: 'dana',
    email: 'dana@example.com',
    is_verified: false,
    is_admin: false,
    two_factor_enabled: false,
    email_notifications: true,
    security_alerts: true,
    preferences: {},
    created_at: '2026-12-01T00:00:00Z',
    updated_at: '2026-12-01T00:00:00Z',
    ...overrides,
  };
}

function openSettings() {
  return render(<AccountSettings open onOpenChange={() => {}} />);
}

/** The banner's explanation, which sits right under its heading. */
async function notice() {
  const heading = await screen.findByText('Confirm your email address');
  return heading.parentElement!.nextElementSibling!;
}

describe('Account Settings email verification banner', () => {
  beforeEach(() => {
    vi.mocked(authApi.getMe).mockReset();
  });

  // Before #1900 this said "Every feature works without it", which is false
  // for the owner of a Free organization.
  it('says what stays off until the email is verified, from the one account of the rule', async () => {
    vi.mocked(authApi.getMe).mockResolvedValue(profile());

    openSettings();

    const explanation = await notice();
    expect(explanation).toHaveTextContent(verifiedOwnerGateCopy.accountNotice);
    expect(explanation).toHaveTextContent("We'll send the link to dana@example.com.");
    expect(screen.getByRole('button', { name: 'Resend verification email' })).toBeEnabled();
  });

  // The heading asks this reader to confirm their own address, which is right
  // in Account Settings. The explanation of the gate is about the owner.
  it('does not tell a reader who may not own an organization to verify "your email"', async () => {
    vi.mocked(authApi.getMe).mockResolvedValue(profile());

    openSettings();

    const explanation = await notice();
    expect(explanation).not.toHaveTextContent(/\byour email\b/);
    expect(explanation).toHaveTextContent('That includes every organization you own');
    expect(explanation).toHaveTextContent("it is the owner's email that matters, not yours");
    expect(explanation).toHaveTextContent(/upgrad(e|ing)/i);
  });

  it('is not shown once the email is verified', async () => {
    // 2FA state is only known once the profile has loaded, so it is the sign
    // that the answer above is final rather than early.
    vi.mocked(authApi.getMe).mockResolvedValue(profile({ is_verified: true, two_factor_enabled: true }));

    openSettings();
    await screen.findByText('2FA is enabled');

    expect(screen.queryByText('Confirm your email address')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Resend verification email' })).not.toBeInTheDocument();
  });
});
