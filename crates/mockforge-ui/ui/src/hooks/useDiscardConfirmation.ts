import { useCallback, useRef } from 'react';
import { confirmAction } from '@/components/ui/ConfirmationDialog';

interface DiscardConfirmationOptions {
  /** Whether leaving now would throw away something the user typed. */
  isDirty: boolean;
  /** The question to ask before a dirty form is dropped, e.g. "Discard this new service?" */
  message: string;
  /** Close, and drop the form. Only ever called for a clean form or after a confirmed discard. */
  discard: () => void;
  /** While true, a close request is ignored entirely. Used during an in-flight submit. */
  disabled?: boolean;
}

/**
 * Close handling for a dialog whose form must not be lost to a stray Escape or
 * a click outside (#1903).
 *
 * A clean form closes as it always did. A dirty one first asks, through the
 * app's own confirmation dialog (`confirmAction`, the same one delete actions
 * use), and is dropped only when the user confirms.
 *
 * The request is safe to repeat: both dialogs listen for Escape on the
 * document, so one keypress while the question is on screen reaches this
 * dialog as well. That second request is dropped rather than asked again.
 */
export function useDiscardConfirmation({ isDirty, message, discard, disabled = false }: DiscardConfirmationOptions) {
  const asking = useRef(false);

  return useCallback(async () => {
    if (disabled || asking.current) return;
    if (!isDirty) {
      discard();
      return;
    }
    asking.current = true;
    try {
      if (await confirmAction(message)) discard();
    } finally {
      asking.current = false;
    }
  }, [isDirty, message, discard, disabled]);
}
