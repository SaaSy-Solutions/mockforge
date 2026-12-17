import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fetchDeployVerificationGate, isEffectivelyFreePlan } from '../deployVerificationGate';
import { fetchJsonWithErrorBody } from '@/services/api/client';

vi.mock('@/services/api/client', () => ({ fetchJsonWithErrorBody: vi.fn() }));

const request = vi.mocked(fetchJsonWithErrorBody);

const OWNER = 'user-owner';
const ORG = 'org-1';

const profile = (overrides: Record<string, unknown> = {}) => ({
  user_id: OWNER,
  username: 'dana',
  email: 'dana@example.com',
  is_verified: false,
  default_org_id: ORG,
  ...overrides,
});

const organization = (overrides: Record<string, unknown> = {}) => ({
  id: ORG,
  name: 'Acme',
  slug: 'acme',
  plan: 'free',
  owner_id: OWNER,
  created_at: '2026-12-01T00:00:00Z',
  ...overrides,
});

const subscription = (plan: string, status: string) => ({
  org_id: ORG,
  plan,
  status,
  billing_interval: null,
  cancel_at_period_end: false,
  current_period_start: null,
  current_period_end: null,
  usage: {
    requests: 0, requests_limit: 0, storage_bytes: 0, storage_limit_bytes: 0,
    egress_bytes: 0, egress_limit_bytes: 0, ai_tokens_used: 0, ai_tokens_limit: 0,
  },
  limits: {
    max_projects: 0, max_collaborators: 0, max_environments: 0, requests_per_30d: 0,
    storage_gb: 0, ai_tokens_per_month: 0, hosted_mocks: true, max_hosted_mocks: 1,
    max_plugins_published: 0, max_templates_published: 0, max_scenarios_published: 0,
  },
});

/** Answer each endpoint in the order the gate reads it. */
function respond(options: {
  profile?: ReturnType<typeof profile>;
  organization?: ReturnType<typeof organization>;
  subscription?: ReturnType<typeof subscription>;
} = {}) {
  request.mockImplementation(async (url) => {
    if (url === '/api/v1/users/me') return options.profile ?? profile();
    if (url === `/api/v1/organizations/${ORG}`) return options.organization ?? organization();
    if (url === '/api/v1/billing/subscription') {
      return options.subscription ?? subscription('free', 'none');
    }
    throw new Error(`unexpected request ${url}`);
  });
}

const requestedUrls = () => request.mock.calls.map(([url]) => url);

describe('isEffectivelyFreePlan', () => {
  it('treats a Free org as Free whatever Stripe reports', () => {
    expect(isEffectivelyFreePlan('free', 'none')).toBe(true);
    expect(isEffectivelyFreePlan('free', 'active')).toBe(true);
  });

  it('reads the legacy no-subscription status of older registries as paid', () => {
    expect(isEffectivelyFreePlan('pro', 'free')).toBe(false);
  });

  it('keeps a paid plan with a healthy or administratively assigned subscription', () => {
    expect(isEffectivelyFreePlan('pro', 'active')).toBe(false);
    expect(isEffectivelyFreePlan('team', 'trialing')).toBe(false);
    expect(isEffectivelyFreePlan('pro', 'none')).toBe(false);
    // past_due keeps the paid plan during the server's 24h grace window; the
    // grace timestamp is not exposed, so it is read as still paid.
    expect(isEffectivelyFreePlan('pro', 'past_due')).toBe(false);
  });

  it('downgrades a lapsed paid subscription to Free like the server does', () => {
    for (const status of ['canceled', 'unpaid', 'incomplete', 'incomplete_expired']) {
      expect(isEffectivelyFreePlan('team', status)).toBe(true);
    }
  });
});

describe('fetchDeployVerificationGate', () => {
  beforeEach(() => {
    request.mockReset();
  });

  it('reports blocked with the owner email for an unverified owner on the Free plan', async () => {
    respond();

    await expect(fetchDeployVerificationGate()).resolves.toEqual({
      status: 'blocked',
      email: 'dana@example.com',
    });
    expect(requestedUrls()).toEqual([
      '/api/v1/users/me',
      `/api/v1/organizations/${ORG}`,
      '/api/v1/billing/subscription',
    ]);
    expect(request.mock.calls[0][1]).toMatchObject({ credentials: 'include' });
  });

  it('reports passing for a verified owner without reading the org or the plan', async () => {
    respond({ profile: profile({ is_verified: true }) });

    await expect(fetchDeployVerificationGate()).resolves.toEqual({ status: 'passing' });
    expect(requestedUrls()).toEqual(['/api/v1/users/me']);
  });

  it('reports passing for an unverified owner whose org is not on the Free plan', async () => {
    respond({ subscription: subscription('pro', 'active') });

    await expect(fetchDeployVerificationGate()).resolves.toEqual({ status: 'passing' });
  });

  it('reports blocked again once a paid subscription lapses', async () => {
    respond({ subscription: subscription('pro', 'canceled') });

    await expect(fetchDeployVerificationGate()).resolves.toEqual({
      status: 'blocked',
      email: 'dana@example.com',
    });
  });

  it('leaves a member undetermined because the owner verification is not exposed', async () => {
    respond({ organization: organization({ owner_id: 'user-someone-else' }) });

    await expect(fetchDeployVerificationGate()).resolves.toEqual({ status: 'undetermined' });
    // The caller is not the owner, so the plan can no longer change the answer.
    expect(requestedUrls()).toEqual(['/api/v1/users/me', `/api/v1/organizations/${ORG}`]);
  });

  it('leaves a user without an organization undetermined', async () => {
    respond({ profile: profile({ default_org_id: null }) });

    await expect(fetchDeployVerificationGate()).resolves.toEqual({ status: 'undetermined' });
    expect(requestedUrls()).toEqual(['/api/v1/users/me']);
  });

  it('rejects when a response is not shaped like the resource it should be', async () => {
    // An older or proxying backend answering `[]` must not be read as a profile.
    request.mockResolvedValue([]);

    await expect(fetchDeployVerificationGate()).rejects.toThrow(/account profile/);
  });

  it('propagates a failed request so the caller can soft-fail', async () => {
    request.mockRejectedValue(new Error('Access denied'));

    await expect(fetchDeployVerificationGate()).rejects.toThrow('Access denied');
  });
});
