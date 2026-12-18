import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ProfileSettings } from '../../auth/ProfileSettings';
import { authApi } from '../../../services/authApi';

// One stable object, like the real store: the form resets whenever `user`
// changes identity.
const authStore = vi.hoisted(() => ({
  user: { id: 'fixture', username: 'Fixture', email: 'owner@example.com', role: 'user', is_verified: true },
  updateProfile: vi.fn().mockResolvedValue(undefined),
}));
const updateProfile = authStore.updateProfile;
vi.mock('../../../stores/useAuthStore', () => ({ useAuthStore: () => authStore }));
vi.mock('../../../services/authApi', () => ({ authApi: { isCloud: vi.fn(() => true) } }));

const CURRENT = 'owner@example.com';

function show() {
  const onChangeEmail = vi.fn();
  const view = render(<ProfileSettings open onOpenChange={vi.fn()} onChangeEmail={onChangeEmail} />);
  return { ...view, onChangeEmail };
}

describe('Profile Settings', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(authApi.isCloud).mockReturnValue(true);
  });

  it('no longer edits the email address', async () => {
    // The address is where password resets go: a form that saved it on the
    // strength of a session let a stolen session take the account over.
    show();

    expect(await screen.findByLabelText('Username')).toHaveValue('Fixture');
    expect(screen.queryByLabelText('Email')).not.toBeInTheDocument();
    expect(screen.queryByLabelText(/email/i)).not.toBeInTheDocument();
    expect(screen.getByTestId('profile-email')).toHaveTextContent(CURRENT);
    expect(screen.queryByText(/Optional/)).not.toBeInTheDocument();
    expect(screen.getByText(/managed in Account Settings/i)).toBeVisible();
  });

  it('hands over to Account Settings instead of changing the address here', async () => {
    const { onChangeEmail } = show();

    fireEvent.click(await screen.findByRole('button', { name: 'Change email' }));

    expect(onChangeEmail).toHaveBeenCalledTimes(1);
    expect(updateProfile).not.toHaveBeenCalled();
  });

  it('saves the username and leaves the address alone', async () => {
    show();
    fireEvent.change(await screen.findByLabelText('Username'), { target: { value: '  Renamed  ' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save Changes' }));

    await waitFor(() => expect(updateProfile).toHaveBeenCalledTimes(1));
    const saved = updateProfile.mock.calls[0][0];
    expect(saved.username).toBe('Renamed');
    // What the registry reports, not something typed into this form.
    expect(saved.email).toBe(CURRENT);
  });

  it('still lets a local admin set a display address, labelled plainly', async () => {
    vi.mocked(authApi.isCloud).mockReturnValue(false);
    show();

    const email = await screen.findByLabelText('Email');
    expect(email).toHaveValue(CURRENT);
    expect(screen.queryByText(/Optional/)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Change email' })).not.toBeInTheDocument();
    expect(screen.getByText(/keeps it in this browser only/i)).toBeVisible();
  });
});
