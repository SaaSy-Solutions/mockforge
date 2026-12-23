import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { I18nProvider } from '../i18n/I18nProvider';
import { useAuthStore } from '../stores/useAuthStore';
import { useWorkspaceStore } from '../stores/useWorkspaceStore';

// The real shell, stores and pages; only the route table is cut down, because
// it imports every page of the app.
vi.mock('../routes', async () => {
  const { FAQPage } = await import('../pages/FAQPage');
  const { SupportPage } = await import('../pages/SupportPage');
  return {
    routes: [
      { path: '/faq', element: <FAQPage /> },
      { path: '/support', element: <SupportPage /> },
    ],
  };
});
vi.mock('../hooks/usePrefetch', () => ({ useStartupPrefetch: vi.fn() }));

import App from '../App';

const DANA = { id: '1', username: 'dana', email: 'dana@example.com', role: 'viewer' as const };
const PAGES = [
  ['/faq', 'Frequently Asked Questions'],
  ['/support', 'Contact Support'],
];
const checkAuth = vi.fn();

function open(path: string) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <I18nProvider><MemoryRouter initialEntries={[path]}><App /></MemoryRouter></I18nProvider>
    </QueryClientProvider>,
  );
}

function expectPublicFrame() {
  expect(screen.getByRole('link', { name: 'Sign in' })).toBeVisible();
  expect(screen.queryByText('Payments')).not.toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'Account menu' })).not.toBeInTheDocument();
  expect(screen.queryByText('Something went wrong')).not.toBeInTheDocument();
}

describe('public pages', () => {
  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({
      faqs: [{ id: '1', category: 'Billing', question: 'How does billing work?', answer: 'Monthly.' }],
    }))));
    checkAuth.mockReset();
    checkAuth.mockResolvedValue(undefined);
    useAuthStore.setState({ user: null, token: null, isAuthenticated: false, isLoading: false, checkAuth });
    // What the browser still remembers from the last person who signed in.
    const workspace = { id: 'ws-1', name: 'Payments' } as never;
    useWorkspaceStore.setState({ activeWorkspace: workspace, workspaces: [workspace], loadWorkspaces: vi.fn() });
  });

  it.each(PAGES)('shows %s to a signed-out visitor without the app shell', async (path, title) => {
    open(path);
    expect(await screen.findByRole('heading', { level: 1, name: title })).toBeVisible();
    expectPublicFrame();
    expect(checkAuth).not.toHaveBeenCalled();
  });

  it.each(PAGES)('shows %s inside the app shell to a signed-in user', async (path, title) => {
    useAuthStore.setState({ user: DANA, isAuthenticated: true });
    open(path);
    expect(await screen.findByRole('heading', { level: 1, name: title })).toBeVisible();
    expect(screen.getByText('Payments')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Account menu' })).toBeVisible();
    expect(screen.queryByRole('link', { name: 'Sign in' })).not.toBeInTheDocument();
  });

  it.each(PAGES)('restores a remembered session before drawing %s', async (path, title) => {
    checkAuth.mockImplementation(async () => { useAuthStore.setState({ isAuthenticated: true }); });
    useAuthStore.setState({ user: DANA });
    open(path);
    expect(await screen.findByRole('heading', { level: 1, name: title })).toBeVisible();
    expect(screen.getByText('Payments')).toBeVisible();
    expect(checkAuth).toHaveBeenCalled();
  });

  it.each(PAGES)('shows %s in the public frame when the remembered session has expired', async (path, title) => {
    checkAuth.mockImplementation(async () => { useAuthStore.setState({ user: null }); });
    useAuthStore.setState({ user: DANA });
    open(path);
    expect(await screen.findByRole('heading', { level: 1, name: title })).toBeVisible();
    await waitFor(expectPublicFrame);
  });
});
