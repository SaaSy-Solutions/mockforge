import { useState } from 'react';
import { Alert, Button } from '@mui/material';
import { confirmAction } from '@/components/ui/ConfirmationDialog';
import { getAuthToken } from '@/services/tokenStorage';
import { CLOUD_DOCS_URL } from '@/utils/docsLinks';
import { turnOnAuthMessage } from './turnOnAuthMessage';

interface AuthNotEnforcedNoticeProps {
  deployment: {
    id: string;
    name: string;
    status: string;
    enforce_auth?: boolean;
    /** `null` when the registry holds no copy of the spec to read. */
    spec_declares_security?: boolean | null;
    /** False when auth is on but the spec declares no scheme to require. */
    auth_effective?: boolean;
    /** With auth on, spec operations still served without credentials. */
    public_operation_count?: number;
  };
  /** The details have room to mention a mock whose spec could not be read. */
  includeUnknown?: boolean;
  /**
   * The details and the deploy dialog have room to say what auth that is on
   * leaves reachable without credentials (#1981).
   */
  includeCoverage?: boolean;
  /**
   * The registry accepted the change: `active` when it applied in place,
   * `deploying` when the mock is redeploying. Only the not-enforced notice
   * offers that change.
   */
  onEnforced?: (status: 'active' | 'deploying') => void;
}

/** What auth that is on leaves reachable without credentials, if anything. */
function authCoverageMessage(deployment: AuthNotEnforcedNoticeProps['deployment']): string | null {
  if (deployment.enforce_auth !== true) return null;
  // No scheme means nothing is required at all, so a count would be moot.
  if (deployment.auth_effective === false) {
    return 'Authentication is on, but this mock defines no security scheme, so it is publicly reachable. '
      + 'Add a scheme to protect it.';
  }
  const open = deployment.public_operation_count ?? 0;
  if (open <= 0) return null;
  return open === 1
    ? '1 operation your spec marks public is still reachable without credentials.'
    : `${open} operations your spec marks public are still reachable without credentials.`;
}


/**
 * Says that a mock ignores the credentials its spec declares, and turns the
 * check on. Mocks made before the setting existed have it off, which looks
 * like broken auth to their owner.
 */
export function AuthNotEnforcedNotice({
  deployment,
  includeUnknown = false,
  includeCoverage = false,
  onEnforced,
}: AuthNotEnforcedNoticeProps) {
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const declared = deployment.spec_declares_security;
  const unknown = includeUnknown && declared === null;
  // The registry stores enforce_auth before the redeploy that applies it. If
  // that redeploy is still running or failed, an isolated mock's previous
  // machine keeps serving, possibly without the check, so "on" is unconfirmed.
  const unconfirmed = deployment.enforce_auth === true
    && (deployment.status === 'failed' || deployment.status === 'deploying');
  const coverage = includeCoverage && !unconfirmed ? authCoverageMessage(deployment) : null;
  if (coverage) {
    return (
      <Alert severity="warning" sx={{ my: 1, maxWidth: 560 }}>
        <div>{coverage}</div>
        <a href={`${CLOUD_DOCS_URL}#auth-enforcement`} target="_blank" rel="noopener noreferrer" className="text-xs underline">
          Learn more
        </a>
      </Alert>
    );
  }
  if (!(deployment.enforce_auth === false || unconfirmed) || !(declared || unknown)) return null;

  // The registry only redeploys a mock in one of these states.
  const canRedeploy = deployment.status === 'active' || deployment.status === 'failed';

  const turnOn = async () => {
    if (!await confirmAction(turnOnAuthMessage(deployment))) return;
    setSaving(true);
    setError(null);
    try {
      const response = await fetch(`/api/v1/hosted-mocks/${encodeURIComponent(deployment.id)}/redeploy`, {
        credentials: 'include',
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${getAuthToken() ?? ''}` },
        body: JSON.stringify({ enforce_auth: true }),
      });
      if (!response.ok) {
        const body = await response.json().catch(() => null);
        throw new Error(typeof body?.error === 'string' ? body.error : `Auth could not be turned on (HTTP ${response.status})`);
      }
      const body = await response.json().catch(() => null);
      onEnforced?.(body?.status === 'active' ? 'active' : 'deploying');
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Auth could not be turned on');
    } finally {
      setSaving(false);
    }
  };

  return (
    <Alert severity="warning" sx={{ my: 1, maxWidth: 560 }}>
      <div>
        {unconfirmed
          ? `Auth is on in this mock's settings, but it is not confirmed while the mock is ${deployment.status}. `
            + 'If this deploy turned auth on, the copy still running may accept calls without credentials.'
          : unknown
            ? 'Auth is not enforced on this mock. If its spec declares credentials, calls without them are accepted.'
            : 'Auth from your spec is not enforced on this mock'}
      </div>
      <div className="mt-1 flex flex-wrap items-center gap-3">
        <Button
          size="small"
          variant="outlined"
          onClick={turnOn}
          disabled={saving || !canRedeploy}
          aria-label={`Turn on auth for ${deployment.name}`}
        >
          {saving ? 'Turning on…' : unconfirmed ? 'Redeploy with auth' : 'Turn on auth'}
        </Button>
        <a href={`${CLOUD_DOCS_URL}#auth-enforcement`} target="_blank" rel="noopener noreferrer" className="text-xs underline">
          Learn more
        </a>
      </div>
      {!canRedeploy && (
        <div className="mt-1 text-xs">
          {deployment.status === 'deploying' ? 'Available once the deploy finishes.' : 'Available once the mock is active.'}
        </div>
      )}
      {error && <div role="alert" className="mt-1 text-xs">{error}</div>}
    </Alert>
  );
}
