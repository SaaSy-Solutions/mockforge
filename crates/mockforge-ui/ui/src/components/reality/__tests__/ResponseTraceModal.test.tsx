import { render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ResponseTraceModal } from '../ResponseTraceModal';
import { normalizeTrace } from '../normalizeTrace';

const cloud = vi.hoisted(() => ({ on: true }));
vi.mock('../../../utils/cloudMode', () => ({ isCloudMode: () => cloud.on }));

function answer(body: unknown) {
  vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify(body), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  })));
}

function open() {
  render(<ResponseTraceModal requestId="42" open onOpenChange={() => {}} />);
}

describe('ResponseTraceModal', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    cloud.on = true;
  });

  // The cloud app answered every /__mockforge/ call with `data: {}`. The modal
  // read that as a trace and threw on `response_selection_mode.toLowerCase()`,
  // and the error boundary replaced the Logs page with "Something went wrong".
  it('shows "no trace recorded" for the empty object the cloud app answered', async () => {
    answer({ success: true, data: {} });
    open();
    expect(await screen.findByText('No trace recorded for this request.')).toBeInTheDocument();
    expect(screen.getByText(/Hosted mocks log each request/)).toBeInTheDocument();
  });

  it('shows "no trace recorded" when the server has no trace for the request', async () => {
    cloud.on = false;
    answer({ success: true, data: null });
    open();
    expect(await screen.findByText('No trace recorded for this request.')).toBeInTheDocument();
    expect(screen.getByText(/tracing may not be enabled/)).toBeInTheDocument();
  });

  it('renders a recorded trace, including one with fields left out', async () => {
    cloud.on = false;
    answer({
      success: true,
      data: JSON.stringify({
        response_selection_mode: 'Scenario',
        rules_executed: [{ name: 'auth-check', rule_type: 'hook', condition_matched: true }],
        schema_validation_diff: [{ path: 'id', expected: 'string', found: 'number' }],
      }),
    });
    open();
    expect(await screen.findByText('Scenario-Based')).toBeInTheDocument();
    expect(screen.getByText('auth-check')).toBeInTheDocument();
    expect(screen.getByText('Found 1 validation issue')).toBeInTheDocument();
  });
});

describe('normalizeTrace', () => {
  it('reads anything without a selection mode as no trace', () => {
    expect(normalizeTrace(undefined)).toBeNull();
    expect(normalizeTrace({})).toBeNull();
    expect(normalizeTrace([])).toBeNull();
    expect(normalizeTrace('not json')).toBeNull();
  });

  it('fills the lists a trace left out', () => {
    expect(normalizeTrace({ response_selection_mode: 'first' })).toMatchObject({
      persona_graph_nodes: [],
      rules_executed: [],
      template_expansions: [],
      metadata: {},
    });
  });
});
