/**
 * The Logs page against what the registry's
 * GET /api/v1/workspaces/{id}/request-logs actually serves. The fixture is
 * held equal to the handler's serializer by
 * `ui_fixture_matches_the_serialized_response` in
 * crates/mockforge-registry-server/src/handlers/runtime_logs.rs.
 *
 * It is Dana's day 11: seven requests loaded, three of them from Dec 26,
 * with usage counting 37 for the billing period.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { ReactNode } from 'react';
import { LogsPage } from '../LogsPage';
import { ErrorBoundary } from '../../components/error/ErrorBoundary';
import type { RequestLog } from '../../types';
import * as apiHooks from '../../hooks/useApi';
import registryLogs from '../../test/fixtures/registry-request-logs.json?raw';

const servedLogs = JSON.parse(registryLogs) as RequestLog[];
const NOW = new Date('2026-12-28T15:00:00Z');

vi.mock('../../hooks/useApi', () => ({
  useLogs: vi.fn(),
  useLogWindow: vi.fn(() => undefined),
}));
vi.mock('../../utils/cloudMode', () => ({ isCloudMode: () => true }));

// The shipped default: a 24h time-range preference.
vi.mock('../../stores/usePreferencesStore', () => ({
  usePreferencesStore: (selector: (state: unknown) => unknown) =>
    selector({
      preferences: {
        logs: {
          autoScroll: true,
          pauseOnError: false,
          defaultTimeRange: 24,
          itemsPerPage: 100,
          showTimestamps: true,
          compactView: false,
        },
      },
    }),
}));

function renderPage() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ErrorBoundary>{children}</ErrorBoundary>
    </QueryClientProvider>
  );
  return render(<LogsPage />, { wrapper });
}

function traceAnswer(body: unknown, status = 200) {
  vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })));
}

function listedPaths(): string[] {
  return screen.queryAllByRole('button', { name: /View Trace/ }).map((button) => {
    const row = button.closest('div.flex.items-center.justify-between');
    return row?.querySelector('.font-mono')?.textContent ?? '';
  });
}

describe('LogsPage with the registry response', () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['Date'] });
    vi.setSystemTime(NOW);
    vi.mocked(apiHooks.useLogWindow).mockReturnValue(undefined);
    vi.mocked(apiHooks.useLogs).mockReturnValue({
      data: servedLogs,
      isLoading: false,
      error: null,
      refetch: vi.fn(),
    } as unknown as ReturnType<typeof apiHooks.useLogs>);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  // "Showing 4 of 7 loaded", and nothing on the page reached the other three.
  it('lists every loaded request once the time-range preference is set aside', () => {
    renderPage();

    expect(screen.getByText('Request Logs (7 listed)')).toBeInTheDocument();
    expect(listedPaths()).toEqual([
      '/claims',
      '/claims/c-1042',
      '/claims?status=open',
      '/claims/c-0999',
    ]);
    const notice = screen.getByTestId('log-time-range-notice');
    expect(notice).toHaveTextContent(
      '3 loaded requests are older than your 24h time-range preference. Show them',
    );

    fireEvent.click(within(notice).getByRole('button', { name: 'Show them' }));

    expect(listedPaths()).toEqual(servedLogs.map((log) => log.path));
    expect(screen.queryByTestId('log-time-range-notice')).not.toBeInTheDocument();
    expect(screen.getByText('Showing 7 of 7 loaded requests')).toBeInTheDocument();
  });

  it('renders the fields the registry leaves out or zeroes', () => {
    vi.setSystemTime(new Date('2026-12-27T00:00:00Z'));
    renderPage();

    // No client_ip, no user_agent, status 0 and a 0ms duration.
    const row = screen.getByText('/claims/c-0999').closest('div.flex.items-center.justify-between');
    expect(row).not.toBeNull();
    expect(within(row as HTMLElement).getByText('0')).toBeInTheDocument();
    expect(within(row as HTMLElement).getByText('0ms')).toBeInTheDocument();
  });

  // Dana's reconciliation: Dashboard and Billing said 37, Logs said 4 or 7.
  it('sets the listed count against the counted total and the retention window', () => {
    vi.mocked(apiHooks.useLogWindow).mockReturnValue({ retentionDays: 1, requestsCounted: 37 });
    renderPage();

    expect(screen.getByText('Request Logs (7 listed)')).toBeInTheDocument();
    expect(screen.getByTestId('log-retention-notice')).toHaveTextContent(
      'Your plan keeps request logs for 1 day. Usage counts 37 requests for your organization this billing period; requests older than the window still count there, but are no longer listed here.',
    );
  });

  it.each([
    ['the empty object the deployed cloud stub answers', { success: true, data: {} }, 200],
    ['no trace', { success: true, data: null }, 200],
    ['a trace with only a selection mode', { success: true, data: { response_selection_mode: 'First' } }, 200],
    [
      'a trace with partial rules and a null metadata',
      {
        success: true,
        data: {
          response_selection_mode: 'Random',
          rules_executed: [{ name: 'latency-rule' }],
          blending_decision: { blend_ratio: 0.5 },
          metadata: null,
        },
      },
      200,
    ],
    ['a failed request', { error: 'not found' }, 404],
  ])('View Trace keeps the Logs page up for %s', async (_case, body, status) => {
    traceAnswer(body, status);
    renderPage();

    const rows = screen.getAllByRole('button', { name: /View Trace/ });
    fireEvent.click(rows[1]);

    expect(await screen.findByRole('dialog')).toBeInTheDocument();
    expect(fetch).toHaveBeenCalledWith(
      `/__mockforge/api/reality/response-trace/${servedLogs[1].id}`,
      expect.anything(),
    );
    await screen.findAllByText(
      /No trace recorded for this request\.|First Available|Random|Failed to fetch response trace/,
    );
    expect(screen.queryByText('Something went wrong')).not.toBeInTheDocument();
    expect(screen.getByText('/claims/c-1042')).toBeInTheDocument();
  });
});
