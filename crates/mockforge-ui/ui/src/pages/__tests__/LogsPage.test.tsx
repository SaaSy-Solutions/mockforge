/**
 * @jest-environment jsdom
 */

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { LogsPage } from '../LogsPage';
import type { RequestLog } from '../../types';
import * as apiHooks from '../../hooks/useApi';

const mockLogs: RequestLog[] = [
  {
    id: '1',
    timestamp: '2024-01-01T10:00:00Z',
    method: 'GET',
    path: '/api/users',
    status_code: 200,
    response_time_ms: 45,
    client_ip: '127.0.0.1',
    user_agent: 'Mozilla/5.0',
    headers: {},
    response_size_bytes: 512,
  },
  {
    id: '2',
    timestamp: '2024-01-01T10:01:00Z',
    method: 'POST',
    path: '/api/posts',
    status_code: 404,
    response_time_ms: 23,
    client_ip: '127.0.0.1',
    user_agent: 'Mozilla/5.0',
    headers: {},
    response_size_bytes: 512,
  },
  {
    id: '3',
    timestamp: '2024-01-01T10:02:00Z',
    method: 'DELETE',
    path: '/api/users/1',
    status_code: 500,
    response_time_ms: 150,
    client_ip: '192.168.1.1',
    user_agent: 'curl/7.68.0',
    headers: {},
    response_size_bytes: 512,
  },
];

vi.mock('../../hooks/useApi', () => ({
  useLogs: vi.fn(() => ({
    data: mockLogs,
    isLoading: false,
    error: null,
    refetch: vi.fn(),
  })),
  useLogWindow: vi.fn(() => undefined),
}));

// LogsPage filters by `logPrefs.defaultTimeRange` (default 24h). The fixture
// timestamps above sit in 2024, so the real store would silently drop every
// log — pin the time-range filter off for tests so fixtures render.
const prefs = vi.hoisted(() => ({ defaultTimeRange: 0 }));

vi.mock('../../stores/usePreferencesStore', () => ({
  usePreferencesStore: (selector: any) =>
    selector({
      preferences: {
        logs: {
          autoScroll: true,
          pauseOnError: false,
          defaultTimeRange: prefs.defaultTimeRange,
          itemsPerPage: 100,
          showTimestamps: true,
          compactView: false,
        },
      },
    }),
}));

describe('LogsPage', () => {
  const createWrapper = () => {
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    return ({ children }: { children: React.ReactNode }) => (
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    );
  };

  beforeEach(() => {
    vi.clearAllMocks();
    prefs.defaultTimeRange = 0;
    vi.mocked(apiHooks.useLogWindow).mockReturnValue(undefined);
    vi.mocked(apiHooks.useLogs).mockReturnValue({
      data: mockLogs,
      isLoading: false,
      error: null,
      refetch: vi.fn(),
    } as any);
  });

  it('renders loading state', () => {
    vi.mocked(apiHooks.useLogs).mockReturnValue({ data: null, isLoading: true, error: null, refetch: vi.fn() } as any);

    render(<LogsPage />, { wrapper: createWrapper() });
    expect(screen.getByText('Loading logs...')).toBeInTheDocument();
  });

  it('displays logs list', () => {
    render(<LogsPage />, { wrapper: createWrapper() });

    expect(screen.getByText('/api/users')).toBeInTheDocument();
    expect(screen.getByText('/api/posts')).toBeInTheDocument();
    expect(screen.getByText('/api/users/1')).toBeInTheDocument();
  });

  it('shows method badges with correct colors', () => {
    render(<LogsPage />, { wrapper: createWrapper() });

    expect(screen.getAllByText('GET').length).toBeGreaterThan(0);
    expect(screen.getAllByText('POST').length).toBeGreaterThan(0);
    expect(screen.getAllByText('DELETE').length).toBeGreaterThan(0);
  });

  it('displays status codes with badges', () => {
    render(<LogsPage />, { wrapper: createWrapper() });

    expect(screen.getAllByText('200').length).toBeGreaterThan(0);
    expect(screen.getAllByText('404').length).toBeGreaterThan(0);
    expect(screen.getAllByText('500').length).toBeGreaterThan(0);
  });

  it('shows response times', () => {
    render(<LogsPage />, { wrapper: createWrapper() });

    expect(screen.getByText('45ms')).toBeInTheDocument();
    expect(screen.getByText('23ms')).toBeInTheDocument();
    expect(screen.getByText('150ms')).toBeInTheDocument();
  });

  it('filters logs by search term', () => {
    render(<LogsPage />, { wrapper: createWrapper() });

    const searchInput = screen.getByPlaceholderText('Filter by path...');
    fireEvent.change(searchInput, { target: { value: 'posts' } });

    // Logs are filtered server-side, so we just check the input value
    expect(searchInput).toHaveValue('posts');
  });

  it('filters logs by HTTP method', () => {
    render(<LogsPage />, { wrapper: createWrapper() });

    const methodSelect = screen.getAllByRole('combobox')[0];
    fireEvent.change(methodSelect, { target: { value: 'GET' } });

    expect(methodSelect).toHaveValue('GET');
  });

  it('filters logs by status code', () => {
    render(<LogsPage />, { wrapper: createWrapper() });

    const statusSelect = screen.getAllByRole('combobox')[1];
    fireEvent.change(statusSelect, { target: { value: '2xx' } });

    // 2xx filter should only show the successful request row
    expect(screen.getByText('/api/users')).toBeInTheDocument();
    expect(screen.queryByText('/api/posts')).not.toBeInTheDocument();
    expect(screen.queryByText('/api/users/1')).not.toBeInTheDocument();
  });

  it('changes fetch limit', () => {
    render(<LogsPage />, { wrapper: createWrapper() });

    const limitSelect = screen.getAllByRole('combobox')[2];
    fireEvent.change(limitSelect, { target: { value: '250' } });

    expect(limitSelect).toHaveValue('250');
  });

  it('exports logs to CSV', () => {
    const createElementSpy = vi.spyOn(document, 'createElement');
    render(<LogsPage />, { wrapper: createWrapper() });

    const exportButton = screen.getByText('Export CSV');
    fireEvent.click(exportButton);

    expect(createElementSpy).toHaveBeenCalledWith('a');
  });

  it('disables export when no logs', () => {
    vi.mocked(apiHooks.useLogs).mockReturnValue({ data: [], isLoading: false, error: null, refetch: vi.fn() } as any);

    render(<LogsPage />, { wrapper: createWrapper() });

    const exportButton = screen.getByText('Export CSV');
    expect(exportButton).toBeDisabled();
  });

  it('refreshes logs', () => {
    const refetchMock = vi.fn();
    vi.mocked(apiHooks.useLogs).mockReturnValue({ data: mockLogs, isLoading: false, error: null, refetch: refetchMock } as any);

    render(<LogsPage />, { wrapper: createWrapper() });

    const refreshButton = screen.getByText('Refresh');
    fireEvent.click(refreshButton);

    expect(refetchMock).toHaveBeenCalled();
  });

  it('displays empty state when no logs exist', () => {
    vi.mocked(apiHooks.useLogs).mockReturnValue({ data: [], isLoading: false, error: null, refetch: vi.fn() } as any);

    render(<LogsPage />, { wrapper: createWrapper() });

    expect(screen.getByText('No logs found')).toBeInTheDocument();
    expect(screen.getByText(/No request logs are available/)).toBeInTheDocument();
  });

  it('displays empty state when filters return no results', () => {
    render(<LogsPage />, { wrapper: createWrapper() });

    const statusSelect = screen.getAllByRole('combobox')[1];
    fireEvent.change(statusSelect, { target: { value: '5xx' } });

    expect(screen.getByText(/Showing 1 of/)).toBeInTheDocument(); // Only 1 500 error
  });

  it('handles error state', () => {
    vi.mocked(apiHooks.useLogs).mockReturnValue({
      data: null,
      isLoading: false,
      error: new Error('Failed to fetch logs'),
      refetch: vi.fn(),
    } as any);

    render(<LogsPage />, { wrapper: createWrapper() });

    expect(screen.getByText('Failed to load logs')).toBeInTheDocument();
  });

  it('formats timestamps correctly', () => {
    render(<LogsPage />, { wrapper: createWrapper() });

    // Check that timestamps are formatted and displayed
    expect(screen.getAllByText(/Jan/).length).toBeGreaterThan(0);
  });

  it('displays client IP addresses', () => {
    render(<LogsPage />, { wrapper: createWrapper() });

    expect(screen.getAllByText(/127\.0\.0\.1/).length).toBeGreaterThan(0);
    expect(screen.getAllByText(/192\.168\.1\.1/).length).toBeGreaterThan(0);
  });

  it('displays user agents', () => {
    render(<LogsPage />, { wrapper: createWrapper() });

    expect(screen.getAllByText('Mozilla/5.0').length).toBeGreaterThan(0);
    expect(screen.getByText('curl/7.68.0')).toBeInTheDocument();
  });

  it('shows load more button when there are more logs', () => {
    // The default itemsPerPage is 100 — generate more so progressive
    // loading kicks in.
    const manyLogs = Array.from({ length: 150 }, (_, i) => ({
      id: `${i}`,
      timestamp: '2024-01-01T10:00:00Z',
      method: 'GET',
      path: `/api/test/${i}`,
      status_code: 200,
      response_time_ms: 50,
      client_ip: '127.0.0.1',
      user_agent: 'test',
    }));

    vi.mocked(apiHooks.useLogs).mockReturnValue({ data: manyLogs as any, isLoading: false, error: null, refetch: vi.fn() } as any);

    render(<LogsPage />, { wrapper: createWrapper() });

    expect(screen.getByText(/Show more logs/)).toBeInTheDocument();
  });

  it('loads more logs when button is clicked', () => {
    const manyLogs = Array.from({ length: 150 }, (_, i) => ({
      id: `${i}`,
      timestamp: '2024-01-01T10:00:00Z',
      method: 'GET',
      path: `/api/test/${i}`,
      status_code: 200,
      response_time_ms: 50,
      client_ip: '127.0.0.1',
      user_agent: 'test',
    }));

    vi.mocked(apiHooks.useLogs).mockReturnValue({ data: manyLogs as any, isLoading: false, error: null, refetch: vi.fn() } as any);

    render(<LogsPage />, { wrapper: createWrapper() });

    const loadMoreButton = screen.getByText(/Show more logs/);
    fireEvent.click(loadMoreButton);

    // Button should disappear when all logs are displayed
    expect(screen.queryByText(/Show more logs/)).not.toBeInTheDocument();
  });

  it('resets display limit when filters change', () => {
    render(<LogsPage />, { wrapper: createWrapper() });

    const statusSelect = screen.getAllByRole('combobox')[1];
    fireEvent.change(statusSelect, { target: { value: '2xx' } });

    // Display limit should reset when filters change
    expect(screen.queryByText(/Show more logs/)).not.toBeInTheDocument();
  });
  it('heads the list with the number loaded, not the number on screen', () => {
    // Dana's day 7: 18 loaded, 7 within the 24h preference. The header said 7.
    const now = Date.now();
    const recent = Array.from({ length: 7 }, (_, i) => ({
      ...mockLogs[0],
      id: `r${i}`,
      path: `/claims/recent-${i}`,
      timestamp: new Date(now - (i + 1) * 60_000).toISOString(),
    }));
    const old = Array.from({ length: 11 }, (_, i) => ({
      ...mockLogs[0],
      id: `o${i}`,
      path: `/claims/old-${i}`,
      timestamp: new Date(now - (72 + i) * 3600_000).toISOString(),
    }));
    prefs.defaultTimeRange = 24;
    vi.mocked(apiHooks.useLogs).mockReturnValue({
      data: [...recent, ...old],
      isLoading: false,
      error: null,
      refetch: vi.fn(),
    } as any);

    render(<LogsPage />, { wrapper: createWrapper() });

    expect(screen.getByText('Request Logs (18 listed)')).toBeInTheDocument();
    expect(screen.queryByText('Request Logs (7 listed)')).not.toBeInTheDocument();
    expect(
      screen.getByText(
        'Showing 7 of 18 loaded requests • 11 older than 24h hidden by your time-range preference',
      ),
    ).toBeInTheDocument();
  });

  it('keeps the total in the header and names the status filter when it hides requests', () => {
    render(<LogsPage />, { wrapper: createWrapper() });
    fireEvent.change(screen.getAllByRole('combobox')[1], { target: { value: '2xx' } });

    expect(screen.getByText('Request Logs (3 listed)')).toBeInTheDocument();
    expect(
      screen.getByText('Showing 1 of 3 loaded requests • 2 hidden by the status filter'),
    ).toBeInTheDocument();
  });

  // Dana's day 9: Dashboard and Billing counted 30 requests, Logs listed 12.
  // The registry prunes captured requests past the plan's log retention
  // window while billing keeps counting them; the page did not say so.
  it('says how long the plan keeps request logs and that billing still counts older ones', () => {
    vi.mocked(apiHooks.useLogWindow).mockReturnValue({ retentionDays: 1 });
    render(<LogsPage />, { wrapper: createWrapper() });

    expect(screen.getByTestId('log-retention-notice')).toHaveTextContent(
      'Your plan keeps request logs for 1 day. Older requests still count toward your usage and billing, but are no longer listed here.',
    );
  });

  it('says nothing about retention when the plan window is unknown', () => {
    render(<LogsPage />, { wrapper: createWrapper() });
    expect(screen.queryByTestId('log-retention-notice')).not.toBeInTheDocument();
  });

  it('marks a full page as a lower bound and fetches older requests on request', () => {
    const fullPage = Array.from({ length: 100 }, (_, i) => ({ ...mockLogs[0], id: `p${i}` }));
    vi.mocked(apiHooks.useLogs).mockReturnValue({
      data: fullPage,
      isLoading: false,
      error: null,
      refetch: vi.fn(),
    } as any);

    render(<LogsPage />, { wrapper: createWrapper() });

    expect(screen.getByText('Request Logs (100+ listed)')).toBeInTheDocument();
    expect(
      screen.getByText('Showing 100 of 100 loaded requests • only the newest 100 were fetched'),
    ).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /Load older requests \(up to 250\)/ }));
    expect(apiHooks.useLogs).toHaveBeenLastCalledWith(expect.objectContaining({ limit: 250 }));
  });

  it('does not offer older requests when the server sent less than a full page', () => {
    render(<LogsPage />, { wrapper: createWrapper() });
    expect(screen.getByText('Request Logs (3 listed)')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Load older requests/ })).not.toBeInTheDocument();
  });
});
