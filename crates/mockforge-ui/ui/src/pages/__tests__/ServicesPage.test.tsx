/**
 * @jest-environment jsdom
 */

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ServicesPage } from '../ServicesPage';
import * as serviceStore from '../../stores/useServiceStore';

// How the verified-owner verdict is read from the API is covered in
// services/__tests__/deployVerificationGate.test.ts. Here it is an answer the
// test sets, so these tests are about where the page shows the warning.
const gate = vi.hoisted(() => ({ answer: { status: 'undetermined' } as unknown, reads: 0 }));
vi.mock('@/services/deployVerificationGate', () => ({
  fetchDeployVerificationGate: () => {
    gate.reads += 1;
    return Promise.resolve(gate.answer);
  },
}));

const mockServices = [
  {
    id: 'service-1',
    name: 'User API',
    description: 'User management service',
    enabled: true,
    routes: [
      { id: 'route-1', method: 'GET', path: '/api/users', enabled: true },
      { id: 'route-2', method: 'POST', path: '/api/users', enabled: true },
    ],
  },
  {
    id: 'service-2',
    name: 'Post API',
    description: 'Post management service',
    enabled: false,
    routes: [{ id: 'route-3', method: 'GET', path: '/api/posts', enabled: false }],
  },
];

vi.mock('../../stores/useServiceStore', () => ({
  useServiceStore: vi.fn(() => ({
    services: mockServices,
    updateService: vi.fn(),
    toggleRoute: vi.fn(),
    filteredRoutes: mockServices.flatMap((s) => s.routes),
    isLoading: false,
    error: null,
    fetchServices: vi.fn(),
    clearError: vi.fn(),
  })),
}));

describe('ServicesPage', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(serviceStore.useServiceStore).mockReturnValue({
      services: mockServices as any,
      updateService: vi.fn(),
      toggleRoute: vi.fn(),
      filteredRoutes: mockServices.flatMap((s) => s.routes) as any,
      isLoading: false,
      error: null,
      fetchServices: vi.fn(),
      clearError: vi.fn(),
    } as any);
  });

  it('renders services page header', () => {
    render(<ServicesPage />);

    expect(screen.getByRole('heading', { name: 'Services', level: 1 })).toBeInTheDocument();
    expect(screen.getByText(/Manage services and routes/)).toBeInTheDocument();
  });

  it('displays matching routes card', () => {
    render(<ServicesPage />);

    expect(screen.getByText('Matching Routes')).toBeInTheDocument();
  });

  it('shows services panel', () => {
    render(<ServicesPage />);

    // ServicesPanel should be rendered
    expect(screen.getByRole('heading', { name: 'All services', level: 2 })).toBeInTheDocument();
  });

  it('displays no services message when empty (self-hosted mode)', () => {
    vi.mocked(serviceStore.useServiceStore).mockReturnValue({
      services: [],
      updateService: vi.fn(),
      toggleRoute: vi.fn(),
      filteredRoutes: [],
      isLoading: false,
      error: null,
      fetchServices: vi.fn(),
      clearError: vi.fn(),
      isCloud: false,
    } as any);

    render(<ServicesPage />);

    expect(screen.getByText('No Services')).toBeInTheDocument();
    expect(screen.getByText('No services configured. Add a service to get started.')).toBeInTheDocument();
  });

  it('renders Add Service control when empty in cloud mode', () => {
    // Regression: before PR #143 the early-return rendered a static "No
    // Services" card with no way to create anything. In cloud mode we must
    // always render the full ServicesPanel so the Add Service button stays
    // reachable.
    vi.mocked(serviceStore.useServiceStore).mockReturnValue({
      services: [],
      updateService: vi.fn(),
      toggleRoute: vi.fn(),
      filteredRoutes: [],
      isLoading: false,
      error: null,
      fetchServices: vi.fn(),
      clearError: vi.fn(),
      isCloud: true,
      workspaceFilter: null,
      setWorkspaceFilter: vi.fn(),
      createService: vi.fn(),
      removeService: vi.fn(),
      mutationError: null,
      clearMutationError: vi.fn(),
    } as any);

    render(<ServicesPage />);

    expect(
      screen.getByRole('button', { name: /Add Service/i })
    ).toBeInTheDocument();
    // The empty-state card must NOT short-circuit cloud mode.
    expect(screen.queryByText('No services configured. Add a service to get started.')).not.toBeInTheDocument();
  });

  it('displays loading state', () => {
    vi.mocked(serviceStore.useServiceStore).mockReturnValue({
      services: [],
      updateService: vi.fn(),
      toggleRoute: vi.fn(),
      filteredRoutes: [],
      isLoading: true,
      error: null,
      fetchServices: vi.fn(),
      clearError: vi.fn(),
    } as any);

    render(<ServicesPage />);

    expect(screen.getByText('Loading services...')).toBeInTheDocument();
  });

  it('shows search active state', () => {
    vi.mocked(serviceStore.useServiceStore).mockReturnValue({
      services: mockServices,
      updateService: vi.fn(),
      toggleRoute: vi.fn(),
      filteredRoutes: [mockServices[0].routes[0]], // Filtered to 1 route
      isLoading: false,
      error: null,
      fetchServices: vi.fn(),
      clearError: vi.fn(),
    } as any);

    render(<ServicesPage />);

    expect(screen.getByText(/1 routes match your search/)).toBeInTheDocument();
  });

  it('shows no search active state', () => {
    const allRoutes = mockServices.flatMap((s) => s.routes);
    vi.mocked(serviceStore.useServiceStore).mockReturnValue({
      services: mockServices,
      updateService: vi.fn(),
      toggleRoute: vi.fn(),
      filteredRoutes: allRoutes,
      isLoading: false,
      error: null,
      fetchServices: vi.fn(),
      clearError: vi.fn(),
    } as any);

    render(<ServicesPage />);

    expect(screen.getByText(/No search active/)).toBeInTheDocument();
  });

  it('displays filtered routes with method badges', () => {
    vi.mocked(serviceStore.useServiceStore).mockReturnValue({
      services: mockServices,
      updateService: vi.fn(),
      toggleRoute: vi.fn(),
      filteredRoutes: [mockServices[0].routes[0]], // GET /api/users
      isLoading: false,
      error: null,
      fetchServices: vi.fn(),
      clearError: vi.fn(),
    } as any);

    render(<ServicesPage />);

    expect(screen.getAllByText('GET').length).toBeGreaterThan(0);
    expect(screen.getAllByText('/api/users').length).toBeGreaterThan(0);
  });

  it('shows only first 10 filtered routes', () => {
    const manyRoutes = Array.from({ length: 20 }, (_, i) => ({
      id: `route-${i}`,
      method: 'GET',
      path: `/api/test/${i}`,
      enabled: true,
    }));
    const totalRoutes = Array.from({ length: 25 }, (_, i) => ({
      id: `route-all-${i}`,
      method: 'GET',
      path: `/api/all/${i}`,
      enabled: true,
    }));

    vi.mocked(serviceStore.useServiceStore).mockReturnValue({
      services: [
        { id: 'service-1', name: 'Test Service', routes: totalRoutes, enabled: true, description: '' },
      ],
      updateService: vi.fn(),
      toggleRoute: vi.fn(),
      filteredRoutes: manyRoutes,
      isLoading: false,
      error: null,
      fetchServices: vi.fn(),
      clearError: vi.fn(),
    } as any);

    render(<ServicesPage />);

    expect(screen.getByText(/Showing first 10 results/i)).toBeInTheDocument();
  });

  it('calculates total routes correctly', () => {
    vi.mocked(serviceStore.useServiceStore).mockReturnValue({
      services: mockServices,
      updateService: vi.fn(),
      toggleRoute: vi.fn(),
      filteredRoutes: mockServices.flatMap((s) => s.routes),
      isLoading: false,
      error: null,
      fetchServices: vi.fn(),
      clearError: vi.fn(),
    } as any);

    render(<ServicesPage />);

    // Total routes should be 3
    expect(screen.getByText(/No search active/)).toBeInTheDocument();
  });
});

/**
 * A cloud-mode service store for the page. The service dialogs read single
 * fields through a selector, so the mock answers selectors too.
 */
function useServiceStoreMock(overrides: Record<string, unknown> = {}) {
  const state = {
    services: mockServices,
    updateService: vi.fn(),
    toggleRoute: vi.fn(),
    addRoute: vi.fn(),
    filteredRoutes: mockServices.flatMap((s) => s.routes),
    isLoading: false,
    error: null,
    fetchServices: vi.fn(),
    clearError: vi.fn(),
    isCloud: true,
    workspaceFilter: null,
    setWorkspaceFilter: vi.fn(),
    mutationError: null,
    clearMutationError: vi.fn(),
    ...overrides,
  };
  vi.mocked(serviceStore.useServiceStore).mockImplementation(
    ((selector?: (s: typeof state) => unknown) => (selector ? selector(state) : state)) as never,
  );
  return state;
}


// A service can be deployed as a hosted mock (#1926). The Services row is the
// entry point: it hands the service id to the hosted-mock deploy flow, and
// once deployed it lists the URLs that came from it.
describe('ServicesPage hosted deployments', () => {
  beforeEach(() => {
    gate.answer = { status: 'undetermined' };
    const services = mockServices.map((service) => service.id === 'service-1'
      ? {
          ...service,
          deployments: [
            {
              id: 'dep-1',
              name: 'User API mock',
              url: 'https://users.mocks.example.test',
              out_of_date: true,
            },
          ],
        }
      : service);
    useServiceStoreMock({ services });
  });

  it('links the deploy action to the hosted-mock flow with the service preselected', () => {
    render(<ServicesPage />);
    const card = screen.getByText('User API').closest('.rounded-lg') as HTMLElement;

    const action = within(card).getByRole('link', { name: 'Deploy User API as a hosted mock' });
    expect(action).toHaveAttribute(
      'href',
      '/hosted-mocks?service_id=service-1&service_name=User%20API',
    );
  });

  it('lists the service deployments and their URLs', async () => {
    render(<ServicesPage />);
    const card = screen.getByText('User API').closest('.rounded-lg') as HTMLElement;
    await userEvent.click(within(card).getByRole('button', { name: '↓' }));

    expect(within(card).getByText('Hosted deployments')).toBeVisible();
    expect(within(card).getByText('User API mock')).toBeVisible();
    expect(within(card).getByRole('link', { name: 'https://users.mocks.example.test' })).toHaveAttribute(
      'href',
      'https://users.mocks.example.test',
    );
    expect(within(card).getByText('Out of date')).toBeVisible();
  });
});

// The registry's verified-owner gate (handlers/entitlements.rs) refuses a
// Free-plan hosted deploy until the organization owner's email is verified
// (#1900). Services is where a new user starts, so the warning is shown there
// before they move on to deploy.
describe('ServicesPage deploy verification warning', () => {
  beforeEach(() => {
    gate.answer = { status: 'undetermined' };
    gate.reads = 0;
    useServiceStoreMock();
  });

  it('warns that the owner email is unverified before the user moves on to deploy', async () => {
    gate.answer = { status: 'blocked', email: 'dana@example.com' };

    render(<ServicesPage />);

    expect(await screen.findByText('Verify your email before deploying')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Resend verification email' })).toBeEnabled();
    expect(screen.getByText('dana@example.com')).toBeVisible();
    // The page itself still works.
    expect(screen.getByRole('heading', { name: 'All services', level: 2 })).toBeInTheDocument();
  });

  it('stays hidden when the gate is passing', async () => {
    gate.answer = { status: 'passing' };

    render(<ServicesPage />);

    await waitFor(() =>
      expect(screen.getByRole('status', { name: 'Deploy verification' })).not.toHaveAttribute('aria-busy'),
    );
    expect(screen.queryByText('Verify your email before deploying')).not.toBeInTheDocument();
  });

  it('stays hidden while the gate cannot be read', async () => {
    render(<ServicesPage />);

    await waitFor(() =>
      expect(screen.getByRole('status', { name: 'Deploy verification' })).not.toHaveAttribute('aria-busy'),
    );
    expect(screen.queryByText('Verify your email before deploying')).not.toBeInTheDocument();
  });

  it('is not shown, and nothing is read, in self-hosted mode', () => {
    gate.answer = { status: 'blocked', email: 'dana@example.com' };
    useServiceStoreMock({ isCloud: false });

    render(<ServicesPage />);

    expect(gate.reads).toBe(0);
    expect(screen.queryByText('Verify your email before deploying')).not.toBeInTheDocument();
  });
});

// Services > Routes: Add Route is reachable from a service card and saves
// through the service store (#1901).
describe('ServicesPage add route', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    gate.answer = { status: 'undetermined' };
    useServiceStoreMock();
  });

  it('opens the Add Route form from the Routes section of a service', async () => {
    render(<ServicesPage />);

    // Routes, and so their Add Route control, are inside the expanded card.
    expect(screen.queryByRole('button', { name: 'Add Route' })).not.toBeInTheDocument();
    const card = screen.getByText('User API').closest('.rounded-lg') as HTMLElement;
    await userEvent.click(within(card).getByRole('button', { name: '↓' }));

    await userEvent.click(within(card).getByRole('button', { name: 'Add Route' }));

    expect(await screen.findByText('Add Route to User API')).toBeVisible();
  });

  it('saves the route to the service whose card it was opened from', async () => {
    const serviceStoreMock = useServiceStoreMock();
    render(<ServicesPage />);
    const card = screen.getByText('Post API').closest('.rounded-lg') as HTMLElement;
    await userEvent.click(within(card).getByRole('button', { name: '↓' }));
    await userEvent.click(within(card).getByRole('button', { name: 'Add Route' }));

    const dialog = (await screen.findByText('Add Route to Post API')).closest('[role="dialog"]') as HTMLElement;
    await userEvent.selectOptions(within(dialog).getByRole('combobox', { name: 'Method' }), 'DELETE');
    // `{id}` reads as a key to userEvent.type, so the path is set directly.
    fireEvent.change(within(dialog).getByLabelText(/^Path/), { target: { value: '/api/posts/{id}' } });
    const status = within(dialog).getByLabelText('Status');
    await userEvent.clear(status);
    await userEvent.type(status, '204');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Add Route' }));

    await waitFor(() => expect(serviceStoreMock.addRoute).toHaveBeenCalledTimes(1));
    expect(serviceStoreMock.addRoute).toHaveBeenCalledWith('service-2', {
      method: 'DELETE', path: '/api/posts/{id}', statusCode: 204, responseBody: undefined,
    });
  });

  it('offers no Add Route control in self-hosted mode, where routes come from the spec', async () => {
    useServiceStoreMock({ isCloud: false });
    render(<ServicesPage />);
    const card = screen.getByText('User API').closest('.rounded-lg') as HTMLElement;
    await userEvent.click(within(card).getByRole('button', { name: '↓' }));

    expect(within(card).getByRole('heading', { name: 'Routes' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Add Route' })).not.toBeInTheDocument();
  });
});
