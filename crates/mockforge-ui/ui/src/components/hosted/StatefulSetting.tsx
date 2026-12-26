import { useState } from 'react';
import { Alert, Checkbox, FormControlLabel, Typography } from '@mui/material';
import { getAuthToken } from '@/services/tokenStorage';

interface StatefulSettingProps {
  deployment: { id: string; status: string; stateful?: boolean };
  /** Called with the stored value after the registry accepts the change. */
  onChanged?: (stateful: boolean, status: 'active' | 'deploying') => void;
}

/**
 * Turn stateful CRUD on or off for a deployed mock. Mocks created before the
 * setting existed had no way to opt in short of deleting and recreating
 * them, which loses their URL, request log and override rules.
 */
export function StatefulSetting({ deployment, onChanged }: StatefulSettingProps) {
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const enabled = deployment.stateful === true;
  // The registry only changes settings of a mock in one of these states.
  const canChange = deployment.status === 'active' || deployment.status === 'failed';

  const change = async (next: boolean) => {
    setSaving(true);
    setError(null);
    try {
      const response = await fetch(`/api/v1/hosted-mocks/${encodeURIComponent(deployment.id)}/redeploy`, {
        credentials: 'include',
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${getAuthToken() ?? ''}` },
        body: JSON.stringify({ stateful: next }),
      });
      const body = await response.json().catch(() => null);
      if (!response.ok) {
        throw new Error(typeof body?.error === 'string' ? body.error : `The setting could not be changed (HTTP ${response.status})`);
      }
      onChanged?.(next, body?.status === 'active' ? 'active' : 'deploying');
    } catch (err) {
      setError(err instanceof Error ? err.message : 'The setting could not be changed');
    } finally {
      setSaving(false);
    }
  };

  return (
    <div>
      <FormControlLabel
        control={<Checkbox checked={enabled} disabled={saving || !canChange}
          onChange={(event) => void change(event.target.checked)} />}
        label="Keep state between requests (CRUD)"
      />
      <Typography variant="caption" color="text.secondary" component="p" sx={{ mb: 1 }}>
        {enabled
          ? 'POST stores an item, a repeated id returns 409, GET reads it back or returns 404. Override rules do not apply to these calls.'
          : 'Off: every call gets a response generated from the spec, and nothing is remembered between calls.'}
      </Typography>
      {error && <Alert severity="error" sx={{ mb: 1 }}>{error}</Alert>}
    </div>
  );
}
