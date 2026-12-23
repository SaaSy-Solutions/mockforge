import { useState } from 'react';
import { Alert, Button } from '@mui/material';
import { confirmAction } from '@/components/ui/ConfirmationDialog';
import { getAuthToken } from '@/services/tokenStorage';
import { CLOUD_DOCS_URL } from '@/utils/docsLinks';

interface AuthNotEnforcedNoticeProps {
  deployment: {
    id: string;
    name: string;
    status: string;
    enforce_auth?: boolean;
    /** `null` when the registry holds no copy of the spec to read. */
    spec_declares_security?: boolean | null;
  };
  /** The details have room to mention a mock whose spec could not be read. */
  includeUnknown?: boolean;
  /**
   * The registry accepted the change: `active` when it applied in place,
   * `deploying` when the mock is redeploying.
   */
  onEnforced: (status: 'active' | 'deploying') => void;
}

/**
 * What turning auth on does. A mock the registry holds a current copy of the
 * spec for keeps serving that copy; any other mock restarts and loads its
 * spec from the source again.
 */
export function turnOnAuthMessage(deployment: AuthNotEnforcedNoticeProps['deployment']): string {
  const rejects = 'Calls without the credentials declared in the spec will get HTTP 401.';
  if (deployment.spec_declares_security == null) {
    return 'Turn on auth and redeploy this mock? It restarts and loads its spec again from its URL or upload, '
      + `so any change to the spec since the last deploy takes effect too. ${rejects}`;
  }
  if (deployment.status === 'active') {
    return `Turn on auth for this mock? It takes effect right away and keeps serving the spec it has now. ${rejects}`;
  }
  return `Turn on auth and redeploy this mock from the spec it last deployed? ${rejects}`;
}

/**
 * Says that a mock ignores the credentials its spec declares, and turns the
 * check on. Mocks made before the setting existed have it off, which looks
 * like broken auth to their owner.
 */
export function AuthNotEnforcedNotice({ deployment, includeUnknown = false, onEnforced }: AuthNotEnforcedNoticeProps) {
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const declared = deployment.spec_declares_security;
  const unknown = includeUnknown && declared === null;
  if (deployment.enforce_auth !== false || !(declared || unknown)) return null;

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
      onEnforced(body?.status === 'active' ? 'active' : 'deploying');
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Auth could not be turned on');
    } finally {
      setSaving(false);
    }
  };

  return (
    <Alert severity="warning" sx={{ my: 1, maxWidth: 560 }}>
      <div>
        {unknown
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
          {saving ? 'Turning on…' : 'Turn on auth'}
        </Button>
        <a href={`${CLOUD_DOCS_URL}#auth-enforcement`} target="_blank" rel="noopener noreferrer" className="text-xs underline">
          Learn more
        </a>
      </div>
      {!canRedeploy && <div className="mt-1 text-xs">Available once the mock is active.</div>}
      {error && <div role="alert" className="mt-1 text-xs">{error}</div>}
    </Alert>
  );
}
