/**
 * The inbox of the webhooks the mock sends as a provider: the events of its
 * file and every sending, with what became of it.
 *
 * Self-hosted only. The routes are the mock's own, served by the admin server
 * too when the mock was started with `serve --webhooks FILE`. A mock that
 * sends no webhooks does not have them: the admin server then answers with
 * its own page, and the inbox reads that as "not playing a provider".
 */
import { authenticatedFetch } from './client';

/** An event of the file, as the inbox lists it. */
export interface WebhookEvent {
  id: string;
  title?: string;
  /** What has the provider send it: after a delay, or after a request. */
  on: { after?: string; when?: { method?: string; path?: string } };
}

/** One sending of an event, earliest last. */
export interface WebhookDelivery {
  seq: number;
  /** When the sending began, as RFC 3339. */
  at: string;
  event: string;
  attempt: number;
  /** The status the application answered with; null when nothing answered. */
  status: number | null;
  outcome: 'taken' | 'refused' | 'unreachable';
  /** What fired the event: `start`, `request`, `send` or `replay`. */
  fired_by: string;
  /** The sending a replay sent again. */
  replay_of?: number;
}

/** Reads the inbox. `null` when the mock sends no webhooks. */
async function read<T>(path: string): Promise<T | null> {
  const response = await authenticatedFetch(path);
  if (response.status === 404) return null;
  if (!response.ok) {
    if (response.status === 401) throw new Error('Authentication required');
    if (response.status === 403) throw new Error('Access denied');
    throw new Error(`HTTP error! status: ${response.status}`);
  }
  // The admin server's page stands in for a path it does not have.
  if (!(response.headers.get('content-type') ?? '').includes('application/json')) return null;
  return (await response.json()) as T;
}

async function post(path: string): Promise<void> {
  const response = await authenticatedFetch(path, { method: 'POST' });
  if (!response.ok) {
    if (response.status === 401) throw new Error('Authentication required');
    if (response.status === 403) throw new Error('Access denied');
    const error = await response
      .json()
      .catch(() => ({ error: `HTTP ${response.status}` }));
    throw new Error(error.error ?? `HTTP ${response.status}`);
  }
}

export const webhooksApi = {
  async listEvents(): Promise<WebhookEvent[] | null> {
    const events = await read<WebhookEvent[]>('/__mockforge/api/webhooks/events');
    return Array.isArray(events) ? events : null;
  },

  async listDeliveries(): Promise<WebhookDelivery[]> {
    const deliveries = await read<WebhookDelivery[]>('/__mockforge/api/webhooks/deliveries');
    return Array.isArray(deliveries) ? deliveries : [];
  },

  /** Send an event of the file now, as the provider signs it. */
  async sendEvent(id: string): Promise<void> {
    await post(`/__mockforge/api/webhooks/events/${encodeURIComponent(id)}/send`);
  },

  /** Send a sending again as it was recorded. */
  async replayDelivery(seq: number): Promise<void> {
    await post(`/__mockforge/api/webhooks/deliveries/${seq}/replay`);
  },
};
