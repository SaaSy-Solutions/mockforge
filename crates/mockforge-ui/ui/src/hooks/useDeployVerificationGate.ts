import { useCallback, useEffect, useRef, useState } from 'react';
import {
  fetchDeployVerificationGate,
  type DeployVerificationGate,
} from '@/services/deployVerificationGate';
import { authApi } from '@/services/authApi';

export type ResendPhase = 'idle' | 'sending' | 'sent' | 'failed';

export interface ResendVerificationState {
  phase: ResendPhase;
  /** The registry's reason when the email could not be sent. */
  message?: string;
}

export interface DeployVerificationGateController {
  gate: DeployVerificationGate;
  /** A read of the gate is in flight. */
  checking: boolean;
  /** The user has said the email is verified and the gate was read again. */
  rechecked: boolean;
  resend: ResendVerificationState;
  /**
   * Read the gate again without treating it as something the user asked for.
   * For a surface that re-reads when it is reopened.
   */
  refresh: () => Promise<void>;
  /**
   * The user says the email is now verified: read the gate again, and drop the
   * result of the last send so this read's answer is what gets shown.
   */
  recheck: () => Promise<void>;
  /** Send a fresh verification email to the signed-in user. */
  sendVerificationEmail: () => Promise<void>;
}

const UNDETERMINED: DeployVerificationGate = { status: 'undetermined' };

/**
 * State behind the pre-deploy verification notice.
 *
 * The gate is read on mount (when `enabled`), so mounting the notice inside a
 * dialog re-reads it each time the dialog opens. That matters because the user
 * verifies their email in another tab: the auth store's copy of `is_verified`
 * is only refreshed on sign-in, so a fresh read is what clears the notice.
 */
export function useDeployVerificationGate(enabled: boolean): DeployVerificationGateController {
  const [gate, setGate] = useState<DeployVerificationGate>(UNDETERMINED);
  const [checking, setChecking] = useState(enabled);
  const [rechecked, setRechecked] = useState(false);
  const [resend, setResend] = useState<ResendVerificationState>({ phase: 'idle' });
  // Only the newest read may write state: a slow earlier request must not
  // overwrite a later "verified" answer with a stale "unverified" one.
  const latestRequest = useRef(0);

  const refresh = useCallback(async () => {
    const request = ++latestRequest.current;
    setChecking(true);
    try {
      const next = await fetchDeployVerificationGate();
      if (request === latestRequest.current) setGate(next);
    } catch {
      if (request === latestRequest.current) setGate(UNDETERMINED);
    } finally {
      if (request === latestRequest.current) setChecking(false);
    }
  }, []);

  useEffect(() => {
    if (!enabled) return;
    void refresh();
  }, [enabled, refresh]);

  const recheck = useCallback(async () => {
    setRechecked(true);
    // The user has moved on from the last send, so its result gives way to
    // whatever this read finds. Keeping a "sent" line here made the button
    // look like it had done nothing when the email was still unverified.
    setResend({ phase: 'idle' });
    await refresh();
  }, [refresh]);

  const sendVerificationEmail = useCallback(async () => {
    setResend({ phase: 'sending' });
    try {
      const result = await authApi.resendVerificationEmail();
      // The registry answers 200 with `success: false` when the mail did not
      // go out, so the flag is checked rather than trusted.
      if (result.success === false) {
        setResend({ phase: 'failed', message: result.message });
        return;
      }
      if (/already verified/i.test(result.message)) {
        setResend({ phase: 'idle' });
        await recheck();
        return;
      }
      setResend({ phase: 'sent' });
    } catch (error) {
      setResend({
        phase: 'failed',
        message: error instanceof Error ? error.message : 'Failed to resend verification email',
      });
    }
  }, [recheck]);

  return { gate, checking, rechecked, resend, refresh, recheck, sendVerificationEmail };
}
