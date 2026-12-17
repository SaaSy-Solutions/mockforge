/**
 * @jest-environment jsdom
 *
 * Create/Edit Service dialogs: which workspace they default to, and not losing
 * a form the user typed into (#1903).
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { NewServiceDialog } from '../../services/NewServiceDialog';
import { EditServiceDialog } from '../../services/EditServiceDialog';
import { ConfirmationDialog } from '../../ui/ConfirmationDialog';
import type { WorkspaceSummary } from '../../../schemas/api';
import type { ServiceInfo } from '../../../types';

const stores = vi.hoisted(() => ({
  service: {
    createService: vi.fn(),
    updateServiceDetails: vi.fn(),
    workspaceFilter: null as string | null,
  },
  workspace: {
    workspaces: [] as WorkspaceSummary[],
    activeWorkspace: null as WorkspaceSummary | null,
    loadWorkspaces: vi.fn(),
  },
}));

vi.mock('../../../stores/useServiceStore', () => ({
  useServiceStore: (selector: (state: typeof stores.service) => unknown) => selector(stores.service),
}));
vi.mock('../../../stores/useWorkspaceStore', () => ({
  useWorkspaceStore: (selector: (state: typeof stores.workspace) => unknown) => selector(stores.workspace),
}));

const workspace = (id: string, name = id): WorkspaceSummary => ({
  id,
  name,
  is_active: false,
  created_at: '',
  updated_at: '',
  config_count: 0,
  service_count: 0,
});

const PAYMENTS = workspace('ws-payments', 'Payments');
const ORDERS = workspace('ws-orders', 'Orders');

const service: ServiceInfo = {
  id: 'svc-1',
  name: 'User Service',
  description: 'Handles sign-in',
  baseUrl: 'https://api.example.com',
  enabled: true,
  tags: ['api'],
  createdAt: '2026-12-01T00:00:00Z',
  updatedAt: '2026-12-01T00:00:00Z',
  routes: [],
  workspace_id: 'ws-orders',
};

function renderNew(open = true) {
  const onOpenChange = vi.fn();
  const view = render(
    <>
      <ConfirmationDialog />
      <NewServiceDialog open={open} onOpenChange={onOpenChange} />
    </>,
  );
  const reopen = () =>
    view.rerender(
      <>
        <ConfirmationDialog />
        <NewServiceDialog open onOpenChange={onOpenChange} />
      </>,
    );
  return { onOpenChange, reopen };
}

const NEW_QUESTION = 'Discard this new service?';
const nameField = () => screen.getByLabelText(/^Name/);
const workspaceField = () => screen.getByRole('combobox', { name: 'Workspace' });
/** The confirmation dialog currently on screen, found by its question. */
const question = (text: string) => {
  const node = screen.getByText(text);
  const dialog = node.closest('[role="dialog"]');
  if (!dialog) throw new Error('The question is not inside a dialog');
  return dialog as HTMLElement;
};

describe('NewServiceDialog workspace default', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    stores.service.workspaceFilter = null;
    stores.workspace.workspaces = [PAYMENTS, ORDERS];
    stores.workspace.activeWorkspace = PAYMENTS;
    stores.service.createService.mockResolvedValue(service);
  });

  it('defaults to the current workspace when the page is not filtered to one', () => {
    renderNew();

    expect(workspaceField()).toHaveValue('ws-payments');
    expect(screen.getByRole('option', { name: 'Payments' })).toBeInTheDocument();
  });

  it('prefers the workspace the page is filtered to over the current one', () => {
    stores.service.workspaceFilter = 'ws-orders';

    renderNew();

    expect(workspaceField()).toHaveValue('ws-orders');
  });

  it('names the current workspace while its list is still loading', () => {
    stores.workspace.workspaces = [];

    renderNew();

    expect(workspaceField()).toHaveValue('ws-payments');
    expect(screen.getByRole('option', { name: 'Payments' })).toBeInTheDocument();
  });

  it('leaves the service unassigned only when there is no current workspace', () => {
    stores.workspace.activeWorkspace = null;

    renderNew();

    expect(workspaceField()).toHaveValue('');
    expect(screen.getByRole('option', { name: 'No workspace' })).toBeInTheDocument();
  });

  it('still offers No workspace as a choice', async () => {
    renderNew();

    await userEvent.selectOptions(workspaceField(), '');

    expect(workspaceField()).toHaveValue('');
  });

  it('saves the service into the defaulted workspace', async () => {
    renderNew();

    await userEvent.type(nameField(), 'Orders');
    await userEvent.click(screen.getByRole('button', { name: 'Create Service' }));

    await waitFor(() => expect(stores.service.createService).toHaveBeenCalledTimes(1));
    expect(stores.service.createService).toHaveBeenCalledWith(
      expect.objectContaining({ name: 'Orders', workspace_id: 'ws-payments' }),
    );
  });

  it('saves the workspace the user picks instead of the default', async () => {
    renderNew();

    await userEvent.type(nameField(), 'Orders');
    await userEvent.selectOptions(workspaceField(), 'ws-orders');
    await userEvent.click(screen.getByRole('button', { name: 'Create Service' }));

    await waitFor(() =>
      expect(stores.service.createService).toHaveBeenCalledWith(
        expect.objectContaining({ workspace_id: 'ws-orders' }),
      ),
    );
  });

  it('returns to the default workspace the next time it is opened', async () => {
    const { reopen } = renderNew();
    await userEvent.selectOptions(workspaceField(), 'ws-orders');

    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    await userEvent.click(within(question(NEW_QUESTION)).getByRole('button', { name: 'Confirm' }));
    reopen();

    expect(workspaceField()).toHaveValue('ws-payments');
  });
});

describe('NewServiceDialog Escape', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    stores.service.workspaceFilter = null;
    stores.workspace.workspaces = [PAYMENTS, ORDERS];
    stores.workspace.activeWorkspace = PAYMENTS;
    stores.service.createService.mockResolvedValue(service);
  });

  it('closes a clean form on Escape without asking', async () => {
    const { onOpenChange } = renderNew();

    await userEvent.keyboard('{Escape}');

    expect(onOpenChange).toHaveBeenCalledTimes(1);
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(screen.queryByText(NEW_QUESTION)).not.toBeInTheDocument();
    // It is the parent that closes a controlled dialog, so unmount it as it would.
    expect(stores.service.createService).not.toHaveBeenCalled();
  });

  it('asks before discarding a dirty form on Escape, and keeps it when declined', async () => {
    const { onOpenChange } = renderNew();
    await userEvent.type(nameField(), 'Orders');

    await userEvent.keyboard('{Escape}');

    expect(await screen.findByText(NEW_QUESTION)).toBeVisible();
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(nameField()).toHaveValue('Orders');

    await userEvent.click(within(question(NEW_QUESTION)).getByRole('button', { name: 'Cancel' }));

    await waitFor(() => expect(screen.queryByText(NEW_QUESTION)).not.toBeInTheDocument());
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(nameField()).toHaveValue('Orders');
  });

  it('discards a dirty form on Escape once that is confirmed', async () => {
    const { onOpenChange, reopen } = renderNew();
    await userEvent.type(nameField(), 'Orders');

    await userEvent.keyboard('{Escape}');
    await screen.findByText(NEW_QUESTION);
    await userEvent.click(within(question(NEW_QUESTION)).getByRole('button', { name: 'Confirm' }));

    expect(onOpenChange).toHaveBeenCalledWith(false);
    // What was typed is gone when the dialog comes back.
    reopen();
    expect(nameField()).toHaveValue('');
  });

  it('treats a second Escape as "keep editing" rather than asking twice', async () => {
    const { onOpenChange } = renderNew();
    await userEvent.type(nameField(), 'Orders');
    await userEvent.keyboard('{Escape}');
    await screen.findByText(NEW_QUESTION);

    await userEvent.keyboard('{Escape}');

    await waitFor(() => expect(screen.queryByText(NEW_QUESTION)).not.toBeInTheDocument());
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(nameField()).toHaveValue('Orders');
  });

  it('asks as well when Cancel is pressed on a dirty form', async () => {
    const { onOpenChange } = renderNew();
    await userEvent.type(screen.getByLabelText('Description'), 'Some notes');

    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));

    expect(await screen.findByText(NEW_QUESTION)).toBeVisible();
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it('counts a form returned to how it started as clean', async () => {
    const { onOpenChange } = renderNew();
    await userEvent.type(nameField(), 'Orders');
    await userEvent.clear(nameField());
    // Choosing a different workspace is a change too, so put it back.
    await userEvent.selectOptions(workspaceField(), 'ws-orders');
    await userEvent.selectOptions(workspaceField(), 'ws-payments');

    await userEvent.keyboard('{Escape}');

    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(screen.queryByText(NEW_QUESTION)).not.toBeInTheDocument();
  });

  it('counts changing only the workspace as a dirty form', async () => {
    const { onOpenChange } = renderNew();

    await userEvent.selectOptions(workspaceField(), 'ws-orders');
    await userEvent.keyboard('{Escape}');

    expect(await screen.findByText(NEW_QUESTION)).toBeVisible();
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it('neither closes nor asks while the service is being created', async () => {
    let finish!: (value: ServiceInfo) => void;
    stores.service.createService.mockReturnValueOnce(new Promise<ServiceInfo>((resolve) => { finish = resolve; }));
    const { onOpenChange } = renderNew();
    await userEvent.type(nameField(), 'Orders');
    await userEvent.click(screen.getByRole('button', { name: 'Create Service' }));

    await userEvent.keyboard('{Escape}');

    expect(screen.queryByText(NEW_QUESTION)).not.toBeInTheDocument();
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: 'Creating...' })).toBeDisabled();
    finish(service);
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });

  it('keeps the form and shows the reason when creating fails', async () => {
    stores.service.createService.mockRejectedValue(new Error('Access denied'));
    const { onOpenChange } = renderNew();
    await userEvent.type(nameField(), 'Orders');

    await userEvent.click(screen.getByRole('button', { name: 'Create Service' }));

    expect(await screen.findByRole('alert')).toHaveTextContent('Access denied');
    expect(nameField()).toHaveValue('Orders');
    expect(onOpenChange).not.toHaveBeenCalled();
  });
});

describe('EditServiceDialog Escape', () => {
  const EDIT_QUESTION = 'Discard your changes to "User Service"?';

  beforeEach(() => {
    vi.clearAllMocks();
    stores.workspace.workspaces = [PAYMENTS, ORDERS];
    stores.service.updateServiceDetails.mockResolvedValue(undefined);
  });

  function renderEdit() {
    const onOpenChange = vi.fn();
    render(
      <>
        <ConfirmationDialog />
        <EditServiceDialog open onOpenChange={onOpenChange} service={service} />
      </>,
    );
    return onOpenChange;
  }

  it('closes an unchanged form on Escape without asking', async () => {
    const onOpenChange = renderEdit();

    await userEvent.keyboard('{Escape}');

    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(screen.queryByText(EDIT_QUESTION)).not.toBeInTheDocument();
  });

  it('asks before discarding edits on Escape, and keeps them when declined', async () => {
    const onOpenChange = renderEdit();
    const name = nameField();
    await userEvent.type(name, ' v2');

    await userEvent.keyboard('{Escape}');

    expect(await screen.findByText(EDIT_QUESTION)).toBeVisible();
    expect(onOpenChange).not.toHaveBeenCalled();
    await userEvent.click(within(question(EDIT_QUESTION)).getByRole('button', { name: 'Cancel' }));
    expect(name).toHaveValue('User Service v2');
  });

  it('discards the edits on Escape once that is confirmed', async () => {
    const onOpenChange = renderEdit();
    await userEvent.type(nameField(), ' v2');

    await userEvent.keyboard('{Escape}');
    await userEvent.click(within(question(EDIT_QUESTION)).getByRole('button', { name: 'Confirm' }));

    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(stores.service.updateServiceDetails).not.toHaveBeenCalled();
  });
});
