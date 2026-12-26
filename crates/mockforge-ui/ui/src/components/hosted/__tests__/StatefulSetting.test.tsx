import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { StatefulSetting } from '../StatefulSetting';

const claims = { id: 'dep-1', status: 'active', stateful: false };

describe('StatefulSetting', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('turns stateful CRUD on for an existing mock without recreating it', async () => {
    const fetchMock = vi.fn(async () => new Response(JSON.stringify({ status: 'active' }), { status: 200 }));
    vi.stubGlobal('fetch', fetchMock);
    const onChanged = vi.fn();
    render(<StatefulSetting deployment={claims} onChanged={onChanged} />);
    expect(screen.getByText(/nothing is remembered between calls/)).toBeVisible();

    await userEvent.click(screen.getByRole('checkbox', { name: 'Keep state between requests (CRUD)' }));

    await waitFor(() => expect(onChanged).toHaveBeenCalledWith(true, 'active'));
    expect(fetchMock).toHaveBeenCalledWith('/api/v1/hosted-mocks/dep-1/redeploy', expect.objectContaining({
      method: 'POST', body: JSON.stringify({ stateful: true }),
    }));
  });

  it('says what stateful mode does and that override rules do not apply', () => {
    render(<StatefulSetting deployment={{ ...claims, stateful: true }} />);
    expect(screen.getByRole('checkbox', { name: 'Keep state between requests (CRUD)' })).toBeChecked();
    expect(screen.getByText(/a repeated id returns 409/)).toBeVisible();
    expect(screen.getByText(/Override rules do not apply/)).toBeVisible();
  });

  it('shows the registry error and leaves the setting as it was', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ error: 'Deployment not found' }), { status: 400 })));
    const onChanged = vi.fn();
    render(<StatefulSetting deployment={claims} onChanged={onChanged} />);
    await userEvent.click(screen.getByRole('checkbox', { name: 'Keep state between requests (CRUD)' }));
    expect(await screen.findByText('Deployment not found')).toBeVisible();
    expect(onChanged).not.toHaveBeenCalled();
  });

  it('cannot be changed while the mock is deploying', () => {
    render(<StatefulSetting deployment={{ ...claims, status: 'deploying' }} />);
    expect(screen.getByRole('checkbox', { name: 'Keep state between requests (CRUD)' })).toBeDisabled();
  });
});
