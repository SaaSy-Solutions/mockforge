/**
 * @jest-environment jsdom
 *
 * Services > Routes > Add Route (#1901).
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { AddRouteDialog } from '../../services/AddRouteDialog';
import { ConfirmationDialog } from '../../ui/ConfirmationDialog';
import type { RouteInfo, ServiceInfo } from '../../../types';

const store = vi.hoisted(() => ({ addRoute: vi.fn() }));

vi.mock('../../../stores/useServiceStore', () => ({
  useServiceStore: (selector: (state: typeof store) => unknown) => selector(store),
}));

const service: ServiceInfo = {
  id: 'svc-1',
  name: 'User API',
  baseUrl: '',
  enabled: true,
  tags: [],
  createdAt: '2026-12-01T00:00:00Z',
  updatedAt: '2026-12-01T00:00:00Z',
  routes: [{ id: 'r1', method: 'GET', path: '/api/users', statusCode: 200, enabled: true }],
};

const savedRoute = (overrides: Partial<RouteInfo> = {}): RouteInfo => ({
  id: 'r2',
  method: 'POST',
  path: '/api/orders',
  statusCode: 201,
  responseBody: '{"created":true}',
  enabled: true,
  ...overrides,
});

function renderDialog() {
  const onOpenChange = vi.fn();
  const tree = (open: boolean) => (
    <>
      <ConfirmationDialog />
      <AddRouteDialog open={open} onOpenChange={onOpenChange} service={service} />
    </>
  );
  const view = render(tree(true));
  return { onOpenChange, reopen: () => view.rerender(tree(true)) };
}

const methodField = () => screen.getByRole('combobox', { name: 'Method' });
const pathField = () => screen.getByLabelText(/^Path/);
const statusField = () => screen.getByLabelText('Status');
const bodyField = () => screen.getByLabelText('Response body');
const saveButton = () => screen.getByRole('button', { name: 'Add Route' });
const QUESTION = 'Discard this new route?';

/** The confirmation dialog currently on screen, found by its question. */
function question(text: string) {
  const dialog = screen.getByText(text).closest('[role="dialog"]');
  if (!dialog) throw new Error('The question is not inside a dialog');
  return dialog as HTMLElement;
}

async function fill(path: string, options: { method?: string; status?: string; body?: string } = {}) {
  if (options.method) await userEvent.selectOptions(methodField(), options.method);
  await userEvent.type(pathField(), path);
  if (options.status !== undefined && options.status !== '200') {
    await userEvent.clear(statusField());
    await userEvent.type(statusField(), options.status);
  }
  // `userEvent.type` reads `{` as the start of a key, so a JSON body is set directly.
  if (options.body) fireEvent.change(bodyField(), { target: { value: options.body } });
}

describe('AddRouteDialog', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    store.addRoute.mockResolvedValue(savedRoute());
  });

  it('names the service it adds to and starts from an empty route answering 200', () => {
    renderDialog();

    expect(screen.getByText('Add Route to User API')).toBeVisible();
    expect(methodField()).toHaveValue('GET');
    expect(pathField()).toHaveValue('');
    expect(statusField()).toHaveValue(200);
    expect(bodyField()).toHaveValue('');
    expect(saveButton()).toBeDisabled();
  });

  it('saves method, path, status and response body through the service store', async () => {
    const { onOpenChange } = renderDialog();

    await fill('/api/orders', { method: 'POST', status: '201', body: '{"created":true}' });
    await userEvent.click(saveButton());

    await waitFor(() => expect(store.addRoute).toHaveBeenCalledTimes(1));
    expect(store.addRoute).toHaveBeenCalledWith('svc-1', {
      method: 'POST',
      path: '/api/orders',
      statusCode: 201,
      responseBody: '{"created":true}',
    });
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('saves a route with nothing typed in the body as a route without a body', async () => {
    renderDialog();

    await fill('/api/health');
    await userEvent.click(saveButton());

    await waitFor(() => expect(store.addRoute).toHaveBeenCalledTimes(1));
    expect(store.addRoute).toHaveBeenCalledWith('svc-1', {
      method: 'GET',
      path: '/api/health',
      statusCode: 200,
      responseBody: undefined,
    });
  });

  it('requires a path', async () => {
    const { onOpenChange } = renderDialog();

    await userEvent.click(saveButton());

    expect(store.addRoute).not.toHaveBeenCalled();
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it('refuses a path that does not start with a slash, and points at the field', async () => {
    const { onOpenChange } = renderDialog();

    await fill('api/users');
    await userEvent.click(saveButton());

    expect(await screen.findByText('Path must start with /')).toBeVisible();
    expect(pathField()).toHaveAttribute('aria-invalid', 'true');
    expect(pathField()).toHaveFocus();
    expect(store.addRoute).not.toHaveBeenCalled();
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it.each(['abc', '42', '999', '20.5'])('refuses the status %s', async (status) => {
    renderDialog();

    await fill('/api/users', { status });
    await userEvent.click(saveButton());

    expect(await screen.findByText('Status must be a whole number from 100 to 599')).toBeVisible();
    expect(statusField()).toHaveAttribute('aria-invalid', 'true');
    expect(store.addRoute).not.toHaveBeenCalled();
  });

  it('accepts every status from 100 to 599 at the edges', async () => {
    renderDialog();

    await fill('/api/health', { status: '599' });
    await userEvent.click(saveButton());

    await waitFor(() => expect(store.addRoute).toHaveBeenCalledWith('svc-1', expect.objectContaining({ statusCode: 599 })));
  });

  it('refuses a second route with the same method and path', async () => {
    const { onOpenChange } = renderDialog();

    await fill('/api/users');
    await userEvent.click(saveButton());

    expect(await screen.findByText('A GET /api/users route already exists on this service')).toBeVisible();
    expect(store.addRoute).not.toHaveBeenCalled();
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it('allows the same path under another method', async () => {
    renderDialog();

    await fill('/api/users', { method: 'DELETE', status: '204' });
    await userEvent.click(saveButton());

    await waitFor(() => expect(store.addRoute).toHaveBeenCalledTimes(1));
    expect(store.addRoute).toHaveBeenCalledWith('svc-1', expect.objectContaining({ method: 'DELETE', statusCode: 204 }));
  });

  it('keeps what was typed and shows the reason when the save fails', async () => {
    store.addRoute.mockRejectedValue(new Error('Access denied'));
    const { onOpenChange } = renderDialog();
    await fill('/api/orders', { method: 'POST', body: '{"created":true}' });

    await userEvent.click(saveButton());

    expect(await screen.findByRole('alert')).toHaveTextContent('Access denied');
    expect(pathField()).toHaveValue('/api/orders');
    expect(bodyField()).toHaveValue('{"created":true}');
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(saveButton()).toBeEnabled();
  });

  it('saves only once while a save is in flight, and ignores Escape meanwhile', async () => {
    let finish!: (route: RouteInfo) => void;
    store.addRoute.mockReturnValueOnce(new Promise<RouteInfo>((resolve) => { finish = resolve; }));
    const { onOpenChange } = renderDialog();
    await fill('/api/orders');
    await userEvent.click(saveButton());
    await userEvent.click(screen.getByRole('button', { name: 'Saving…' }));

    expect(store.addRoute).toHaveBeenCalledTimes(1);
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByText(QUESTION)).not.toBeInTheDocument();
    expect(onOpenChange).not.toHaveBeenCalled();

    finish(savedRoute());
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });

  it('starts empty again after a route is saved', async () => {
    const { reopen } = renderDialog();
    await fill('/api/orders', { body: '{"created":true}' });
    await userEvent.click(saveButton());
    await waitFor(() => expect(store.addRoute).toHaveBeenCalledTimes(1));

    reopen();

    expect(pathField()).toHaveValue('');
    expect(bodyField()).toHaveValue('');
    expect(methodField()).toHaveValue('GET');
    expect(statusField()).toHaveValue(200);
  });

  it('closes a clean form on Escape without asking', async () => {
    const { onOpenChange } = renderDialog();

    await userEvent.keyboard('{Escape}');

    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(screen.queryByText(QUESTION)).not.toBeInTheDocument();
  });

  it('asks before discarding a dirty form on Escape, and keeps it when declined', async () => {
    const { onOpenChange } = renderDialog();
    await fill('/api/orders', { body: '{"created":true}' });

    await userEvent.keyboard('{Escape}');

    expect(await screen.findByText(QUESTION)).toBeVisible();
    expect(onOpenChange).not.toHaveBeenCalled();
    await userEvent.click(within(question(QUESTION)).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => expect(screen.queryByText(QUESTION)).not.toBeInTheDocument());
    expect(pathField()).toHaveValue('/api/orders');
    expect(bodyField()).toHaveValue('{"created":true}');
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it('discards a dirty form on Escape once that is confirmed', async () => {
    const { onOpenChange, reopen } = renderDialog();
    await fill('/api/orders');

    await userEvent.keyboard('{Escape}');
    await screen.findByText(QUESTION);
    await userEvent.click(within(question(QUESTION)).getByRole('button', { name: 'Confirm' }));

    expect(onOpenChange).toHaveBeenCalledWith(false);
    reopen();
    expect(pathField()).toHaveValue('');
  });

  it('asks as well when Cancel is pressed on a dirty form', async () => {
    const { onOpenChange } = renderDialog();
    await fill('/api/orders');

    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));

    expect(await screen.findByText(QUESTION)).toBeVisible();
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it('counts only changing the method as a dirty form', async () => {
    const { onOpenChange } = renderDialog();

    await userEvent.selectOptions(methodField(), 'DELETE');
    await userEvent.keyboard('{Escape}');

    expect(await screen.findByText(QUESTION)).toBeVisible();
    expect(onOpenChange).not.toHaveBeenCalled();
  });
});
