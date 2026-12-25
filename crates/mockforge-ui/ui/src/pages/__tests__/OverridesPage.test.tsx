import type { ReactNode } from 'react';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { OverridesPage } from '../OverridesPage';
import { overridesApi, type OverrideRule } from '../../services/api/overrides';

vi.mock('../../utils/cloudMode', () => ({ isCloudMode: () => false }));
vi.mock('../../services/api/overrides', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../services/api/overrides')>();
  return {
    ...actual,
    overridesApi: { listHostedMocks: vi.fn(), list: vi.fn(), save: vi.fn() },
  };
});
vi.mock('sonner', () => ({ toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn() } }));

const vip: OverrideRule = {
  name: 'VIP tier',
  enabled: true,
  targets: ['operation:getUser'],
  patch: [{ op: 'replace', path: '/tier', value: 'gold' }],
  mode: 'replace',
  post_templating: false,
};

function renderPage() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) => (
    <MemoryRouter>
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    </MemoryRouter>
  );
  return render(<OverridesPage />, { wrapper });
}

describe('OverridesPage', () => {
  beforeEach(() => {
    vi.mocked(overridesApi.list).mockResolvedValue([vip]);
    vi.mocked(overridesApi.save).mockImplementation(async (_id, rules) => ({ rules, runtime: 'applied' }));
  });

  it('lists the live rules and saves an edited set as a whole', async () => {
    renderPage();
    expect(await screen.findByText('VIP tier')).toBeInTheDocument();
    expect(screen.getByText('operation:getUser')).toBeInTheDocument();

    const save = screen.getByRole('button', { name: 'Save changes' });
    expect(save).toBeDisabled();

    fireEvent.click(screen.getByRole('switch', { name: 'Rule enabled: VIP tier' }));
    expect(save).toBeEnabled();
    fireEvent.click(save);

    await waitFor(() =>
      expect(overridesApi.save).toHaveBeenCalledWith(null, [{ ...vip, enabled: false }]),
    );
    await waitFor(() => expect(save).toBeDisabled());
  });

  it('says whether a rule is on beside its switch, whose name does not change', async () => {
    renderPage();
    const toggle = await screen.findByRole('switch', { name: 'Rule enabled: VIP tier' });
    expect(toggle).toBeChecked();
    expect(screen.getByText('Enabled')).toBeVisible();

    fireEvent.click(toggle);

    expect(screen.getByRole('switch', { name: 'Rule enabled: VIP tier' })).not.toBeChecked();
    expect(screen.getByText('Disabled')).toBeVisible();
    expect(screen.queryByText('Enabled')).not.toBeInTheDocument();
  });

  it('reports the real state to assistive tech: aria-checked follows enabled, the name never says the action', async () => {
    vi.mocked(overridesApi.list).mockResolvedValue([vip, { ...vip, name: 'Off rule', enabled: false }]);
    renderPage();
    const on = await screen.findByRole('switch', { name: 'Rule enabled: VIP tier' });
    const off = screen.getByRole('switch', { name: 'Rule enabled: Off rule' });
    expect(on).toHaveAttribute('aria-checked', 'true');
    expect(on).toHaveAttribute('data-state', 'checked');
    expect(off).toHaveAttribute('aria-checked', 'false');
    expect(off).toHaveAttribute('data-state', 'unchecked');
    expect(screen.queryByRole('switch', { name: /^(Disable|Enable)\b/ })).not.toBeInTheDocument();
    expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
  });

  it('shows and changes whether a rule is enabled in the Edit view', async () => {
    renderPage();
    fireEvent.click(await screen.findByRole('button', { name: 'Edit VIP tier' }));

    const dialog = await screen.findByRole('dialog');
    const editToggle = within(dialog).getByRole('switch', { name: 'Rule enabled: VIP tier' });
    expect(editToggle).toHaveAttribute('aria-checked', 'true');
    expect(within(dialog).getByText('Enabled')).toBeVisible();

    fireEvent.click(editToggle);
    expect(editToggle).toHaveAttribute('aria-checked', 'false');
    expect(within(dialog).getByText('Disabled')).toBeVisible();
    fireEvent.click(within(dialog).getByRole('button', { name: 'Done' }));

    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(screen.getByRole('switch', { name: 'Rule enabled: VIP tier' })).toHaveAttribute('aria-checked', 'false');
    fireEvent.click(screen.getByRole('button', { name: 'Save changes' }));
    await waitFor(() =>
      expect(overridesApi.save).toHaveBeenCalledWith(null, [{ ...vip, enabled: false }]),
    );
  });

  it('adds a rule through the editor and blocks invalid input', async () => {
    vi.mocked(overridesApi.list).mockResolvedValue([]);
    renderPage();
    fireEvent.click(await screen.findByRole('button', { name: /Add rule/ }));

    fireEvent.change(screen.getByPlaceholderText(/operation:getUser/), { target: { value: 'users' } });
    fireEvent.click(screen.getByRole('button', { name: 'Done' }));
    expect(await screen.findByText(/must start with operation:/)).toBeInTheDocument();

    fireEvent.change(screen.getByPlaceholderText(/operation:getUser/), { target: { value: 'tag:Users' } });
    fireEvent.change(screen.getByLabelText('Patch 1 path'), { target: { value: '/tier' } });
    fireEvent.change(screen.getByLabelText('Patch 1 value'), { target: { value: '"gold"' } });
    fireEvent.click(screen.getByRole('button', { name: 'Done' }));

    expect(await screen.findByText('tag:Users')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Save changes' }));
    await waitFor(() =>
      expect(overridesApi.save).toHaveBeenCalledWith(null, [
        expect.objectContaining({
          targets: ['tag:Users'],
          patch: [{ op: 'replace', path: '/tier', value: 'gold' }],
        }),
      ]),
    );
  });
});
