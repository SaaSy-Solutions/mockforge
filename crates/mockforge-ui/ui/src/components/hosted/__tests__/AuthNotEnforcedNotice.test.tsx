import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ConfirmationDialog } from '@/components/ui/ConfirmationDialog';
import { AuthNotEnforcedNotice } from '../AuthNotEnforcedNotice';
import { turnOnAuthMessage } from '../turnOnAuthMessage';

const unread = { id: 'dep-1', name: 'Claims', status: 'active', enforce_auth: false, spec_declares_security: null };

describe('AuthNotEnforcedNotice', () => {
  it('does not claim a spec declares auth when the registry could not read it', () => {
    render(<AuthNotEnforcedNotice deployment={unread} includeUnknown onEnforced={vi.fn()} />);
    expect(screen.getByText(/If its spec declares credentials/)).toBeVisible();
    expect(screen.queryByText(/Auth from your spec/)).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Turn on auth for Claims' })).toBeEnabled();
  });

  it('stays quiet about an unread spec unless asked', () => {
    const { container } = render(<AuthNotEnforcedNotice deployment={unread} onEnforced={vi.fn()} />);
    expect(container).toBeEmptyDOMElement();
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('says a mock with a deployed snapshot keeps serving it', () => {
    const snapshotted = { ...unread, spec_declares_security: true };
    expect(turnOnAuthMessage(snapshotted)).toMatch(/takes effect right away and keeps serving the spec it has now/);
    expect(turnOnAuthMessage(snapshotted)).not.toMatch(/redeploy/);
    expect(turnOnAuthMessage({ ...snapshotted, status: 'failed' })).toMatch(/from the spec it last deployed/);
  });

  it('warns that a mock without a snapshot loads its spec again', () => {
    expect(turnOnAuthMessage(unread)).toMatch(/loads its spec again from its URL or upload/);
  });

  it('reports whether the registry applied the change in place', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ status: 'active' }), { status: 200 })));
    const onEnforced = vi.fn();
    render(
      <>
        <ConfirmationDialog />
        <AuthNotEnforcedNotice deployment={{ ...unread, spec_declares_security: true }} onEnforced={onEnforced} />
      </>,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Turn on auth for Claims' }));
    expect(await screen.findByText(/keeps serving the spec it has now/)).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    await waitFor(() => expect(onEnforced).toHaveBeenCalledWith('active'));
  });

  it.each(['failed', 'deploying'])('keeps warning while auth is on but the mock is %s', (status) => {
    render(
      <AuthNotEnforcedNotice
        deployment={{ ...unread, enforce_auth: true, spec_declares_security: true, status }}
        onEnforced={vi.fn()}
      />,
    );
    expect(screen.getByText(new RegExp(`not confirmed while the mock is ${status}`))).toBeVisible();
    const button = screen.getByRole('button', { name: 'Turn on auth for Claims' });
    expect(button).toHaveTextContent('Redeploy with auth');
    if (status === 'failed') expect(button).toBeEnabled();
    else expect(button).toBeDisabled();
  });

  it('is quiet once a mock with auth on is active', () => {
    const { container } = render(
      <AuthNotEnforcedNotice
        deployment={{ ...unread, enforce_auth: true, spec_declares_security: true, status: 'active' }}
        onEnforced={vi.fn()}
      />,
    );
    expect(container).toBeEmptyDOMElement();
  });
});
