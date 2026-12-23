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

// With auth on, the details and the deploy dialog say what it still leaves
// reachable without credentials (#1981).
describe('AuthNotEnforcedNotice coverage', () => {
  const on = { id: 'dep-2', name: 'Orders', status: 'active', enforce_auth: true, auth_effective: true };
  const NO_SCHEME = 'Authentication is on, but this mock defines no security scheme, so it is publicly reachable. Add a scheme to protect it.';

  it('counts the operations the spec marks public', () => {
    render(<AuthNotEnforcedNotice coverage="full" deployment={{ ...on, public_operation_count: 3 }} />);
    expect(screen.getByText('3 operations your spec marks public are still reachable without credentials.')).toBeVisible();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });

  it('uses the singular for one public operation', () => {
    render(<AuthNotEnforcedNotice coverage="full" deployment={{ ...on, public_operation_count: 1 }} />);
    expect(screen.getByText('1 operation your spec marks public is still reachable without credentials.')).toBeVisible();
  });

  it('says only that the mock is public when no scheme is declared', () => {
    render(<AuthNotEnforcedNotice coverage="full"
      deployment={{ ...on, auth_effective: false, public_operation_count: 4 }} />);
    expect(screen.getByText(NO_SCHEME)).toBeVisible();
    expect(screen.queryByText(/operations your spec marks public/)).not.toBeInTheDocument();
  });

  it.each([
    ['every operation is secured', { public_operation_count: 0 }],
    ['auth is off', { enforce_auth: false, auth_effective: false, public_operation_count: 2 }],
  ])('stays quiet when %s', (_case, overrides) => {
    const { container } = render(<AuthNotEnforcedNotice coverage="full" deployment={{ ...on, ...overrides }} />);
    expect(container).toBeEmptyDOMElement();
  });

  const UNKNOWN = "Auth coverage can't be checked for this mock here. "
    + "Its configured routes require the spec's declared credentials when it runs.";

  it('does not claim protection when the registry cannot tell', () => {
    render(<AuthNotEnforcedNotice coverage="full"
      deployment={{ ...on, auth_effective: null, public_operation_count: null }} />);
    expect(screen.getByText(UNKNOWN)).toBeVisible();
    expect(screen.queryByText(NO_SCHEME)).not.toBeInTheDocument();
    expect(screen.queryByText(/marks public/)).not.toBeInTheDocument();
  });

  it('says nothing about unknown coverage with auth off', () => {
    const { container } = render(<AuthNotEnforcedNotice coverage="full"
      deployment={{ ...on, enforce_auth: false, auth_effective: null, public_operation_count: null }} />);
    expect(container).toBeEmptyDOMElement();
  });

  describe('compact, in the list', () => {
    const COMPACT = 'Auth is on, but no security scheme is defined, so this mock is publicly reachable.';

    it('flags a mock with no security scheme', () => {
      render(<AuthNotEnforcedNotice coverage="compact"
        deployment={{ ...on, auth_effective: false, public_operation_count: 2 }} />);
      expect(screen.getByText(COMPACT)).toBeVisible();
      expect(screen.queryByRole('link')).not.toBeInTheDocument();
    });

    it.each([
      ['public operations', { public_operation_count: 2 }],
      ['unknown coverage', { auth_effective: null, public_operation_count: null }],
      ['auth off', { enforce_auth: false, auth_effective: false }],
    ])('stays quiet for %s', (_case, overrides) => {
      const { container } = render(<AuthNotEnforcedNotice coverage="compact" deployment={{ ...on, ...overrides }} />);
      expect(container).toBeEmptyDOMElement();
    });
  });

  it('leaves coverage out where there is no room for it', () => {
    const { container } = render(
      <AuthNotEnforcedNotice deployment={{ ...on, auth_effective: false, public_operation_count: 2 }} />,
    );
    expect(container).toBeEmptyDOMElement();
  });
});
