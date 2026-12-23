import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { AuthNotEnforcedNotice } from '../AuthNotEnforcedNotice';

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
});
