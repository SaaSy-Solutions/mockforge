/**
 * Deploy verification gate: client-side read of the registry's
 * verified-owner check (#1900).
 *
 * `handlers/entitlements.rs::require_verified_free_owner` rejects a hosted
 * deploy, and the restart of a stopped one, when the organization's
 * *effective* plan is Free and the organization **owner** has not verified
 * their email. The gate is correct. Until now nothing told the user before
 * they pressed Deploy, so they filled in the whole form to be told afterwards.
 *
 * This resolves the gate's inputs from state the API already exposes, so the
 * UI can warn ahead of the request:
 *
 *   GET /api/v1/users/me               the caller's own `is_verified`, plus
 *                                      `default_org_id`: the org a header-less
 *                                      deploy resolves to
 *   GET /api/v1/organizations/{id}     that org's `owner_id`
 *   GET /api/v1/billing/subscription   the org's plan and Stripe status
 *
 * Only the caller's own verification flag is exposed. A member cannot read
 * the owner's, so for anyone who is not the owner the answer is
 * `undetermined` and the server's response stays the only authority.
 */
import { fetchJsonWithErrorBody } from './api/client';

export type DeployVerificationGate =
  /** The server will reject the deploy until the owner verifies their email. */
  | { status: 'blocked'; email: string }
  /** The verification gate will not reject the deploy. */
  | { status: 'passing' }
  /** Not knowable from here. The server's response is the only authority. */
  | { status: 'undetermined' };

/** Stripe statuses under which a paid plan keeps its paid entitlements. */
const PAID_STATUSES = ['none', 'active', 'trialing', 'past_due'];

/**
 * Mirror of `resolve_effective_plan` deciding only whether the org is downgraded
 * to Free. A Free org always is. A paid org is trusted while its subscription is
 * active, trialing or absent (assigned administratively), and downgraded once it
 * is canceled, unpaid or incomplete.
 *
 * `past_due` is read as still paid: the server keeps it for a 24h grace window
 * and the timestamp that ends the window is not exposed. Reading it the other
 * way would warn a paying customer that they are blocked.
 */
export function isEffectivelyFreePlan(plan: string, status: string): boolean {
  if (plan === 'free') return true;
  // Older registry builds reported "no subscription" as `free`.
  const effective = status === 'free' ? 'none' : status;
  return !PAID_STATUSES.includes(effective);
}

interface MeResponse {
  user_id: string;
  email: string;
  is_verified: boolean;
  default_org_id?: string | null;
}

interface OrganizationResponse {
  owner_id: string;
}

/** The two fields of GET /api/v1/billing/subscription the gate depends on. */
interface SubscriptionResponse {
  plan: string;
  status: string;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

async function read<T extends object>(url: string, resource: string): Promise<T> {
  const data: unknown = await fetchJsonWithErrorBody(url, { credentials: 'include' });
  if (!isRecord(data)) {
    throw new Error(`Could not read the ${resource}`);
  }
  return data as T;
}

/**
 * Decide whether the verified-owner gate will reject a deploy for the signed-in
 * user. Rejects when the state cannot be read; callers should soft-fail to
 * `undetermined` and leave the verdict to the server.
 */
export async function fetchDeployVerificationGate(): Promise<DeployVerificationGate> {
  const me = await read<MeResponse>('/api/v1/users/me', 'account profile');
  if (typeof me.is_verified !== 'boolean' || typeof me.user_id !== 'string') {
    throw new Error('Could not read the account profile');
  }
  if (me.is_verified) return { status: 'passing' };

  // No org to deploy into, so the verified-owner gate is not what stops this user.
  if (!me.default_org_id) return { status: 'undetermined' };

  const org = await read<OrganizationResponse>(
    `/api/v1/organizations/${encodeURIComponent(me.default_org_id)}`,
    'organization',
  );
  if (typeof org.owner_id !== 'string') {
    throw new Error('Could not read the organization');
  }
  if (org.owner_id !== me.user_id) return { status: 'undetermined' };

  const subscription = await read<SubscriptionResponse>(
    '/api/v1/billing/subscription',
    'subscription',
  );
  if (typeof subscription.plan !== 'string' || typeof subscription.status !== 'string') {
    throw new Error('Could not read the subscription');
  }
  if (!isEffectivelyFreePlan(subscription.plan, subscription.status)) {
    return { status: 'passing' };
  }
  return { status: 'blocked', email: typeof me.email === 'string' ? me.email : '' };
}
