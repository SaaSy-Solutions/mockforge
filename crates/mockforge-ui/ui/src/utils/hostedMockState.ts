/**
 * Which of a hosted mock's two recorded states to believe (#1941).
 *
 * The registry records a lifecycle `status` and what its last health probe
 * found, `health_status`. Shown side by side they can contradict each other.
 * A mock was listed as `active` and `unhealthy` at the same time: the
 * platform's own probe had been refused because the organization's request
 * allowance was spent, and the checker read that refusal as a liveness
 * failure.
 *
 * One state has to win, and when it is not the obvious one the row says why:
 *
 * - a mock that is not running has no health, whatever an earlier probe found;
 * - a running mock that fails its health check is `unhealthy`: that it is
 *   deployed does not help anyone calling it;
 * - a running mock whose organization is out of request allowance is
 *   `quota exhausted`: the mock works, its calls are refused with HTTP 429.
 */

/** The lifecycle status, as the registry records it. */
export type HostedMockStatus =
  | 'pending'
  | 'deploying'
  | 'active'
  | 'stopped'
  | 'failed'
  | 'deleting';

/**
 * What the registry's last health probe found. `quota_exhausted` is not a
 * finding about the mock: the probe was refused by the organization's request
 * allowance before it reached the mock.
 */
export type HostedMockHealth =
  | 'healthy'
  | 'unhealthy'
  | 'unknown'
  | 'quota_exhausted';

export type HostedMockTone = 'success' | 'error' | 'warning' | 'default';

export interface HostedMockState {
  /** The state that wins. It stands in the Status column. */
  status: { label: string; tone: HostedMockTone };
  /** What the Health column says. */
  health: { label: string; tone: HostedMockTone };
  /**
   * A sentence for a state that would otherwise be misread, or that carries
   * the registry's own reason. `null` when the two labels speak for themselves.
   */
  explanation: string | null;
}

const DEPLOYING: HostedMockStatus[] = ['pending', 'deploying'];

/**
 * The state to show for a hosted mock. `statusMessage` is the registry's
 * `error_message`, which says why a deployment failed.
 */
export function hostedMockState(
  status: HostedMockStatus,
  health: HostedMockHealth,
  statusMessage?: string | null,
): HostedMockState {
  if (status !== 'active') {
    const tone: HostedMockTone =
      status === 'failed'
        ? 'error'
        : DEPLOYING.includes(status)
          ? 'warning'
          : 'default';
    return {
      status: { label: status, tone },
      health: {
        label: DEPLOYING.includes(status) ? 'not checked yet' : 'not running',
        tone: 'default',
      },
      explanation: status === 'failed' && statusMessage ? statusMessage : null,
    };
  }
  switch (health) {
    case 'healthy':
      return {
        status: { label: 'active', tone: 'success' },
        health: { label: 'healthy', tone: 'success' },
        explanation: null,
      };
    case 'unhealthy':
      return {
        status: { label: 'unhealthy', tone: 'error' },
        health: { label: 'unhealthy', tone: 'error' },
        explanation:
          'The mock is deployed but failing its health check, so calls to it may fail. ' +
          'The Events and Logs tabs say why.',
      };
    case 'quota_exhausted':
      return {
        status: { label: 'quota exhausted', tone: 'warning' },
        health: { label: 'not checked', tone: 'default' },
        explanation:
          'The mock is running, but this organization has used up its request allowance ' +
          'for the period, so calls to the mock are refused with HTTP 429. They are ' +
          'answered again when the allowance resets or the plan is upgraded.',
      };
    default:
      return {
        status: { label: 'active', tone: 'success' },
        health: { label: 'not checked yet', tone: 'default' },
        explanation: null,
      };
  }
}
