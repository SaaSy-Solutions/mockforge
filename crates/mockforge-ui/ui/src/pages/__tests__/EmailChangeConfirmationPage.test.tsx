import { fireEvent, render, screen } from '@testing-library/react';
import { MemoryRouter, useLocation } from 'react-router-dom';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { EmailChangeConfirmationPage } from '../EmailChangeConfirmationPage';
import type { User } from '../../types';
import { authApi } from '../../services/authApi';
import { hydrateUserFromServer } from '../../services/authUser';

/** The slice of the auth store this page touches: it is public, so it only reads the signed-in user, if any. */
const authState = vi.hoisted(() => ({
  user: null as { id: string; username: string; email: string; role: 'user' } | null,
  setState: vi.fn(),
}));

vi.mock('../../services/authApi', () => ({ authApi: { confirmEmailChange: vi.fn() } }));
vi.mock('../../services/authUser', () => ({ hydrateUserFromServer: vi.fn(async (base: User) => base) }));
vi.mock('../../stores/useAuthStore', () => ({
  useAuthStore: Object.assign(() => authState, {
    getState: () => authState,
    setState: authState.setState,
  }),
}));

const NEW = 'new-address@example.com';

function Where() {
  const location = useLocation();
  return <div data-testid="where">{location.pathname + location.search}</div>;
}

function show(url: string) {
  return render(
    <MemoryRouter initialEntries={[url]}>
      <EmailChangeConfirmationPage />
      <Where />
    </MemoryRouter>,
  );
}

describe('confirming an email change', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    authState.user = null;
  });

  it('confirms nothing until asked, then reports the new address', async () => {
    vi.mocked(authApi.confirmEmailChange).mockResolvedValue({ success: true, message: 'done', email: NEW });

    show('/confirm-email-change?token=fixture-token');

    // Mail scanners and preview panes fetch links: opening the page must
    // not complete the change by itself.
    expect(await screen.findByRole('button', { name: 'Confirm email change' })).toBeEnabled();
    expect(authApi.confirmEmailChange).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole('button', { name: 'Confirm email change' }));

    expect(await screen.findByRole('status')).toHaveTextContent('Your email address is changed');
    expect(authApi.confirmEmailChange).toHaveBeenCalledTimes(1);
    expect(authApi.confirmEmailChange).toHaveBeenCalledWith('fixture-token');
    expect(screen.getByRole('link', { name: 'Continue' })).toHaveAttribute('href', '/dashboard');
    // The used link leaves the address bar, without adding a history entry.
    expect(screen.getByTestId('where')).toHaveTextContent('/confirm-email-change');
  });

  it('refuses an incomplete link', () => {
    show('/confirm-email-change');

    expect(screen.getByRole('alert')).toHaveTextContent('incomplete');
    expect(screen.queryByRole('button', { name: 'Confirm email change' })).not.toBeInTheDocument();
    expect(authApi.confirmEmailChange).not.toHaveBeenCalled();
  });

  it('keeps the failure and its reason on screen for a used or expired link', async () => {
    vi.mocked(authApi.confirmEmailChange).mockRejectedValue(
      new Error('Invalid request: Invalid or expired confirmation link'),
    );

    show('/confirm-email-change?token=used-once');

    fireEvent.click(screen.getByRole('button', { name: 'Confirm email change' }));

    expect(await screen.findByRole('alert')).toHaveTextContent('Invalid or expired confirmation link');
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
    expect(authState.setState).not.toHaveBeenCalled();
  });

  it('re-reads the account on the device that asked, so it shows the new address', async () => {
    vi.mocked(authApi.confirmEmailChange).mockResolvedValue({ success: true, message: 'done', email: NEW });
    const signedIn = { id: 'fixture', username: 'Fixture', email: 'owner@example.com', role: 'user' as const };
    const moved = { ...signedIn, email: NEW };
    authState.user = signedIn;
    vi.mocked(hydrateUserFromServer).mockResolvedValue(moved);

    show('/confirm-email-change?token=fixture-token');
    fireEvent.click(await screen.findByRole('button', { name: 'Confirm email change' }));

    await vi.waitFor(() => expect(authState.setState).toHaveBeenCalledWith({ user: moved }));
    expect(hydrateUserFromServer).toHaveBeenCalledWith(signedIn);
  });
});
