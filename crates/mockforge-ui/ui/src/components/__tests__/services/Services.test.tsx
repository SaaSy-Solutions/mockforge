/**
 * @jest-environment jsdom
 */

import { render, screen, fireEvent, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, it, expect, vi } from 'vitest';
import { ServiceToggleCard } from '../../services/ServiceToggleCard';
import type { ServiceInfo } from '../../../types';

const baseService: ServiceInfo = {
  id: 'service-1',
  name: 'User API',
  baseUrl: 'http://localhost:3000',
  enabled: true,
  createdAt: '2024-01-01T00:00:00Z',
  updatedAt: '2024-01-01T00:00:00Z',
  routes: [
    { id: 'route-1', method: 'GET', path: '/api/test', statusCode: 200, enabled: true },
    { id: 'route-2', method: 'POST', path: '/api/create', statusCode: 200, enabled: false },
  ],
};

describe('ServiceToggleCard', () => {
  const mockService: ServiceInfo = {
    id: 'service-1',
    name: 'Test Service',
    baseUrl: 'http://localhost:3000',
    enabled: true,
    createdAt: '2024-01-01T00:00:00Z',
    updatedAt: '2024-01-01T00:00:00Z',
    routes: [
      {
        id: 'route-1',
        method: 'GET',
        path: '/api/test',
        statusCode: 200,
        enabled: true,
      },
      {
        id: 'route-2',
        method: 'POST',
        path: '/api/create',
        statusCode: 200,
        enabled: false,
      },
    ],
  };

  it('renders service name', () => {
    render(
      <ServiceToggleCard
        service={mockService}
        onToggleService={vi.fn()}
        onToggleRoute={vi.fn()}
        onToggleExpanded={vi.fn()}
      />
    );

    expect(screen.getByText('Test Service')).toBeInTheDocument();
  });

  it('shows enabled/disabled state', () => {
    render(
      <ServiceToggleCard
        service={mockService}
        onToggleService={vi.fn()}
        onToggleRoute={vi.fn()}
        onToggleExpanded={vi.fn()}
      />
    );

    const toggle = screen.getByRole('switch');
    expect(toggle).toBeChecked();
  });

  it('calls onToggleService when toggled', () => {
    const mockToggle = vi.fn();

    render(
      <ServiceToggleCard
        service={mockService}
        onToggleService={mockToggle}
        onToggleRoute={vi.fn()}
        onToggleExpanded={vi.fn()}
      />
    );

    const toggle = screen.getByRole('switch');
    fireEvent.click(toggle);

    expect(mockToggle).toHaveBeenCalledWith('service-1', false);
  });

  it('displays route count', () => {
    render(
      <ServiceToggleCard
        service={mockService}
        onToggleService={vi.fn()}
        onToggleRoute={vi.fn()}
        onToggleExpanded={vi.fn()}
      />
    );

    // Should show 1 out of 2 routes enabled
    expect(screen.getByText(/1/)).toBeInTheDocument();
    expect(screen.getByText(/2/)).toBeInTheDocument();
  });
});

// Services > Routes gets an Add Route control in cloud mode (#1901).
describe('ServiceToggleCard routes', () => {
  type Props = Parameters<typeof ServiceToggleCard>[0];

  /**
   * Render one card. `expanded` is owned by the parent, so it is a prop here
   * too: `expand` re-renders the same card with it set.
   */
  function renderCard(service: Partial<ServiceInfo> = {}, props: Partial<Props> = {}, expanded = false) {
    const tree = (open: boolean) => (
      <ServiceToggleCard
        service={{ ...baseService, ...service }}
        onToggleService={vi.fn()}
        onToggleRoute={vi.fn()}
        onToggleExpanded={vi.fn()}
        {...props}
        expanded={open}
      />
    );
    const view = render(tree(expanded));
    return { expand: () => view.rerender(tree(true)) };
  }

  /** The card under test, scoped so other cards cannot match. */
  const card = () => screen.getByText('User API').closest('.rounded-lg') as HTMLElement;

  it('offers Add Route in the Routes section once the service is expanded', async () => {
    const onAddRoute = vi.fn();
    const { expand } = renderCard({}, { showManagementActions: true, onAddRoute });

    // Routes are only listed once expanded, so the control lives there too.
    expect(screen.queryByRole('button', { name: 'Add Route' })).not.toBeInTheDocument();
    expand();

    const add = within(card()).getByRole('button', { name: 'Add Route' });
    expect(add).toBeVisible();
    expect(within(card()).getByRole('heading', { name: 'Routes' })).toBeInTheDocument();
    await userEvent.click(add);
    expect(onAddRoute).toHaveBeenCalledTimes(1);
  });

  it('does not offer Add Route where routes cannot be saved', () => {
    renderCard({}, { showManagementActions: false, onAddRoute: vi.fn() }, true);

    expect(within(card()).getByRole('heading', { name: 'Routes' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Add Route' })).not.toBeInTheDocument();
  });

  it('shows the status and response body a route was saved with', () => {
    renderCard(
      {
        routes: [
          {
            id: 'route-1',
            method: 'POST',
            path: '/api/users',
            statusCode: 201,
            responseBody: '{"created":true}',
            enabled: true,
          },
        ],
      },
      {},
      true,
    );

    const row = screen.getByText('/api/users').closest('.rounded') as HTMLElement;
    expect(within(row).getByText('201')).toBeVisible();
    expect(within(row).getByText('{"created":true}').tagName).toBe('CODE');
  });

  it('does not invent a body for a route that has none', () => {
    renderCard({}, {}, true);

    const row = screen.getByText('/api/test').closest('.rounded') as HTMLElement;
    expect(within(row).getByText('200')).toBeVisible();
    expect(row.querySelector('code')).not.toBeInTheDocument();
  });

  it('does not print a stray 0 for a route with no latency recorded', () => {
    // `latency_ms && <span>` rendered the number 0 itself. Cloud services never
    // record a latency, so every route read "0 requests0".
    renderCard(
      { routes: [{ id: 'route-1', method: 'GET', path: '/api/test', statusCode: 200, request_count: 0, latency_ms: 0 }] },
      {},
      true,
    );

    const row = screen.getByText('/api/test').closest('.rounded') as HTMLElement;
    expect(within(row).getByText(/requests/)).toHaveTextContent(/^0 requests$/);
    expect(row.textContent).not.toMatch(/requests0/);
  });

  it('still shows the average latency once one is recorded', () => {
    renderCard(
      { routes: [{ id: 'route-1', method: 'GET', path: '/api/test', statusCode: 200, request_count: 12, latency_ms: 45 }] },
      {},
      true,
    );

    expect(screen.getByText('45ms avg')).toBeVisible();
  });

  it('says so when a service has no routes yet', () => {
    renderCard({ routes: [] }, { showManagementActions: true, onAddRoute: vi.fn() }, true);

    expect(screen.getByText('No routes yet.')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Add Route' })).toBeEnabled();
  });
});
