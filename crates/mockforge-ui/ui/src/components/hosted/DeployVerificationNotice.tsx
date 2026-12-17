import { MailWarning } from 'lucide-react';
import { Button } from '../ui/button';
import { cn } from '../../utils/cn';
import {
  useDeployVerificationGate,
  type DeployVerificationGateController,
  type ResendVerificationState,
} from '@/hooks/useDeployVerificationGate';
import { verifiedOwnerGateCopy } from '@/services/verifiedOwnerGate';

interface DeployVerificationNoticeProps {
  /** Read the gate on mount. Off for surfaces that cannot deploy. */
  enabled?: boolean;
  /**
   * Spacing from what follows, e.g. `mb-3`. Applied only to the visible
   * notice, so an absent notice takes no room.
   */
  className?: string;
}

/**
 * Warning shown before the owner of a Free organization tries to deploy with
 * an unverified email (#1900), with the resend action the registry already
 * offers. Reads the gate itself on mount.
 *
 * It is shown only when the gate is known to block, which is only when the
 * reader is that owner (see `fetchDeployVerificationGate`), so it may speak to
 * them as the owner. The words come from `verifiedOwnerGate`, the one account
 * of the rule that every screen shares.
 *
 * Renders nothing unless the gate is known to block. An unreadable state must
 * never turn into either a false warning or a blocked button: the server stays
 * the authority and a rejected deploy is reported at the Deploy control.
 */
export function DeployVerificationNotice({ enabled = true, className }: DeployVerificationNoticeProps) {
  const verification = useDeployVerificationGate(enabled);
  return <Notice verification={verification} className={className} />;
}

interface DeployVerificationNoticeViewProps {
  /**
   * The gate state to show. A surface that shows the notice in more than one
   * place reads the gate once and hands the same state to each, so they can
   * never disagree.
   */
  verification: DeployVerificationGateController;
  className?: string;
}

/** The notice for gate state that is read elsewhere. See `DeployVerificationNotice`. */
export function DeployVerificationNoticeView({
  verification,
  className,
}: DeployVerificationNoticeViewProps) {
  return <Notice verification={verification} className={className} />;
}

/** Where the user's last action on the notice left things. */
function followUpLine(rechecked: boolean, resend: ResendVerificationState): string | null {
  switch (resend.phase) {
    case 'sending':
      return null;
    case 'sent':
      return 'Verification email sent. Check your inbox (and spam folder), then come back here.';
    case 'failed':
      return resend.message ?? 'Failed to resend verification email';
    case 'idle':
      // The user said the email is verified and it still is not, so say that
      // rather than leaving a click that appears to have done nothing.
      return rechecked ? 'Still not verified. Open the link in the email, then check again.' : null;
  }
}

function Notice({
  verification,
  className,
}: {
  verification: DeployVerificationGateController;
  className?: string;
}) {
  const { gate, checking, rechecked, resend } = verification;
  // The live region is always mounted so that the notice appearing in it, and
  // each resend result after that, is announced. `aria-busy` is set while the
  // gate is being read, so assistive tech waits for the answer.
  if (gate.status !== 'blocked') {
    return <div role="status" aria-label="Deploy verification" aria-busy={checking || undefined} />;
  }

  const followUp = followUpLine(rechecked, resend);
  return (
    <div
      role="status"
      aria-label="Deploy verification"
      data-testid="deploy-verification-notice"
      className={cn(
        'rounded-lg border border-amber-200 bg-amber-50 p-4 text-amber-900 dark:border-amber-800 dark:bg-amber-900/20 dark:text-amber-100',
        className,
      )}
    >
      <div className="flex items-start gap-2 text-sm font-semibold">
        <MailWarning className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
        <span>{verifiedOwnerGateCopy.ownerTitle}</span>
      </div>
      <p className="mt-1 text-sm text-amber-800 dark:text-amber-300">
        {verifiedOwnerGateCopy.ownerNotice}
        {gate.email ? (
          <>
            {' '}
            The verification link goes to <span className="font-mono">{gate.email}</span>.
          </>
        ) : null}
      </p>
      <div className="mt-3 flex flex-wrap items-center gap-2">
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={resend.phase === 'sending'}
          onClick={() => void verification.sendVerificationEmail()}
        >
          {resend.phase === 'sending' ? 'Sending…' : 'Resend verification email'}
        </Button>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          disabled={checking}
          onClick={() => void verification.recheck()}
        >
          {checking ? 'Checking…' : "I've verified my email"}
        </Button>
      </div>
      {followUp && <p className="mt-2 text-sm text-amber-800 dark:text-amber-300">{followUp}</p>}
    </div>
  );
}
