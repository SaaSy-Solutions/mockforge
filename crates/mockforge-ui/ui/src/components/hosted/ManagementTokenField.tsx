import { useState } from 'react';
import { KeyRound } from 'lucide-react';
import { Button } from '../ui/button';
import { CopyButton } from '../ui/CopyButton';
import { fetchManagementToken, type ManagementToken } from '@/hooks/useManagementToken';

/**
 * Reveals a hosted mock's management token. Every control-plane route on the
 * mock (`/__mockforge/*` except the docs page, chaos, time travel, recorder),
 * reads as well as writes, needs it in the X-MockForge-Management-Token
 * header; only the mocked API itself does not.
 */
export function ManagementTokenField({ deploymentId }: { deploymentId: string }) {
  const [value, setValue] = useState<ManagementToken | null>(null);
  const [error, setError] = useState<string | null>(null);

  const reveal = async () => {
    setError(null);
    try {
      setValue(await fetchManagementToken(deploymentId));
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not load the token');
    }
  };

  return (
    <div className="space-y-1">
      <p className="text-xs text-muted-foreground">Management token</p>
      {value ? (
        <div className="flex min-w-0 items-start gap-2">
          <code className="min-w-0 break-all text-sm">{value.token}</code>
          <CopyButton value={value.token} label="Copy management token"
            onCopyFailed={() => setError('Copy failed; select the token and copy it manually.')} />
        </div>
      ) : (
        <Button type="button" variant="ghost" size="sm" className="gap-2" onClick={reveal}>
          <KeyRound className="h-4 w-4" aria-hidden="true" />Reveal
        </Button>
      )}
      <p className="text-xs text-muted-foreground">
        {value
          ? `Send as ${value.header} on every request to /__mockforge/* and other MockForge control routes, reads included. Your mocked API doesn't need it.`
          : 'Needed to read or change this mock through its management API from curl or your own client.'}
      </p>
      {error && <p role="alert" className="text-xs text-destructive">{error}</p>}
    </div>
  );
}
