import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { DeployVerificationNotice } from '../DeployVerificationNotice';
import { fetchDeployVerificationGate } from '@/services/deployVerificationGate';
import { authApi } from '@/services/authApi';
import { verifiedOwnerGateCopy } from '@/services/verifiedOwnerGate';

vi.mock('@/services/deployVerificationGate', () => ({ fetchDeployVerificationGate: vi.fn() }));
vi.mock('@/services/authApi', () => ({ authApi: { resendVerificationEmail: vi.fn() } }));

const check = vi.mocked(fetchDeployVerificationGate);
const resend = vi.mocked(authApi.resendVerificationEmail);

const BLOCKED = { status: 'blocked', email: 'dana@example.com' } as const;
const SENT = 'Verification email sent. Check your inbox (and spam folder), then come back here.';
const STILL_NOT_VERIFIED = 'Still not verified. Open the link in the email, then check again.';

const title = () => screen.getByText('Verify your email before deploying');
const resendButton = () => screen.getByRole('button', { name: 'Resend verification email' });
const recheckButton = () => screen.getByRole('button', { name: "I've verified my email" });
const region = () => screen.getByRole('status', { name: 'Deploy verification' });

/** Wait for the gate read to settle, so a hidden notice is a real answer. */
async function settled() {
  await waitFor(() => expect(region()).not.toHaveAttribute('aria-busy'));
}

async function shown() {
  render(<DeployVerificationNotice />);
  return screen.findByText('Verify your email before deploying');
}

describe('Deploy verification notice', () => {
  beforeEach(() => {
    check.mockReset();
    resend.mockReset();
    resend.mockResolvedValue({ success: true, message: 'Verification email sent. Please check your inbox.' });
  });

  // The registry's rule is `require_verified_free_owner`; the words come from
  // `verifiedOwnerGate`, the one account of it that every screen shares.
  it('warns before deploying when the owner email is unverified on the Free plan', async () => {
    check.mockResolvedValue(BLOCKED);

    await shown();

    expect(title()).toHaveTextContent(verifiedOwnerGateCopy.ownerTitle);
    const explanation = screen.getByText(/This organization is on the Free plan/);
    expect(explanation).toHaveTextContent(verifiedOwnerGateCopy.ownerNotice);
    expect(screen.getByText('dana@example.com')).toBeVisible();
    expect(resendButton()).toBeEnabled();
    expect(recheckButton()).toBeEnabled();
    expect(check).toHaveBeenCalledTimes(1);
  });

  it('tells the owner both ways to lift the gate, verifying and upgrading', async () => {
    check.mockResolvedValue(BLOCKED);

    await shown();

    const explanation = screen.getByText(/This organization is on the Free plan/);
    expect(explanation).toHaveTextContent('deploy a hosted mock');
    expect(explanation).toHaveTextContent('platform AI');
    expect(explanation).toHaveTextContent('AI with your own provider keys is not affected');
    expect(explanation).toHaveTextContent('Verifying your email lifts this');
    expect(explanation).toHaveTextContent('upgrading the organization');
  });

  it('does not promise a link to an address it does not know', async () => {
    check.mockResolvedValue({ status: 'blocked', email: '' });

    await shown();

    expect(screen.queryByText(/The verification link goes to/)).not.toBeInTheDocument();
    expect(resendButton()).toBeEnabled();
  });

  // `passing` is what the gate reports for a verified owner and for an
  // unverified owner whose org is not on the Free plan (see the service test).
  it('stays hidden when the gate is passing', async () => {
    check.mockResolvedValue({ status: 'passing' });

    const { container } = render(<DeployVerificationNotice />);

    await settled();
    expect(container.textContent).toBe('');
    expect(screen.queryByRole('button', { name: 'Resend verification email' })).not.toBeInTheDocument();
    expect(screen.queryByTestId('deploy-verification-notice')).not.toBeInTheDocument();
  });

  it('stays hidden when the state cannot be determined for a member', async () => {
    check.mockResolvedValue({ status: 'undetermined' });

    const { container } = render(<DeployVerificationNotice />);

    await settled();
    expect(container.textContent).toBe('');
    expect(screen.queryByTestId('deploy-verification-notice')).not.toBeInTheDocument();
  });

  it('soft-fails to nothing when the state cannot be read', async () => {
    check.mockRejectedValue(new Error('Access denied'));

    const { container } = render(<DeployVerificationNotice />);

    await settled();
    expect(check).toHaveBeenCalledTimes(1);
    expect(container.textContent).toBe('');
    expect(screen.queryByRole('button', { name: 'Resend verification email' })).not.toBeInTheDocument();
  });

  it('takes no room when there is nothing to say', async () => {
    check.mockResolvedValue({ status: 'passing' });

    // The spacing class is for the visible notice only, so it must not be left
    // behind as an empty gap on a page or above a form.
    const { container } = render(<DeployVerificationNotice className="mb-3" />);

    await settled();
    const element = region();
    expect(element).toBeEmptyDOMElement();
    expect(element.className).toBe('');
    expect(container.firstElementChild).toBe(element);
  });

  it('carries the spacing class once it is visible', async () => {
    check.mockResolvedValue(BLOCKED);

    render(<DeployVerificationNotice className="mb-3" />);
    await screen.findByText('Verify your email before deploying');

    expect(region()).toHaveClass('mb-3');
  });

  it('does not read the gate when disabled', async () => {
    check.mockResolvedValue(BLOCKED);

    const { container } = render(<DeployVerificationNotice enabled={false} />);

    expect(region()).not.toHaveAttribute('aria-busy');
    expect(check).not.toHaveBeenCalled();
    expect(container.textContent).toBe('');
  });

  describe('resending the verification email', () => {
    it('sends once and confirms that the email went out', async () => {
      check.mockResolvedValue(BLOCKED);
      let finish!: (value: { success: boolean; message: string }) => void;
      resend.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
      await shown();

      await userEvent.click(resendButton());

      expect(resend).toHaveBeenCalledTimes(1);
      expect(await screen.findByRole('button', { name: 'Sending…' })).toBeDisabled();
      expect(screen.queryByText(SENT)).not.toBeInTheDocument();
      finish({ success: true, message: 'Verification email sent. Please check your inbox.' });
      expect(await screen.findByText(SENT)).toBeVisible();
      expect(resendButton()).toBeEnabled();
    });

    it('does not claim the email was sent when the registry could not send it', async () => {
      check.mockResolvedValue(BLOCKED);
      const reason = "We couldn't send the verification email right now. Please try again in a few minutes.";
      resend.mockResolvedValue({ success: false, message: reason });
      await shown();

      await userEvent.click(resendButton());

      expect(await screen.findByText(reason)).toBeVisible();
      expect(screen.queryByText(SENT)).not.toBeInTheDocument();
      expect(title()).toBeVisible();
      expect(resendButton()).toBeEnabled();
    });

    it('shows a failed request without claiming success', async () => {
      check.mockResolvedValue(BLOCKED);
      resend.mockRejectedValue(new Error('Access denied'));
      await shown();

      await userEvent.click(resendButton());

      expect(await screen.findByText('Access denied')).toBeVisible();
      expect(screen.queryByText(SENT)).not.toBeInTheDocument();
    });

    it('re-reads the gate instead of saying "sent" when the registry says it is already verified', async () => {
      check.mockResolvedValueOnce(BLOCKED).mockResolvedValueOnce({ status: 'passing' });
      resend.mockResolvedValue({ success: true, message: 'Email address is already verified' });
      await shown();

      await userEvent.click(resendButton());

      await waitFor(() => expect(screen.queryByText('Verify your email before deploying')).not.toBeInTheDocument());
      expect(screen.queryByText(SENT)).not.toBeInTheDocument();
      expect(check).toHaveBeenCalledTimes(2);
    });
  });

  describe('after verifying the email', () => {
    it('clears once a re-check finds the email verified, without resending', async () => {
      check.mockResolvedValueOnce(BLOCKED).mockResolvedValueOnce({ status: 'passing' });
      await shown();

      await userEvent.click(recheckButton());

      await waitFor(() => expect(screen.queryByText('Verify your email before deploying')).not.toBeInTheDocument());
      expect(check).toHaveBeenCalledTimes(2);
      expect(resend).not.toHaveBeenCalled();
    });

    it('says the email is still unverified when a re-check finds it so', async () => {
      check.mockResolvedValue(BLOCKED);
      await shown();
      expect(screen.queryByText(STILL_NOT_VERIFIED)).not.toBeInTheDocument();

      await userEvent.click(recheckButton());

      expect(await screen.findByText(STILL_NOT_VERIFIED)).toBeVisible();
      expect(title()).toBeVisible();
      await settled();
      expect(recheckButton()).toBeEnabled();
    });

    it('says the email is still unverified after a resend too, rather than leaving the click to do nothing', async () => {
      // Found in a real browser: the "sent" line used to win over the re-check,
      // so "I've verified my email" appeared to have no effect.
      check.mockResolvedValue(BLOCKED);
      await shown();
      await userEvent.click(resendButton());
      await screen.findByText(SENT);

      await userEvent.click(recheckButton());

      expect(await screen.findByText(STILL_NOT_VERIFIED)).toBeVisible();
      expect(screen.queryByText(SENT)).not.toBeInTheDocument();
      expect(title()).toBeVisible();
    });

    it('replaces that with the sent line once another email is requested', async () => {
      check.mockResolvedValue(BLOCKED);
      await shown();
      await userEvent.click(recheckButton());
      await screen.findByText(STILL_NOT_VERIFIED);

      await userEvent.click(resendButton());

      expect(await screen.findByText(SENT)).toBeVisible();
      expect(screen.queryByText(STILL_NOT_VERIFIED)).not.toBeInTheDocument();
    });
  });
});
