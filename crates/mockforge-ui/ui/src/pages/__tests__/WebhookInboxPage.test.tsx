import type { ReactNode } from 'react';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { WebhookInboxPage } from '../WebhookInboxPage';
import { webhooksApi, type WebhookDelivery } from '../../services/api/webhooks';

vi.mock('../../services/api/webhooks', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../services/api/webhooks')>();
  return {
    ...actual,
    webhooksApi: {
      listEvents: vi.fn(),
      listDeliveries: vi.fn(),
      sendEvent: vi.fn(),
      replayDelivery: vi.fn(),
    },
  };
});
vi.mock('sonner', () => ({ toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn() } }));

const taken: WebhookDelivery = {
  seq: 1,
  at: '2026-11-29T04:00:00.000000Z',
  event: 'payout-paid',
  attempt: 1,
  status: 200,
  outcome: 'taken',
  fired_by: 'start',
};

const refused: WebhookDelivery = {
  seq: 2,
  at: '2026-11-29T04:00:01.000000Z',
  event: 'forged-unsigned',
  attempt: 1,
  status: 400,
  outcome: 'refused',
  fired_by: 'start',
};

function renderPage() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) => (
    <MemoryRouter>
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    </MemoryRouter>
  );
  return render(<WebhookInboxPage />, { wrapper });
}

describe('WebhookInboxPage', () => {
  beforeEach(() => {
    // What earlier tests called is forgotten; what they answer is set again below.
    vi.clearAllMocks();
    vi.mocked(webhooksApi.listEvents).mockResolvedValue([
      { id: 'payout-paid', title: 'A payout was paid', on: { after: '0s' } },
      {
        id: 'payment-intent-succeeded',
        on: { after: '100ms', when: { method: 'POST', path: '/v1/payment_intents' } },
      },
    ]);
    vi.mocked(webhooksApi.listDeliveries).mockResolvedValue([taken, refused]);
    vi.mocked(webhooksApi.sendEvent).mockResolvedValue(undefined);
    vi.mocked(webhooksApi.replayDelivery).mockResolvedValue(undefined);
  });

  it('lists the events of the file and the sendings, the latest first', async () => {
    renderPage();
    expect(await screen.findByText('A payout was paid')).toBeInTheDocument();
    await screen.findByRole('table');
    expect(screen.getAllByText('payout-paid').length).toBe(2);
    expect(screen.getByText('0s after the mock starts')).toBeInTheDocument();
    expect(screen.getByText('After POST /v1/payment_intents, 100ms')).toBeInTheDocument();

    const rows = screen.getAllByRole('row');
    expect(rows.length).toBe(3);
    expect(rows[1]).toHaveTextContent('forged-unsigned');
    expect(rows[1]).toHaveTextContent('Refused');
    expect(rows[1]).toHaveTextContent('400');
    expect(rows[2]).toHaveTextContent('payout-paid');
    expect(rows[2]).toHaveTextContent('Taken');
    expect(rows[2]).toHaveTextContent('200');
  });

  it('sends an event now and replays a sending', async () => {
    renderPage();
    const send = (await screen.findAllByRole('button', { name: 'Send now' }))[0];
    fireEvent.click(send);
    await waitFor(() => expect(webhooksApi.sendEvent).toHaveBeenCalledWith('payout-paid'));

    const replay = (await screen.findAllByRole('button', { name: 'Replay' }))[0];
    fireEvent.click(replay);
    await waitFor(() => expect(webhooksApi.replayDelivery).toHaveBeenCalledWith(2));
  });

  it('says the mock sends no webhooks when the inbox is not there', async () => {
    vi.mocked(webhooksApi.listEvents).mockResolvedValue(null);
    renderPage();
    expect(await screen.findByText('The mock is sending no webhooks')).toBeInTheDocument();
    expect(webhooksApi.listDeliveries).not.toHaveBeenCalled();
    expect(screen.queryByRole('table')).not.toBeInTheDocument();
  });

  it('says why when the inbox cannot be read', async () => {
    vi.mocked(webhooksApi.listEvents).mockRejectedValue(new Error('Access denied'));
    renderPage();
    expect(await screen.findByText('The inbox could not be read')).toBeInTheDocument();
    expect(screen.getByText('Access denied')).toBeInTheDocument();
  });
});
