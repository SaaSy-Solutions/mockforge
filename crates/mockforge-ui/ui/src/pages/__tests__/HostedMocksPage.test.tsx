import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router-dom';
import { HostedMocksPage } from '../HostedMocksPage';
import { ConfirmationDialog } from '../../components/ui/ConfirmationDialog';
import { I18nProvider } from '../../i18n/I18nProvider';
import { verifiedOwnerGateCopy } from '@/services/verifiedOwnerGate';
import { WorkspaceListResponseSchema } from '@/schemas/api';
import { useWorkspaceStore } from '../../stores/useWorkspaceStore';

vi.mock('../../services/tokenStorage', () => ({ getAuthToken: () => 'synthetic-test-token' }));

async function openDeployDialog() {
  render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);
  await userEvent.click(await screen.findByRole('button', { name: 'Deploy Mock' }));
  return screen.getByRole('dialog');
}

describe('Hosted mock deployment form', () => {
  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
    vi.mocked(fetch).mockImplementation(async (url) => new Response(JSON.stringify(
      url === '/api/v1/hosted-mocks/capabilities'
        ? { paid: false, plugins: true, protocols_beyond_http: false }
        : url === '/api/v1/billing/subscription'
          ? { plan: 'free' }
          : []
    ), { status: 200 }));
  });

  it('shows unavailable hosted mock capabilities and disables extra protocols', async () => {
    const dialog = await openDeployDialog();
    expect(screen.queryByText(/Paid hosted mocks are not available yet/)).not.toBeInTheDocument();
    expect(within(dialog).getByRole('button', { name: /gRPC/ })).toHaveAttribute('disabled');
  });

  it('selects HTTP and keeps non-HTTP protocols unselectable even when the capability claims support', async () => {
    vi.mocked(fetch).mockImplementation(async (url) => new Response(JSON.stringify(
      url === '/api/v1/hosted-mocks/capabilities'
        ? { paid: true, plugins: true, protocols_beyond_http: true }
        : url === '/api/v1/billing/subscription'
          ? { plan: 'team' }
          : []
    ), { status: 200 }));
    const dialog = await openDeployDialog();

    const http = within(dialog).getByRole('button', { name: 'HTTP' });
    expect(http).toHaveAttribute('aria-pressed', 'true');

    for (const label of ['gRPC', 'SMTP', 'MQTT', 'Kafka', 'AMQP', 'Raw TCP']) {
      const option = within(dialog).getByRole('button', { name: new RegExp(label) });
      expect(option).toHaveAttribute('disabled');
      expect(option).toHaveAttribute('aria-disabled', 'true');
      expect(option).toHaveAttribute('aria-pressed', 'false');
      expect(option).toHaveTextContent('Coming soon');
    }

    const grpc = within(dialog).getByRole('button', { name: /gRPC/ });
    await userEvent.click(grpc);
    expect(grpc).toHaveAttribute('aria-pressed', 'false');
    expect(http).toHaveAttribute('aria-pressed', 'true');

    await userEvent.type(within(dialog).getByLabelText(/^Name/), 'Petstore');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Deploy' }));
    await waitFor(() => expect(fetch).toHaveBeenCalledWith(
      '/api/v1/hosted-mocks',
      expect.objectContaining({ method: 'POST' }),
    ));
    const create = vi.mocked(fetch).mock.calls.find(([url, init]) =>
      url === '/api/v1/hosted-mocks' && init?.method === 'POST',
    );
    expect(JSON.parse(String(create?.[1]?.body)).enabled_protocols).toEqual(['http']);
  });

  it('requires spec-declared API credentials by default and allows opting out', async () => {
    const dialog = await openDeployDialog();
    const auth = within(dialog).getByRole('checkbox', { name: 'Require the API credentials declared in the spec' });
    expect(auth).toBeChecked();
    await userEvent.click(auth);
    expect(auth).not.toBeChecked();
  });

  it('does not show a paid capability banner when only Fly protocols are unavailable', async () => {
    vi.mocked(fetch).mockImplementation(async (url) => new Response(JSON.stringify(
      url === '/api/v1/hosted-mocks/capabilities'
        ? { paid: false, plugins: true, protocols_beyond_http: true }
        : url === '/api/v1/billing/subscription'
          ? { plan: 'pro' }
          : []
    ), { status: 200 }));
    await openDeployDialog();
    expect(screen.queryByText(/Paid hosted mocks are not available yet/)).not.toBeInTheDocument();
  });

  it('does not show the paid capability banner when capabilities fail to load', async () => {
    vi.mocked(fetch).mockImplementation(async (url) => new Response(JSON.stringify(
      url === '/api/v1/billing/subscription' ? { plan: 'pro' } : []
    ), { status: url === '/api/v1/hosted-mocks/capabilities' ? 500 : 200 }));
    await openDeployDialog();
    expect(screen.queryByText(/Paid hosted mocks are not available yet/)).not.toBeInTheDocument();
  });

  it('exposes deployment column headers to assistive technology', async () => {
    render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);
    for (const name of ['Name', 'Status', 'Health', 'URL', 'Created', 'Actions']) {
      expect(await screen.findByRole('columnheader', { name })).toHaveAttribute('scope', 'col');
    }
  });

  it('opens the spec picker with a native keyboard-accessible button', async () => {
    const dialog = await openDeployDialog();
    const upload = within(dialog).getByRole('button', { name: 'Upload' });
    const input = dialog.querySelector<HTMLInputElement>('input[type="file"]')!;
    const picker = vi.spyOn(input, 'click').mockImplementation(() => {});
    expect(upload.tagName).toBe('BUTTON');
    expect(upload).toHaveAttribute('type', 'button');
    expect(upload.contains(input)).toBe(false);
    upload.focus();
    await userEvent.keyboard('{Enter}');
    await userEvent.keyboard(' ');
    expect(picker).toHaveBeenCalledTimes(2);
    expect(fetch).not.toHaveBeenCalledWith('/api/v1/hosted-mocks/specs/upload', expect.anything());
  });

  it('prevents opening another picker during upload and recovers after failure', async () => {
    const dialog = await openDeployDialog();
    const input = dialog.querySelector<HTMLInputElement>('input[type="file"]')!;
    const file = new File(['{}'], 'spec.json', { type: 'application/json' });
    let finish!: (response: Response) => void;
    vi.mocked(fetch).mockImplementation(async (url) => {
      if (url === '/api/v1/hosted-mocks/specs/upload') {
        return new Promise<Response>((resolve) => { finish = resolve; });
      }
      return new Response(JSON.stringify([]), { status: 200 });
    });
    fireEvent.change(input, { target: { files: [file] } });
    const upload = await within(dialog).findByRole('button', { name: 'Uploading…' });
    expect(upload).toBeDisabled();
    const picker = vi.spyOn(input, 'click').mockImplementation(() => {});
    await userEvent.click(upload);
    expect(picker).not.toHaveBeenCalled();
    expect(input.value).toBe('');
    finish(new Response(JSON.stringify({ error: 'Spec could not be stored' }), { status: 500 }));
    await waitFor(() => expect(within(dialog).getByRole('button', { name: 'Upload' })).toBeEnabled());
    expect(await within(dialog).findByText('Spec could not be stored')).toBeVisible();
  });

  it('exposes the project and region selects with their labels and preserves a changed region', async () => {
    const dialog = await openDeployDialog();
    expect(within(dialog).getByRole('combobox', { name: 'Project (optional)' })).toBeVisible();
    const region = within(dialog).getByRole('combobox', { name: 'Region' });
    expect(region).toHaveValue('iad');
    await userEvent.selectOptions(region, 'lhr');
    expect(region).toHaveValue('lhr');
    expect(within(region).getAllByRole('option')).toHaveLength(12);
  });
});

// The registry's verified-owner gate (handlers/entitlements.rs) rejects a
// Free-plan deploy until the organization owner's email is verified (#1900).
// How that verdict is read from the API is covered by
// services/__tests__/deployVerificationGate.test.ts; here it is a stub, so
// these tests are about where the page puts the warning and the refusal.
const gate = vi.hoisted(() => ({ read: vi.fn() }));
vi.mock('@/services/deployVerificationGate', () => ({ fetchDeployVerificationGate: gate.read }));

// The deploy dialog's workspace picker reads the workspace list through the
// API client, which holds the original `fetch`, so it is answered here rather
// than through the global stub.
const api = vi.hoisted(() => ({ request: vi.fn() }));
vi.mock('@/services/api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/services/api/client')>()),
  fetchJsonWithErrorBody: api.request,
}));

/** What GET /api/v1/workspaces lists for the organization. */
const WORKSPACES = WorkspaceListResponseSchema.parse([
  { id: 'workspace-payments', name: 'Payments', is_active: true },
  { id: 'workspace-orders', name: 'Orders' },
]);

/** What the registry answers when its verified-owner gate refuses a deploy. */
const GATE_REFUSAL =
  "Validation failed: Verify the organization owner's email before using Free platform-funded resources";
const GATE_REFUSED = { body: { error: GATE_REFUSAL, error_code: 'VALIDATION_FAILED', status: 400 }, status: 400 };
/** Any other refusal, which is shown as the registry worded it. */
const SLUG_REFUSAL = "Invalid request: A deployment with slug 'petstore' already exists";
const SLUG_REFUSED = { body: { error: SLUG_REFUSAL, error_code: 'INVALID_REQUEST', status: 400 }, status: 400 };
const BLOCKED = { status: 'blocked', email: 'dana@example.com' };

beforeEach(() => {
  gate.read.mockReset();
  // Nothing is known about the gate unless a test says otherwise.
  gate.read.mockResolvedValue({ status: 'undetermined' });
  // No workspace is known either.
  api.request.mockReset();
  api.request.mockResolvedValue([]);
  useWorkspaceStore.setState({
    workspaces: [],
    activeWorkspace: null,
    loading: false,
    error: null,
    loadWorkspaces: vi.fn().mockResolvedValue(undefined),
  });
});

/** Answer the page's own requests. A `status` of 400 or more is a refusal. */
function respondWith(reply: (url: string, init?: RequestInit) => { body: unknown; status?: number }) {
  vi.mocked(fetch).mockImplementation(async (url, init) => {
    const { body, status = 200 } = reply(String(url), init);
    return new Response(JSON.stringify(body), { status });
  });
}

/** Wait until every verification notice on the page has finished reading the gate. */
async function verificationSettled() {
  await waitFor(() => {
    for (const region of screen.getAllByRole('status', { name: 'Deploy verification' })) {
      expect(region).not.toHaveAttribute('aria-busy');
    }
  });
}

describe('Hosted mock deploy gate', () => {
  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
    vi.mocked(fetch).mockImplementation(async (url) => new Response(JSON.stringify(
      url === '/api/v1/hosted-mocks/capabilities'
        ? { paid: false, plugins: true, protocols_beyond_http: false }
        : url === '/api/v1/billing/subscription'
          ? { plan: 'free' }
          : []
    ), { status: 200 }));
  });

  it('shows a rejected deploy at the Deploy control and nowhere else', async () => {
    respondWith((url, init) => (url === '/api/v1/hosted-mocks' && init?.method === 'POST' ? SLUG_REFUSED : { body: [] }));
    const dialog = await openDeployDialog();
    await userEvent.type(within(dialog).getByLabelText(/^Name/), 'Petstore');

    await userEvent.click(within(dialog).getByRole('button', { name: 'Deploy' }));

    const controls = within(dialog).getByRole('group', { name: 'Deploy actions' });
    expect(await within(controls).findByRole('alert')).toHaveTextContent(SLUG_REFUSAL);
    // The explanation sits with the control that was pressed.
    expect(within(controls).getByRole('button', { name: 'Deploy' })).toBeEnabled();
    // It is not repeated above the form, and not put on the page behind the dialog.
    expect(screen.getAllByRole('alert').filter((alert) => alert.textContent?.includes(SLUG_REFUSAL))).toHaveLength(1);
    // The dialog stays open with everything that was typed.
    expect(within(dialog).getByLabelText(/^Name/)).toHaveValue('Petstore');
  });

  // A member of a Free organization gets no warning ahead of time (only the
  // owner's own verification flag is exposed), so this refusal is the first
  // they hear of the gate. The registry states it in one line for whoever is
  // signed in; the page says it in full, from the one account of the rule.
  it('explains the gate refusal in full without telling a member to verify an email that is not theirs', async () => {
    respondWith((url, init) => (url === '/api/v1/hosted-mocks' && init?.method === 'POST' ? GATE_REFUSED : { body: [] }));
    const dialog = await openDeployDialog();
    await userEvent.type(within(dialog).getByLabelText(/^Name/), 'Petstore');

    await userEvent.click(within(dialog).getByRole('button', { name: 'Deploy' }));

    const controls = within(dialog).getByRole('group', { name: 'Deploy actions' });
    const alert = await within(controls).findByRole('alert');
    expect(alert).toHaveTextContent(verifiedOwnerGateCopy.refusal);
    expect(alert).not.toHaveTextContent(/\byour email\b/);
    expect(alert).toHaveTextContent('deploy a hosted mock');
    expect(alert).toHaveTextContent('platform AI');
    expect(alert).toHaveTextContent(/upgrade/);
    // The registry's line alone is not repeated next to the full account.
    expect(alert).not.toHaveTextContent(GATE_REFUSAL);
    expect(within(controls).getByRole('button', { name: 'Deploy' })).toBeEnabled();
    expect(within(dialog).getByLabelText(/^Name/)).toHaveValue('Petstore');
  });

  it('shows every refused deploy at the control, including one the form itself rejects', async () => {
    // Invalid JSON is caught before any request is made.
    respondWith(() => ({ body: [] }));
    const dialog = await openDeployDialog();
    const config = within(dialog).getByLabelText(/Configuration \(JSON\)/);
    fireEvent.change(config, { target: { value: '{not json' } });
    await userEvent.type(within(dialog).getByLabelText(/^Name/), 'Petstore');

    await userEvent.click(within(dialog).getByRole('button', { name: 'Deploy' }));

    const controls = within(dialog).getByRole('group', { name: 'Deploy actions' });
    expect(await within(controls).findByRole('alert')).toHaveTextContent('Invalid JSON in config field');
    expect(
      screen.getAllByRole('alert').filter((alert) => alert.textContent?.includes('Invalid JSON')),
    ).toHaveLength(1);
    expect(fetch).not.toHaveBeenCalledWith('/api/v1/hosted-mocks', expect.objectContaining({ method: 'POST' }));
  });

  it('keeps the Deploy and Cancel buttons in reach when a refusal makes the action area taller', async () => {
    // jsdom has no scrollIntoView, and which element is asked to scroll is the
    // whole point, so record the element it is called on.
    const scrolled: Element[] = [];
    const original = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollIntoView');
    Object.defineProperty(Element.prototype, 'scrollIntoView', {
      configurable: true,
      value(this: Element, options?: unknown) {
        scrolled.push(this);
        void options;
      },
    });
    try {
      respondWith((url, init) => (url === '/api/v1/hosted-mocks' && init?.method === 'POST' ? SLUG_REFUSED : { body: [] }));
      const dialog = await openDeployDialog();
      await userEvent.type(within(dialog).getByLabelText(/^Name/), 'Petstore');
      expect(scrolled).toHaveLength(0);

      await userEvent.click(within(dialog).getByRole('button', { name: 'Deploy' }));

      const controls = within(dialog).getByRole('group', { name: 'Deploy actions' });
      expect(await within(controls).findByRole('alert')).toHaveTextContent(SLUG_REFUSAL);
      expect(scrolled).toHaveLength(1);
      // The element brought into view holds the explanation and both buttons.
      expect(scrolled[0]).toContainElement(within(controls).getByRole('alert'));
      expect(scrolled[0]).toContainElement(within(controls).getByRole('button', { name: 'Deploy' }));
      expect(scrolled[0]).toContainElement(within(controls).getByRole('button', { name: 'Cancel' }));
    } finally {
      if (original) Object.defineProperty(Element.prototype, 'scrollIntoView', original);
      else delete (Element.prototype as { scrollIntoView?: unknown }).scrollIntoView;
    }
  });

  it('does not carry a refused deploy into the next visit of the dialog', async () => {
    respondWith((url, init) => (url === '/api/v1/hosted-mocks' && init?.method === 'POST' ? SLUG_REFUSED : { body: [] }));
    const dialog = await openDeployDialog();
    await userEvent.type(within(dialog).getByLabelText(/^Name/), 'Petstore');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Deploy' }));
    expect(await within(dialog).findByText(SLUG_REFUSAL)).toBeVisible();

    await userEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await userEvent.click(await screen.findByRole('button', { name: 'Deploy Mock' }));

    expect(screen.queryByText(SLUG_REFUSAL)).not.toBeInTheDocument();
  });

  it('warns on the page, before the deploy dialog is opened, that the owner email is unverified', async () => {
    gate.read.mockResolvedValue(BLOCKED);
    render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);

    expect(await screen.findByText('Verify your email before deploying')).toBeVisible();
    expect(screen.getByText('dana@example.com')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Resend verification email' })).toBeEnabled();
  });

  it('repeats the warning inside the deploy dialog and resends the verification email', async () => {
    gate.read.mockResolvedValue(BLOCKED);
    respondWith((url, init) => {
      if (url === '/api/v1/auth/verify-email/resend' && init?.method === 'POST') {
        return { body: { success: true, message: 'Verification email sent. Please check your inbox.' } };
      }
      if (url === '/api/v1/hosted-mocks/capabilities') {
        return { body: { paid: false, plugins: true, protocols_beyond_http: false } };
      }
      return { body: [] };
    });
    const dialog = await openDeployDialog();
    expect(await within(dialog).findByText('Verify your email before deploying')).toBeVisible();

    await userEvent.click(within(dialog).getByRole('button', { name: 'Resend verification email' }));

    expect(await within(dialog).findByText(/Verification email sent/)).toBeVisible();
    expect(fetch).toHaveBeenCalledWith('/api/v1/auth/verify-email/resend', expect.objectContaining({
      method: 'POST', credentials: 'include',
      headers: expect.objectContaining({ Authorization: 'Bearer synthetic-test-token' }),
    }));
  });

  it('reads the gate again when the deploy dialog opens', async () => {
    gate.read.mockResolvedValue(BLOCKED);
    await openDeployDialog();
    await screen.findAllByText('Verify your email before deploying');

    // Once for the page, once more because the dialog opened: the user may have
    // verified their email in another tab since the page was loaded.
    expect(gate.read).toHaveBeenCalledTimes(2);
  });

  it('does not say the email is still unverified just because the dialog was opened', async () => {
    // Found in a real browser: re-reading the gate on open went through the
    // "I've verified my email" path, so the notice accused the user of a
    // re-check they never asked for.
    gate.read.mockResolvedValue(BLOCKED);

    const dialog = await openDeployDialog();
    await within(dialog).findByText('Verify your email before deploying');
    await verificationSettled();

    expect(screen.queryByText(/Still not verified/)).not.toBeInTheDocument();
  });

  it('clears the warning on the page and in the dialog together once the email is verified', async () => {
    gate.read.mockResolvedValue(BLOCKED);
    const dialog = await openDeployDialog();
    const notices = await screen.findAllByText('Verify your email before deploying');
    expect(notices).toHaveLength(2);

    // Verified in another tab; the user says so from inside the dialog.
    gate.read.mockResolvedValue({ status: 'passing' });
    await userEvent.click(within(dialog).getByRole('button', { name: "I've verified my email" }));

    await waitFor(() =>
      expect(screen.queryByText('Verify your email before deploying')).not.toBeInTheDocument(),
    );
    expect(screen.queryByRole('button', { name: 'Resend verification email' })).not.toBeInTheDocument();
  });

  it('shows no warning when the gate is passing', async () => {
    gate.read.mockResolvedValue({ status: 'passing' });
    await openDeployDialog();

    await verificationSettled();
    expect(screen.queryByText('Verify your email before deploying')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Resend verification email' })).not.toBeInTheDocument();
  });

  it('shows no warning while the gate cannot be determined, leaving the verdict to the server', async () => {
    gate.read.mockRejectedValue(new Error('Access denied'));
    await openDeployDialog();

    await verificationSettled();
    expect(screen.queryByText('Verify your email before deploying')).not.toBeInTheDocument();
  });
});

// The workspace picker in the deploy dialog (#1905). What the picker sent was
// never dropped on its way to the registry: the registry stored it. What the
// dialog ignored is the workspace the user already had. It opened on
// "No workspace" while another workspace was current across the app, so a
// mock deployed without touching the picker landed outside that workspace.
describe('Hosted mock deploy workspace', () => {
  const [PAYMENTS, ORDERS] = WORKSPACES;

  /** Make a workspace current across the app: these are listed, and one is active. */
  function currentWorkspace(listed: typeof WORKSPACES = WORKSPACES, active: typeof PAYMENTS = PAYMENTS) {
    useWorkspaceStore.setState({ workspaces: listed, activeWorkspace: active, loading: false, error: null });
  }

  /** Open the deploy dialog with a workspace list, and wait for its picker to load. */
  async function openDeployDialogIn(listed: typeof WORKSPACES = WORKSPACES, active: typeof PAYMENTS = PAYMENTS) {
    api.request.mockResolvedValue(listed);
    currentWorkspace(listed, active);
    const dialog = await openDeployDialog();
    const picker = within(dialog).getByRole('combobox', { name: /Workspace/ });
    await waitFor(() => expect(picker).toBeEnabled());
    return { dialog, picker };
  }

  /** The body of every deploy request the page has sent so far. */
  function deployRequests(): Array<Record<string, unknown>> {
    return vi.mocked(fetch).mock.calls
      .filter(([url, init]) => url === '/api/v1/hosted-mocks' && init?.method === 'POST')
      .map(([, init]) => JSON.parse(String(init!.body)) as Record<string, unknown>);
  }

  /** Press Deploy and return the body of the request it sent. */
  async function deploy(dialog: HTMLElement) {
    const before = deployRequests().length;
    await userEvent.type(within(dialog).getByLabelText(/^Name/), 'Petstore');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Deploy' }));
    await waitFor(() => expect(deployRequests()).toHaveLength(before + 1));
    return deployRequests().at(-1)!;
  }

  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
    respondWith(() => ({ body: [] }));
  });

  it('starts in the workspace that is current across the app, and deploys into it', async () => {
    const { dialog, picker } = await openDeployDialogIn();

    expect(picker).toHaveValue(PAYMENTS.id);
    expect(screen.getByRole('option', { name: 'Payments' })).toBeInTheDocument();
    expect((await deploy(dialog)).workspace_id).toBe(PAYMENTS.id);
  });

  it('sends the workspace chosen in the picker, not the current one', async () => {
    const { dialog, picker } = await openDeployDialogIn();

    await userEvent.selectOptions(picker, ORDERS.id);

    expect((await deploy(dialog)).workspace_id).toBe(ORDERS.id);
  });

  it('opens preselected from a service and sends its service id', async () => {
    respondWith(() => ({ body: [] }));
    render(
      <MemoryRouter initialEntries={['/hosted-mocks?service_id=service-1&service_name=User%20API']}>
        <I18nProvider><HostedMocksPage /></I18nProvider>
      </MemoryRouter>,
    );

    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText(/built from service User API/)).toBeVisible();
    expect(within(dialog).getByLabelText(/^Name/)).toHaveValue('User API');

    const before = deployRequests().length;
    await userEvent.click(within(dialog).getByRole('button', { name: 'Deploy' }));
    await waitFor(() => expect(deployRequests()).toHaveLength(before + 1));
    expect(deployRequests().at(-1)).toMatchObject({ service_id: 'service-1', name: 'User API' });
  });

  it('sends auth enforcement enabled by default and respects opting out', async () => {
    const { dialog } = await openDeployDialogIn();
    expect((await deploy(dialog)).enforce_auth).toBe(true);

    await userEvent.click(await screen.findByRole('button', { name: 'Deploy Mock' }));
    const secondDialog = screen.getByRole('dialog');
    await userEvent.click(within(secondDialog).getByRole('checkbox', {
      name: 'Require the API credentials declared in the spec',
    }));
    expect((await deploy(secondDialog)).enforce_auth).toBe(false);
  });

  it('sends stateful off by default and on when the CRUD state box is ticked', async () => {
    const { dialog } = await openDeployDialogIn();
    expect((await deploy(dialog)).stateful).toBe(false);

    await userEvent.click(await screen.findByRole('button', { name: 'Deploy Mock' }));
    const secondDialog = screen.getByRole('dialog');
    await userEvent.click(within(secondDialog).getByRole('checkbox', {
      name: 'Keep state between requests (CRUD)',
    }));
    expect((await deploy(secondDialog)).stateful).toBe(true);
  });

  it('keeps "No workspace" when that is what was chosen', async () => {
    const { dialog, picker } = await openDeployDialogIn();

    await userEvent.selectOptions(picker, '');

    expect(await deploy(dialog)).not.toHaveProperty('workspace_id');
  });

  it('carries the chosen workspace through the rest of the form to the request', async () => {
    const { dialog, picker } = await openDeployDialogIn();

    await userEvent.selectOptions(picker, ORDERS.id);
    fireEvent.change(within(dialog).getByLabelText(/^Description/), { target: { value: 'Pet store API' } });
    await userEvent.selectOptions(within(dialog).getByRole('combobox', { name: 'Region' }), 'lhr');
    fireEvent.change(within(dialog).getByLabelText(/Configuration \(JSON\)/), { target: { value: '{"services":[]}' } });

    expect(picker).toHaveValue(ORDERS.id);
    const body = await deploy(dialog);
    expect(body.workspace_id).toBe(ORDERS.id);
    expect(body.region).toBe('lhr');
    expect(body.description).toBe('Pet store API');
  });

  it('applies the current workspace when it arrives after the dialog is open', async () => {
    // The dialog opens before the workspace list has been read.
    api.request.mockResolvedValue(WORKSPACES);
    const dialog = await openDeployDialog();
    const picker = within(dialog).getByRole('combobox', { name: /Workspace/ });
    await waitFor(() => expect(picker).toBeEnabled());
    expect(picker).toHaveValue('');

    // The list arrives: Payments is the active workspace.
    currentWorkspace();

    await waitFor(() => expect(picker).toHaveValue(PAYMENTS.id));
    expect((await deploy(dialog)).workspace_id).toBe(PAYMENTS.id);
  });

  it('does not let a current workspace that arrives late replace a choice already made', async () => {
    api.request.mockResolvedValue(WORKSPACES);
    const dialog = await openDeployDialog();
    const picker = within(dialog).getByRole('combobox', { name: /Workspace/ });
    await waitFor(() => expect(picker).toBeEnabled());

    await userEvent.selectOptions(picker, ORDERS.id);
    currentWorkspace();

    expect(picker).toHaveValue(ORDERS.id);
    expect((await deploy(dialog)).workspace_id).toBe(ORDERS.id);
  });

  it('does not start in a workspace the registry no longer lists', async () => {
    // The browser remembers an active workspace that has since been deleted.
    const gone = { ...PAYMENTS, id: 'workspace-gone', name: 'Gone' };

    const { picker } = await openDeployDialogIn([ORDERS], gone);

    expect(picker).toHaveValue('');
  });

  it('reads the workspace list when the dialog opens without one', async () => {
    const loadWorkspaces = vi.fn().mockResolvedValue(undefined);
    useWorkspaceStore.setState({ workspaces: [], activeWorkspace: null, loadWorkspaces });

    await openDeployDialog();

    expect(loadWorkspaces).toHaveBeenCalledTimes(1);
  });

  it('starts the next deploy in the current workspace again', async () => {
    const { dialog, picker } = await openDeployDialogIn();
    await userEvent.selectOptions(picker, ORDERS.id);
    expect((await deploy(dialog)).workspace_id).toBe(ORDERS.id);
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());

    await userEvent.click(await screen.findByRole('button', { name: 'Deploy Mock' }));

    const reopened = screen.getByRole('dialog');
    const pickerAgain = within(reopened).getByRole('combobox', { name: /Workspace/ });
    await waitFor(() => expect(pickerAgain).toBeEnabled());
    expect(pickerAgain).toHaveValue(PAYMENTS.id);
    expect((await deploy(reopened)).workspace_id).toBe(PAYMENTS.id);
  });
});

// The deployments list shows a running mock's address, with a copy button
// (#1906). The URL column used to hold an "Explore" button and never the
// address itself, so there was nowhere to read or copy it from.
describe('Hosted mock address in the deployments list', () => {
  const ADDRESS = 'https://mockforge-1a2b3c4d-petstore.mocks.example.test';

  function mock(overrides: Record<string, unknown> = {}) {
    return {
      id: 'dep-1',
      org_id: 'org-1',
      name: 'Petstore',
      slug: 'petstore',
      status: 'active',
      health_status: 'healthy',
      deployment_url: ADDRESS,
      region: 'iad',
      instance_type: 'shared-cpu-1x',
      enabled_protocols: ['http'],
      created_at: '2026-12-17T12:00:00Z',
      updated_at: '2026-12-17T12:00:00Z',
      ...overrides,
    };
  }

  /** List these deployments, starting signed in with no workspaces. */
  async function listDeploymentsWith(...deployments: ReturnType<typeof mock>[]) {
    respondWith((url, init) => ({ body: init?.method === 'POST' ? [] : url === '/api/v1/hosted-mocks' ? deployments : [] }));
    render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);
    const row = (await screen.findByText('Petstore')).closest('tr');
    if (!row) throw new Error('the deployment has no row');
    return { row, within: within(row) };
  }

  function clipboard() {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.assign(navigator, { clipboard: { writeText } });
    return writeText;
  }

  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
  });

  it('shows the address of a running mock, in full, with a copy button', async () => {
    const { within: row } = await listDeploymentsWith(mock());

    const address = row.getByText(ADDRESS);
    expect(address).toBeVisible();
    expect(address).toHaveAttribute('title', ADDRESS);
    expect(row.getByRole('button', { name: 'Copy mock URL for Petstore' })).toBeEnabled();
    // The way in to the mock's API explorer is still there.
    expect(row.getByRole('button', { name: 'Explore' })).toBeEnabled();
  });

  it('puts that address on the clipboard and says so', async () => {
    const writeText = clipboard();
    const { within: row } = await listDeploymentsWith(mock());
    const copy = row.getByRole('button', { name: 'Copy mock URL for Petstore' });

    await userEvent.click(copy);

    expect(writeText).toHaveBeenCalledWith(ADDRESS);
    expect(copy).toHaveAttribute('title', 'Copied');
    expect(await row.findByText('Mock URL for Petstore copied')).toBeInTheDocument();
  });

  it('names the copy button for its own row', async () => {
    const { row } = await listDeploymentsWith(
      mock({ id: 'dep-2', name: 'Orders', slug: 'orders', deployment_url: 'https://mockforge-1a2b3c4d-orders.mocks.example.test' }),
      mock(),
    );
    const rows = screen.getByText('Orders').closest('tr')!;
    expect(within(rows).getByRole('button', { name: 'Copy mock URL for Orders' })).toBeInTheDocument();
    expect(within(row).getByRole('button', { name: 'Copy mock URL for Petstore' })).toBeInTheDocument();
  });

  it.each(['pending', 'deploying', 'stopped', 'failed', 'deleting'])(
    'does not offer the address of a mock that is %s',
    async (status) => {
      const { within: row } = await listDeploymentsWith(mock({ status }));

      expect(row.queryByText(ADDRESS)).not.toBeInTheDocument();
      expect(row.queryByRole('button', { name: /^Copy mock URL/ })).not.toBeInTheDocument();
    },
  );

  it('still says so when a running mock has no address yet', async () => {
    const { within: row } = await listDeploymentsWith(mock({ deployment_url: undefined }));

    expect(row.getByText('Not available')).toBeVisible();
    expect(row.queryByRole('button', { name: /^Copy mock URL/ })).not.toBeInTheDocument();
  });
});

// #1907 reported a pop-up blocker on the deploy click. The Deploy control
// opens no window: no window.open, no link, no form. So there is nothing a
// blocker can stop and nothing the deploy depends on. What a deploy produces
// is shown on the page instead: the mock's row, with its address once it is
// running. These pin that with the blocker off and with it on.
describe('Hosted mock deploy and pop-up blockers', () => {
  const ADDRESS = 'https://mockforge-1a2b3c4d-petstore.mocks.example.test';
  const CREATED = {
    id: 'dep-1',
    org_id: 'org-1',
    name: 'Petstore',
    slug: 'petstore',
    status: 'active',
    health_status: 'healthy',
    deployment_url: ADDRESS,
    region: 'iad',
    instance_type: 'shared-cpu-1x',
    enabled_protocols: ['http'],
    created_at: '2026-12-17T12:00:00Z',
    updated_at: '2026-12-17T12:00:00Z',
  };

  /**
   * Deploy with the browser's `window.open` watched. `allowed` is whether it
   * would hand back a window; a blocker makes it answer `null`.
   */
  async function deployWithPopups(allowed: boolean) {
    const open = vi.spyOn(window, 'open').mockImplementation(() =>
      allowed ? ({ closed: false, close: () => undefined } as unknown as WindowProxy) : null,
    );
    const anchorClick = vi.spyOn(HTMLAnchorElement.prototype, 'click');
    const formSubmit = vi.spyOn(HTMLFormElement.prototype, 'submit');
    respondWith((url, init) => ({ body: init?.method === 'POST' ? CREATED : url === '/api/v1/hosted-mocks' ? [CREATED] : [] }));

    const dialog = await openDeployDialog();
    await userEvent.type(within(dialog).getByLabelText(/^Name/), 'Petstore');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Deploy' }));

    return { open, anchorClick, formSubmit };
  }

  function deployRequests() {
    return vi.mocked(fetch).mock.calls.filter(([url, init]) => url === '/api/v1/hosted-mocks' && init?.method === 'POST');
  }

  afterEach(() => {
    vi.restoreAllMocks();
  });

  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
  });

  it.each([
    [true, 'allowed'],
    [false, 'blocked'],
  ])('deploys with pop-ups %s without opening one', async (allowed) => {
    const { open, anchorClick, formSubmit } = await deployWithPopups(allowed);

    // The deploy itself went through: one request, and the list was read again.
    await waitFor(() => expect(screen.getByText(ADDRESS)).toBeVisible());
    expect(deployRequests()).toHaveLength(1);
    expect(JSON.parse(String(deployRequests()[0][1]!.body)).name).toBe('Petstore');
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();

    expect(open).not.toHaveBeenCalled();
    expect(anchorClick).not.toHaveBeenCalled();
    expect(formSubmit).not.toHaveBeenCalled();
  });

  it('shows the new mock\'s address on its row, so there is nothing that needs a new window', async () => {
    await deployWithPopups(false);

    const row = screen.getByText('Petstore').closest('tr')!;
    expect(within(row).getByText(ADDRESS)).toBeVisible();
    expect(within(row).getByRole('button', { name: 'Copy mock URL for Petstore' })).toBeEnabled();
  });
});


// A hosted mock created from a service keeps a visible link back to that
// service. When the service's routes have changed since the deploy, the row
// says so and offers the service-backed redeploy (#1926).
describe('Hosted mock service link', () => {
  const LINKED = {
    id: 'dep-service',
    org_id: 'org-1',
    name: 'Users hosted',
    slug: 'users-hosted',
    status: 'active',
    health_status: 'healthy',
    deployment_url: 'https://users.mocks.example.test',
    region: 'iad',
    instance_type: 'shared-cpu-1x',
    enabled_protocols: ['http'],
    service_id: 'service-1',
    service_name: 'User API',
    service_out_of_date: true,
    created_at: '2026-12-17T12:00:00Z',
    updated_at: '2026-12-17T12:00:00Z',
  };

  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
    respondWith((url) => ({ body: url === '/api/v1/hosted-mocks' ? [LINKED] : [] }));
  });

  it('links back to the service and shows the out-of-date badge', async () => {
    render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);
    const row = (await screen.findByText('Users hosted')).closest('tr')!;

    expect(within(row).getByRole('link', { name: 'From service User API' })).toHaveAttribute(
      'href',
      '/services#service-service-1',
    );
    expect(within(row).getByText('Out of date')).toBeVisible();
    expect(within(row).getByRole('button', { name: 'Redeploy from service' })).toBeEnabled();
  });
});


// Inbound webhook signing secrets are managed per hosted mock (#1925). The
// list only ever exposes their names; a value is written with a password
// input and never read back.
describe('Hosted mock webhook secrets', () => {
  const DEPLOYMENT = {
    id: 'dep-1',
    org_id: 'org-1',
    name: 'Petstore',
    slug: 'petstore',
    status: 'active',
    health_status: 'healthy',
    deployment_url: 'https://petstore.mocks.example.test',
    region: 'iad',
    instance_type: 'shared-cpu-1x',
    enabled_protocols: ['http'],
    created_at: '2026-12-17T12:00:00Z',
    updated_at: '2026-12-17T12:00:00Z',
  };
  const secretsUrl = `/api/v1/hosted-mocks/${DEPLOYMENT.id}/webhook-secrets`;

  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
    vi.stubGlobal('EventSource', class {
      onopen: (() => void) | null = null;
      onerror: ((event: Event) => void) | null = null;
      addEventListener = vi.fn();
      close = vi.fn();
    });
    respondWith((url, init) => {
      if (url === '/api/v1/hosted-mocks') return { body: [DEPLOYMENT] };
      if (url === secretsUrl && init?.method === 'PUT') {
        return { body: { name: 'github', updated_at: '2026-12-20T12:00:00Z' } };
      }
      if (url === secretsUrl) {
        return { body: [{ name: 'github', updated_at: '2026-12-20T12:00:00Z' }] };
      }
      return { body: [] };
    });
  });

  it('sets a secret from a password input without offering its value back', async () => {
    render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);
    await userEvent.click(await screen.findByRole('button', { name: 'View details for Petstore' }));
    const dialog = await screen.findByRole('dialog');

    expect(await within(dialog).findByText('Webhook secrets')).toBeVisible();
    expect(within(dialog).getByText('github')).toBeVisible();
    const name = within(dialog).getByLabelText('Secret name');
    const value = within(dialog).getByLabelText('Secret value');
    expect(value).toHaveAttribute('type', 'password');

    await userEvent.clear(name);
    await userEvent.type(name, 'github');
    await userEvent.type(value, 'whsec_test_value');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Set' }));

    const write = await waitFor(() => {
      const call = vi.mocked(fetch).mock.calls.find(([url, init]) =>
        url === `${secretsUrl}/github` && init?.method === 'PUT',
      );
      expect(call).toBeDefined();
      return call!;
    });
    expect(JSON.parse(String(write[1]?.body))).toEqual({ secret: 'whsec_test_value' });
    expect(within(dialog).queryByDisplayValue('whsec_test_value')).not.toBeInTheDocument();
  });
});

describe('Hosted mock validation overlay', () => {
  const DEPLOYMENT = {
    id: 'dep-overlay-1',
    org_id: 'org-1',
    name: 'Claims API',
    slug: 'claims-api',
    status: 'active',
    health_status: 'healthy',
    deployment_url: 'https://claims.mocks.example.test',
    region: 'iad',
    instance_type: 'shared-cpu-1x',
    enabled_protocols: ['http'],
    created_at: '2026-12-17T12:00:00Z',
    updated_at: '2026-12-17T12:00:00Z',
  };
  const overlayUrl = `/api/v1/hosted-mocks/${DEPLOYMENT.id}/validation-overlay`;
  const storedEntry = {
    schema: 'Claim',
    property: 'status',
    add_enum: ['delinquent', 'retired'],
  };

  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
    vi.stubGlobal('EventSource', class {
      onopen: (() => void) | null = null;
      onerror: ((event: Event) => void) | null = null;
      addEventListener = vi.fn();
      close = vi.fn();
    });
    respondWith((url, init) => {
      if (url === '/api/v1/hosted-mocks') return { body: [DEPLOYMENT] };
      if (url === overlayUrl && init?.method === 'PUT') return { body: [storedEntry] };
      if (url === overlayUrl) return { body: [] };
      return { body: [] };
    });
  });

  it('adds an entry through the replacement PUT', async () => {
    render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);
    await userEvent.click(await screen.findByRole('button', { name: 'View details for Claims API' }));
    const dialog = await screen.findByRole('dialog');

    expect(await within(dialog).findByText('Allowed extra values')).toBeVisible();
    expect(within(dialog).getByText('No extra values allowed.')).toBeVisible();
    await userEvent.type(within(dialog).getByLabelText('Schema'), 'Claim');
    await userEvent.type(within(dialog).getByLabelText('Property'), 'status');
    await userEvent.type(within(dialog).getByLabelText('Extra enum values'), 'delinquent, retired');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Add' }));

    const write = await waitFor(() => {
      const call = vi.mocked(fetch).mock.calls.find(([url, init]) =>
        url === overlayUrl && init?.method === 'PUT',
      );
      expect(call).toBeDefined();
      return call!;
    });
    expect(JSON.parse(String(write[1]?.body))).toEqual([storedEntry]);
    expect(await within(dialog).findByText('Claim.status')).toBeVisible();
    expect(within(dialog).getByText('Extra enum values: delinquent, retired')).toBeVisible();
    expect(
      within(dialog).getByRole('button', { name: 'Remove allowed extra values for Claim.status' }),
    ).toBeEnabled();
  });
});


describe('Hosted mock outbound webhook simulation', () => {
  const DEPLOYMENT = {
    id: 'dep-sim-1',
    org_id: 'org-1',
    name: 'Petstore',
    slug: 'petstore',
    status: 'active',
    health_status: 'healthy',
    deployment_url: 'https://petstore.mocks.example.test',
    region: 'iad',
    instance_type: 'shared-cpu-1x',
    enabled_protocols: ['http'],
    created_at: '2026-12-17T12:00:00Z',
    updated_at: '2026-12-17T12:00:00Z',
  };
  const secretsUrl = `/api/v1/hosted-mocks/${DEPLOYMENT.id}/webhook-secrets`;
  const simulationsUrl = `/api/v1/hosted-mocks/${DEPLOYMENT.id}/webhook-simulations`;

  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
    vi.stubGlobal('EventSource', class {
      onopen: (() => void) | null = null;
      onerror: ((event: Event) => void) | null = null;
      addEventListener = vi.fn();
      close = vi.fn();
    });
    respondWith((url, init) => {
      if (url === '/api/v1/hosted-mocks') return { body: [DEPLOYMENT] };
      if (url === secretsUrl) return { body: [{ name: 'github', updated_at: '2026-12-20T12:00:00Z' }] };
      if (url === simulationsUrl && init?.method === 'POST') {
        return { body: [{ event_type: 'push', status: 202, error: null, duration_ms: 12 }] };
      }
      return { body: [] };
    });
  });

  it('sends an ordered event sequence and shows the delivery results', async () => {
    render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);
    await userEvent.click(await screen.findByRole('button', { name: 'View details for Petstore' }));
    const details = await screen.findByRole('dialog');
    await userEvent.click(await within(details).findByRole('button', { name: 'Send test webhooks' }));
    const dialog = (await screen.findAllByRole('dialog')).at(-1)!;

    await userEvent.type(within(dialog).getByRole('textbox', { name: /Target URL/ }), 'https://receiver.example.test/hooks/github');
    await userEvent.selectOptions(within(dialog).getByRole('combobox', { name: 'Secret (optional)' }), 'github');
    await userEvent.type(within(dialog).getByRole('textbox', { name: 'Event type' }), 'push');
    const payload = within(dialog).getByRole('textbox', { name: 'Payload (JSON)' });
    fireEvent.change(payload, { target: { value: '{"ref":"refs/heads/main"}' } });
    await userEvent.click(within(dialog).getByRole('button', { name: 'Send' }));

    const write = await waitFor(() => {
      const call = vi.mocked(fetch).mock.calls.find(([url, init]) =>
        url === simulationsUrl && init?.method === 'POST',
      );
      expect(call).toBeDefined();
      return call!;
    });
    expect(JSON.parse(String(write[1]?.body))).toEqual({
      target_url: 'https://receiver.example.test/hooks/github',
      provider: 'github',
      secret_name: 'github',
      events: [
        { event_type: 'push', payload: { ref: 'refs/heads/main' } },
      ],
    });
    expect(await within(dialog).findByRole('table', { name: 'Webhook simulation results' })).toBeVisible();
    expect(within(dialog).getByText('202')).toBeVisible();
    expect(within(dialog).getByText('12 ms')).toBeVisible();
  });
});

// #1941: a mock showed as "active" and "unhealthy" at the same time, and
// nothing said which to believe. The platform's own health probe had been
// refused by the organization's spent request allowance, and the checker took
// that refusal for a liveness failure. The registry now records that outcome
// as `quota_exhausted`, and the list shows the state that wins and says why.
describe('Hosted mock status and health', () => {
  const ADDRESS = 'https://meridian-claims-api.mocks.example.test';

  function mock(overrides: Record<string, unknown> = {}) {
    return {
      id: 'dep-1',
      org_id: 'org-1',
      name: 'Claims',
      slug: 'claims',
      status: 'active',
      health_status: 'healthy',
      deployment_url: ADDRESS,
      region: 'iad',
      instance_type: 'shared-cpu-1x',
      enabled_protocols: ['http'],
      created_at: '2026-12-17T12:00:00Z',
      updated_at: '2026-12-17T12:00:00Z',
      ...overrides,
    };
  }

  /** List these deployments and wait for the first one's row. */
  async function listWith(...deployments: ReturnType<typeof mock>[]) {
    respondWith((url, init) => ({
      body: init?.method === 'POST' ? [] : url === '/api/v1/hosted-mocks' ? deployments : [],
    }));
    render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);
    const row = (await screen.findByText('Claims')).closest('tr');
    if (!row) throw new Error('the deployment has no row');
    return within(row);
  }

  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
  });

  it('shows a healthy running mock as active and healthy, with nothing to explain', async () => {
    const row = await listWith(mock());

    expect(row.getByText('active')).toBeVisible();
    expect(row.getByText('healthy')).toBeVisible();
    expect(row.queryByText(/health check|request allowance/)).not.toBeInTheDocument();
  });

  it('shows a running mock that has not been checked yet as active', async () => {
    const row = await listWith(mock({ health_status: 'unknown' }));

    expect(row.getByText('active')).toBeVisible();
    expect(row.getByText('not checked yet')).toBeVisible();
  });

  it('reads a running mock that fails its health check as unhealthy, not active, and says why', async () => {
    const row = await listWith(mock({ health_status: 'unhealthy' }));

    // Health wins: being deployed does not help anyone calling the mock.
    expect(row.queryByText('active')).not.toBeInTheDocument();
    expect(row.getAllByText('unhealthy')).toHaveLength(2);
    expect(row.getByText(/deployed but failing its health check/)).toBeVisible();
    expect(row.getByText(/The Events and Logs tabs say why/)).toBeVisible();
  });

  it('reads a running mock whose organization is out of request allowance as quota exhausted, not unhealthy', async () => {
    const row = await listWith(mock({ health_status: 'quota_exhausted' }));

    expect(row.getByText('quota exhausted')).toBeVisible();
    expect(row.queryByText('active')).not.toBeInTheDocument();
    expect(row.queryByText('unhealthy')).not.toBeInTheDocument();
    expect(row.getByText('not checked')).toBeVisible();
    expect(row.getByText(/used up its request allowance/)).toBeVisible();
    expect(row.getByText(/refused with HTTP 429/)).toBeVisible();
    expect(row.getByText(/answered again when the allowance resets or the plan is upgraded/)).toBeVisible();
  });

  // A mock that is not running has no health, whatever an earlier probe found.
  it.each(['stopped', 'failed', 'deleting'])(
    'gives no health to a mock that is %s',
    async (status) => {
      const row = await listWith(mock({ status, health_status: 'unhealthy' }));

      expect(row.getByText(status)).toBeVisible();
      expect(row.getByText('not running')).toBeVisible();
      expect(row.queryByText('unhealthy')).not.toBeInTheDocument();
    },
  );

  it.each(['pending', 'deploying'])(
    'says health is not checked yet for a mock that is %s',
    async (status) => {
      const row = await listWith(mock({ status, health_status: 'healthy' }));

      expect(row.getByText(status)).toBeVisible();
      expect(row.getByText('not checked yet')).toBeVisible();
      expect(row.queryByText('healthy')).not.toBeInTheDocument();
    },
  );

  // "Deployment failed with no logs": the reason is on the row, not only in
  // the details.
  it('shows why a deployment failed on its row', async () => {
    const reason =
      'Unhealthy for more than 15 minutes: the mock answered /health/live with HTTP 503 Service Unavailable. Redeploy the mock to try again.';
    const row = await listWith(mock({ status: 'failed', health_status: 'unhealthy', error_message: reason }));

    expect(row.getByText('failed')).toBeVisible();
    expect(row.getByText(reason)).toBeVisible();
    // The reason is shown once: the row does not repeat the stale health.
    expect(row.queryByText('unhealthy')).not.toBeInTheDocument();
  });

  it('gives the details the same reading, and explains an exhausted allowance there too', async () => {
    vi.stubGlobal('EventSource', class {
      onopen: (() => void) | null = null;
      onerror: ((event: Event) => void) | null = null;
      addEventListener = vi.fn();
      close = vi.fn();
    });
    respondWith((url) => ({ body: url === '/api/v1/hosted-mocks' ? [mock({ health_status: 'quota_exhausted' })] : [] }));
    render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);

    await userEvent.click(await screen.findByRole('button', { name: 'View details for Claims' }));
    const dialog = await screen.findByRole('dialog');

    expect(await within(dialog).findByText('quota exhausted')).toBeVisible();
    expect(within(dialog).getByText('not checked')).toBeVisible();
    const notice = await within(dialog).findByText(/refused with HTTP 429/);
    expect(notice.closest('[role="alert"]')).not.toBeNull();
    expect(within(dialog).queryByText('unhealthy')).not.toBeInTheDocument();
  });
});

// Auth that is on but has no declared scheme to require protects nothing, so
// the dashboard says the mock is publicly reachable (#1981).
describe('Hosted mock auth without a security scheme', () => {
  const WARNING = 'Authentication is on, but this mock defines no security scheme, so it is publicly reachable. Add a scheme to protect it.';
  const deployment = (enforce_auth: boolean, auth_effective: boolean) => ({
    id: 'dep-auth',
    org_id: 'org-1',
    name: 'Orders',
    slug: 'orders',
    status: 'active',
    health_status: 'healthy',
    deployment_url: 'https://orders.mocks.example.test',
    region: 'iad',
    instance_type: 'shared-cpu-1x',
    enabled_protocols: ['http'],
    enforce_auth,
    auth_effective,
    created_at: '2026-12-17T12:00:00Z',
    updated_at: '2026-12-17T12:00:00Z',
  });

  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
    vi.stubGlobal('EventSource', class {
      onopen: (() => void) | null = null;
      onerror: ((event: Event) => void) | null = null;
      addEventListener = vi.fn();
      close = vi.fn();
    });
  });

  async function openDetails(enforce_auth: boolean, auth_effective: boolean) {
    respondWith((url) => ({
      body: url === '/api/v1/hosted-mocks' ? [deployment(enforce_auth, auth_effective)] : [],
    }));
    render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);
    await userEvent.click(await screen.findByRole('button', { name: 'View details for Orders' }));
    const dialog = await screen.findByRole('dialog');
    await within(dialog).findByText('Deployment URL');
    return dialog;
  }

  it('warns on the details when auth is on but not effective', async () => {
    const dialog = await openDetails(true, false);
    expect(within(dialog).getByText(WARNING)).toBeVisible();
  });

  it.each([
    ['auth is on and effective', true, true],
    ['auth is off', false, false],
    ['auth is off and a scheme exists', false, true],
  ])('does not warn on the details when %s', async (_label, enforce_auth, auth_effective) => {
    const dialog = await openDetails(enforce_auth, auth_effective);
    expect(within(dialog).queryByText(WARNING)).not.toBeInTheDocument();
  });

  it('explains beside the auth toggle what turning auth on covers', async () => {
    respondWith((url) => ({
      body: url === '/api/v1/hosted-mocks/capabilities'
        ? { paid: false, plugins: true, protocols_beyond_http: false }
        : url === '/api/v1/billing/subscription' ? { plan: 'free' } : [],
    }));
    const dialog = await openDeployDialog();
    const help = within(dialog).getByText(
      "With auth on, routes defined in your mock's config require the credentials your spec's top-level security "
      + 'asks for (or, if it sets none, any scheme the spec declares), even if the spec marks operations public. '
      + "Spec operations follow the spec's own security. "
      + "A configured GET or HEAD /health/live stays open for the platform's health probe. "
      + 'If the spec declares no security scheme, nothing is required and the dashboard warns.',
    );
    expect(help).toBeVisible();
    const toggle = within(dialog).getByRole('checkbox', { name: 'Require the API credentials declared in the spec' });
    expect(toggle).toHaveAttribute('aria-describedby', help.id);
  });

  it('flags a mock with no security scheme in the list', async () => {
    const COMPACT = 'Auth is on, but no security scheme is defined, so this mock is publicly reachable.';
    respondWith((url) => ({
      body: url === '/api/v1/hosted-mocks'
        ? [deployment(true, false), { ...deployment(true, true), id: 'dep-safe', name: 'Billing', slug: 'billing' },
          { ...deployment(true, true), id: 'dep-fly', name: 'Fleet', slug: 'fleet', auth_effective: null }]
        : [],
    }));
    render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);
    const flagged = await screen.findAllByText(COMPACT);
    expect(flagged).toHaveLength(1);
    expect(flagged[0].closest('tr')).toHaveTextContent('Orders');
  });

  it('does not claim protection on the details when coverage is unknown', async () => {
    respondWith((url) => ({
      body: url === '/api/v1/hosted-mocks'
        ? [{ ...deployment(true, true), auth_effective: null, public_operation_count: null }]
        : [],
    }));
    render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);
    await userEvent.click(await screen.findByRole('button', { name: 'View details for Orders' }));
    const dialog = await screen.findByRole('dialog');
    expect(await within(dialog).findByText(
      "Auth coverage can't be checked for this mock here. "
      + "Its configured routes require the spec's declared credentials when it runs.",
    )).toBeVisible();
    expect(within(dialog).queryByText(WARNING)).not.toBeInTheDocument();
  });

  it('counts public operations on the details when auth is on', async () => {
    respondWith((url) => ({
      body: url === '/api/v1/hosted-mocks'
        ? [{ ...deployment(true, true), public_operation_count: 2 }]
        : [],
    }));
    render(<MemoryRouter><I18nProvider><HostedMocksPage /></I18nProvider></MemoryRouter>);
    await userEvent.click(await screen.findByRole('button', { name: 'View details for Orders' }));
    const dialog = await screen.findByRole('dialog');
    expect(await within(dialog).findByText(
      '2 operations your spec marks public are still reachable without credentials.',
    )).toBeVisible();
  });

  it('warns beside the auth toggle while auth is on and no spec is given', async () => {
    respondWith((url) => ({
      body: url === '/api/v1/hosted-mocks/capabilities'
        ? { paid: false, plugins: true, protocols_beyond_http: false }
        : url === '/api/v1/billing/subscription' ? { plan: 'free' } : [],
    }));
    const dialog = await openDeployDialog();
    expect(within(dialog).getByText(WARNING)).toBeVisible();
    const spec = within(dialog).getByLabelText(/OpenAPI Spec URL/);
    await userEvent.type(spec, 'https://specs.example.test/orders.json');
    expect(within(dialog).queryByText(WARNING)).not.toBeInTheDocument();
    await userEvent.clear(spec);
    expect(within(dialog).getByText(WARNING)).toBeVisible();
    await userEvent.click(within(dialog).getByRole('checkbox', { name: 'Require the API credentials declared in the spec' }));
    expect(within(dialog).queryByText(WARNING)).not.toBeInTheDocument();
  });
});

// Mocks made before auth enforcement existed have it off, so the API key their
// spec declares is never asked for and auth looks broken.
describe('Hosted mock auth enforcement', () => {
  const NOTICE = 'Auth from your spec is not enforced on this mock';
  const REDEPLOY = '/api/v1/hosted-mocks/dep-1/redeploy';

  function mock(overrides: Record<string, unknown> = {}) {
    return {
      id: 'dep-1',
      org_id: 'org-1',
      name: 'Claims',
      slug: 'claims',
      status: 'active',
      health_status: 'healthy',
      deployment_url: 'https://claims.mocks.example.test',
      enforce_auth: false,
      spec_declares_security: true,
      created_at: '2026-12-17T12:00:00Z',
      updated_at: '2026-12-17T12:00:00Z',
      ...overrides,
    };
  }

  async function listWith(deployment: ReturnType<typeof mock>, redeploy: { body: unknown; status?: number } = { body: {} }) {
    let current = deployment;
    respondWith((url, init) => {
      if (url === REDEPLOY && init?.method === 'POST') {
        if ((redeploy.status ?? 200) < 400) current = { ...current, enforce_auth: true, status: 'deploying' };
        return redeploy;
      }
      return { body: url === '/api/v1/hosted-mocks' ? [current] : [] };
    });
    render(
      <MemoryRouter><I18nProvider><ConfirmationDialog /><HostedMocksPage /></I18nProvider></MemoryRouter>,
    );
    return within((await screen.findByText('Claims')).closest('tr')!);
  }

  const redeployCalls = () => vi.mocked(fetch).mock.calls.filter(([url]) => url === REDEPLOY);

  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
  });

  it('warns about a spec whose auth is not enforced, and turns it on', async () => {
    const row = await listWith(mock());
    expect(row.getByText(NOTICE)).toBeVisible();

    await userEvent.click(row.getByRole('button', { name: 'Turn on auth for Claims' }));
    expect(redeployCalls()).toHaveLength(0);
    await userEvent.click(await screen.findByRole('button', { name: 'Confirm' }));

    await waitFor(() => expect(screen.queryByText(NOTICE)).not.toBeInTheDocument());
    // Stored but not yet applied: the row says so until the deploy finishes.
    expect(await row.findByText(/not confirmed while the mock is deploying/)).toBeVisible();
    expect(redeployCalls()).toHaveLength(1);
    expect(JSON.parse(String(redeployCalls()[0][1]?.body))).toEqual({ enforce_auth: true });
  });

  it('keeps the warning and says why when the registry refuses', async () => {
    const row = await listWith(mock(), { body: { error: 'Permission denied' }, status: 403 });
    await userEvent.click(row.getByRole('button', { name: 'Turn on auth for Claims' }));
    await userEvent.click(await screen.findByRole('button', { name: 'Confirm' }));

    expect(await row.findByText('Permission denied')).toBeVisible();
    expect(row.getByText(NOTICE)).toBeVisible();
  });

  it('does not offer the change while the mock cannot be redeployed', async () => {
    const row = await listWith(mock({ status: 'stopped' }));
    expect(row.getByText(NOTICE)).toBeVisible();
    expect(row.getByRole('button', { name: 'Turn on auth for Claims' })).toBeDisabled();
  });

  it('warns when a redeploy that turned auth on failed', async () => {
    const row = await listWith(mock({ enforce_auth: true, status: 'failed' }));
    expect(row.getByText(/not confirmed while the mock is failed/)).toBeVisible();
    expect(row.getByRole('button', { name: 'Turn on auth for Claims' })).toBeEnabled();
  });

  it.each([
    ['auth is enforced', { enforce_auth: true }],
    ['the spec declares no security', { spec_declares_security: false }],
    ['the spec could not be read', { spec_declares_security: null }],
    ['the registry does not report it', { enforce_auth: undefined }],
  ])('shows no warning in the list when %s', async (_case, overrides) => {
    const row = await listWith(mock(overrides));
    expect(row.queryByText(/not enforced/)).not.toBeInTheDocument();
  });
});
