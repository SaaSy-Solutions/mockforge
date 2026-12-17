import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AccountSettings } from '../../auth/AccountSettings';
import { authApi } from '../../../services/authApi';
import { usePreferencesStore } from '../../../stores/usePreferencesStore';
import { useToastStore } from '../../../stores/useToastStore';

vi.mock('../../../services/authApi', () => ({
  authApi: {
    isCloud: vi.fn(() => true),
    getMe: vi.fn(),
    getEmailChange: vi.fn(),
    requestEmailChange: vi.fn(),
    resendEmailChange: vi.fn(),
    cancelEmailChange: vi.fn(),
    changePassword: vi.fn(),
    updateNotifications: vi.fn(),
  },
}));
// One stable object, like the real store: the dialog refills its forms
// whenever `user` changes identity, so a fresh object per render never lets
// it settle.
const authStore = vi.hoisted(() => ({
  user: { id: 'fixture', username: 'Fixture', email: 'owner@example.com', role: 'user', is_verified: true },
}));
vi.mock('../../../stores/useAuthStore', () => ({ useAuthStore: () => authStore }));

const CURRENT = 'owner@example.com';
const NEW = 'new-address@example.com';
const PASSWORD = 'Fixture-password';

function profile() {
  return {
    user_id: 'fixture',
    username: 'Fixture',
    email: CURRENT,
    is_verified: true,
    is_admin: false,
    two_factor_enabled: false,
    email_notifications: true,
    security_alerts: true,
    preferences: {},
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  };
}

function pendingChange() {
  return { new_email: NEW, expires_at: '2026-01-01T01:00:00Z' };
}

/**
 * Opens Account Settings and waits until the registry's answer is on screen.
 * A pending change replaces the form, so each case waits for its own.
 */
async function show(pending: ReturnType<typeof pendingChange> | null = null) {
  vi.mocked(authApi.getMe).mockResolvedValue(profile());
  vi.mocked(authApi.getEmailChange).mockResolvedValue({ pending });
  render(<AccountSettings open onOpenChange={vi.fn()} />);
  const section = await screen.findByTestId('email-section');
  if (pending) {
    const block = await within(section).findByTestId('pending-email-change');
    await waitFor(() => expect(block).toHaveTextContent('The change completes when the link mailed to'));
  } else {
    await waitFor(() => expect(within(section).getByText(/Your sign-in email is/)).toHaveTextContent(CURRENT));
  }
  return section;
}

function toasts() {
  return useToastStore.getState().toasts;
}

function successToastsEnabled(enabled: boolean) {
  // Written straight to the store: the action that changes this preference
  // also schedules a save to the registry, which this fixture does not have.
  usePreferencesStore.setState((state) => ({
    preferences: {
      ...state.preferences,
      notifications: { ...state.preferences.notifications, notifyOnSuccess: enabled },
    },
  }));
}

function fill(section: HTMLElement, address: string, password: string) {
  fireEvent.change(within(section).getByLabelText('New email address'), { target: { value: address } });
  fireEvent.change(within(section).getByLabelText('Current password'), { target: { value: password } });
  fireEvent.click(within(section).getByRole('button', { name: 'Change email' }));
}

describe('Account Settings: email address', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useToastStore.getState().clearAllToasts();
    vi.mocked(authApi.isCloud).mockReturnValue(true);
  });

  afterEach(() => successToastsEnabled(false));

  it('shows the current address read-only and asks for a new one and the current password', async () => {
    const section = await show();

    expect(within(section).getByText(/Your sign-in email is/)).toHaveTextContent(CURRENT);
    expect(within(section).queryByDisplayValue(CURRENT)).not.toBeInTheDocument();
    expect(within(section).getByLabelText('New email address')).toHaveValue('');
    const password = within(section).getByLabelText('Current password');
    expect(password).toHaveAttribute('type', 'password');
    expect(password).toHaveAttribute('autocomplete', 'current-password');
    // The address is the account's recovery identifier: it is not optional,
    // and it is not edited in place.
    expect(section).not.toHaveTextContent('Optional');
    expect(within(section).getByRole('button', { name: 'Change email' })).toBeEnabled();
  });

  it('sends the new address with the password and says to check the new inbox', async () => {
    successToastsEnabled(true);
    vi.mocked(authApi.requestEmailChange).mockResolvedValue({
      success: true,
      message: 'sent',
      pending: pendingChange(),
    });
    const section = await show();

    fill(section, `  ${NEW}  `, PASSWORD);

    expect(await screen.findByText(/We sent a confirmation link to/)).toHaveTextContent(NEW);
    expect(authApi.requestEmailChange).toHaveBeenCalledTimes(1);
    expect(authApi.requestEmailChange).toHaveBeenCalledWith(NEW, PASSWORD);

    // The account has not moved yet: the change waits behind the link, and
    // the instruction to confirm is on screen exactly once.
    const pending = await screen.findByTestId('pending-email-change');
    expect(pending).toHaveTextContent(`Change pending: ${NEW}`);
    expect(screen.getByText(/Check your new inbox to confirm/)).toBeVisible();
    expect(pending).toHaveTextContent(`${CURRENT} stays your sign-in email`);
    expect(within(pending).getByRole('button', { name: 'Resend email' })).toBeEnabled();
    expect(within(pending).getByRole('button', { name: 'Cancel change' })).toBeEnabled();
    expect(document.getElementById('emailCurrentPassword')).not.toBeInTheDocument();

    // The request being accepted is announced as a success toast too.
    expect(toasts()).toHaveLength(1);
    expect(toasts()[0]).toMatchObject({ type: 'success', title: 'Confirmation email sent' });
    expect(toasts()[0].message).toContain('Check your new inbox to confirm');
    expect(toasts()[0].message).toContain(NEW);
  });

  it('leaves no typed password on the screen once the request is accepted', async () => {
    vi.mocked(authApi.requestEmailChange).mockResolvedValue({
      success: true,
      message: 'sent',
      pending: pendingChange(),
    });
    const section = await show();

    fill(section, NEW, PASSWORD);

    expect(await screen.findByTestId('pending-email-change')).toBeVisible();
    expect(document.body).not.toHaveTextContent(PASSWORD);
    expect(screen.queryByLabelText('Current password', { selector: '#emailCurrentPassword' })).not.toBeInTheDocument();
  });

  it('confirms in the section even when success toasts are switched off', async () => {
    // "Notify on Success" is off by default in this app, which drops success
    // toasts. The instruction must not depend on it.
    vi.mocked(authApi.requestEmailChange).mockResolvedValue({
      success: true,
      message: 'sent',
      pending: pendingChange(),
    });
    const section = await show();

    fill(section, NEW, PASSWORD);

    expect(await screen.findByText(/Check your new inbox to confirm/)).toBeVisible();
    expect(toasts()).toHaveLength(0);
  });

  it('keeps the form and shows the server answer when the password is wrong', async () => {
    vi.mocked(authApi.requestEmailChange).mockRejectedValue(
      new Error('Invalid request: Current password is incorrect.'),
    );
    const section = await show();

    fill(section, NEW, 'wrong');

    expect(await screen.findByText(/Current password is incorrect/)).toBeVisible();
    expect(screen.queryByText(/Check your new inbox to confirm/)).not.toBeInTheDocument();
    expect(screen.queryByTestId('pending-email-change')).not.toBeInTheDocument();
    expect(within(section).getByLabelText('New email address')).toBeEnabled();
    expect(toasts()).toHaveLength(0);
  });

  it('tells the user when the confirmation mail could not be sent', async () => {
    vi.mocked(authApi.requestEmailChange).mockResolvedValue({
      success: false,
      message: "We couldn't send the confirmation email right now. Please try again in a few minutes or contact support.",
      pending: pendingChange(),
    });
    const section = await show();

    fill(section, NEW, PASSWORD);

    // No "check your inbox" for a mail that never went out. The change is
    // pending, so it can be resent, and the section says that instead.
    expect(await screen.findByText(/couldn't send the confirmation email/)).toBeVisible();
    expect(screen.queryByText(/Check your new inbox to confirm/)).not.toBeInTheDocument();
    const pending = await screen.findByTestId('pending-email-change');
    expect(pending).toHaveTextContent(`The link could not be sent to ${NEW}`);
    expect(pending).toHaveTextContent('Use Resend email to try again');
    expect(pending).toHaveTextContent(`${CURRENT} stays your sign-in email`);
    expect(toasts()).toHaveLength(0);
  });

  it('asks the server for nothing when the address or the password is missing or wrong', async () => {
    const section = await show();
    const address = within(section).getByLabelText('New email address');
    const password = within(section).getByLabelText('Current password');
    const submit = within(section).getByRole('button', { name: 'Change email' });

    fireEvent.click(submit);
    expect(await within(section).findByText('Enter a valid email address')).toBeVisible();
    expect(within(section).getByText('Enter your current password')).toBeVisible();

    fireEvent.change(address, { target: { value: 'not-an-address' } });
    fireEvent.click(submit);
    expect(await within(section).findByText('Enter a valid email address')).toBeVisible();

    fireEvent.change(address, { target: { value: ' Owner@Example.com ' } });
    fireEvent.change(password, { target: { value: PASSWORD } });
    fireEvent.click(submit);
    expect(await within(section).findByText('This is already your email address')).toBeVisible();

    fireEvent.change(address, { target: { value: NEW } });
    fireEvent.change(password, { target: { value: '' } });
    fireEvent.click(submit);
    expect(await within(section).findByText('Enter your current password')).toBeVisible();

    expect(authApi.requestEmailChange).not.toHaveBeenCalled();
    expect(toasts()).toHaveLength(0);
  });

  it('shows a pending change with resend and cancel instead of the form', async () => {
    successToastsEnabled(true);
    vi.mocked(authApi.resendEmailChange).mockResolvedValue({
      success: true,
      message: 'resent',
      pending: pendingChange(),
    });
    vi.mocked(authApi.cancelEmailChange).mockResolvedValue({ success: true, cancelled: true, message: 'cancelled' });
    await show(pendingChange());

    // Read back from the registry, it is not known whether the link arrived.
    const pending = await screen.findByTestId('pending-email-change');
    expect(pending).toHaveTextContent(`Change pending: ${NEW}`);
    expect(pending).toHaveTextContent('The change completes when the link mailed to');
    expect(pending).toHaveTextContent('If nothing arrived, use Resend email');
    expect(screen.queryByText(/Check your new inbox to confirm/)).not.toBeInTheDocument();
    expect(screen.queryByLabelText('New email address')).not.toBeInTheDocument();

    fireEvent.click(within(pending).getByRole('button', { name: 'Resend email' }));
    expect(await screen.findByText(/We sent a confirmation link to/)).toHaveTextContent(NEW);
    expect(await screen.findByText(/Check your new inbox to confirm/)).toBeVisible();
    expect(authApi.resendEmailChange).toHaveBeenCalledTimes(1);
    expect(authApi.requestEmailChange).not.toHaveBeenCalled();
    expect(toasts()[0]).toMatchObject({ type: 'success', title: 'Confirmation email sent' });

    fireEvent.click(within(pending).getByRole('button', { name: 'Cancel change' }));
    expect(await screen.findByText(/was cancelled/)).toBeVisible();
    expect(authApi.cancelEmailChange).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId('pending-email-change')).not.toBeInTheDocument();
    expect(screen.getByLabelText('New email address')).toHaveValue('');
  });

  it('drops back to the form when a resend finds the change already withdrawn', async () => {
    vi.mocked(authApi.resendEmailChange).mockRejectedValue(
      new Error('Invalid request: That email address is now in use by another account.'),
    );
    await show(pendingChange());
    // The registry withdraws a change whose address was taken meanwhile.
    vi.mocked(authApi.getEmailChange).mockResolvedValue({ pending: null });

    fireEvent.click(within(await screen.findByTestId('pending-email-change')).getByRole('button', { name: 'Resend email' }));

    expect(await screen.findByText(/now in use by another account/)).toBeVisible();
    expect(await screen.findByLabelText('New email address')).toBeVisible();
    expect(screen.queryByTestId('pending-email-change')).not.toBeInTheDocument();
  });

  it('never offers the change where there is no account behind the profile', async () => {
    vi.mocked(authApi.getMe).mockResolvedValue(profile());
    vi.mocked(authApi.isCloud).mockReturnValue(false);
    render(<AccountSettings open onOpenChange={vi.fn()} />);

    expect(await screen.findByText('Change password')).toBeVisible();
    expect(screen.queryByTestId('email-section')).not.toBeInTheDocument();
    expect(screen.queryByLabelText('New email address')).not.toBeInTheDocument();
    expect(authApi.getEmailChange).not.toHaveBeenCalled();
  });
});
