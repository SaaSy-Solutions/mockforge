import { useEffect, useRef, useState } from 'react';
import { Check, Copy } from 'lucide-react';
import { Button } from './button';
import { cn } from '../../utils/cn';
import { copyToClipboard } from '../../utils/curlGenerator';

interface CopyButtonProps {
  /** Put on the clipboard when pressed. */
  value: string;
  /** Names what is copied for assistive technology, e.g. "Copy mock URL". */
  label: string;
  /** Called when the clipboard could not be written, for a caller with its own place to say so. */
  onCopyFailed?: () => void;
  className?: string;
}

/** How long the button shows that it copied, or that it could not. */
const SHOWS_RESULT_FOR_MS = 1500;

/**
 * Puts a value on the clipboard and shows whether it went.
 *
 * This is the one copy control of the hosted mock screens: the mock's URL in
 * the deployments list and its management token (#1906). It was the token
 * field's own button before the list needed it too.
 *
 * The outcome is shown three ways, so it does not depend on hover or on
 * color: the icon changes, the tooltip says what happened, and a status line
 * says it for assistive technology. A failed copy never looks like a
 * successful one.
 */
export function CopyButton({ value, label, onCopyFailed, className }: CopyButtonProps) {
  const [outcome, setOutcome] = useState<'idle' | 'copied' | 'failed'>('idle');
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  // The result is brief; do not leave its timer running past an unmount.
  useEffect(() => () => clearTimeout(timer.current), []);

  const copy = async () => {
    const copied = await copyToClipboard(value);
    setOutcome(copied ? 'copied' : 'failed');
    if (!copied) onCopyFailed?.();
    clearTimeout(timer.current);
    timer.current = setTimeout(() => setOutcome('idle'), SHOWS_RESULT_FOR_MS);
  };

  // "Copy mock URL" names the button; "Mock URL copied" is the sentence.
  const what = label.replace(/^Copy /, '');
  const sentence = what.charAt(0).toUpperCase() + what.slice(1);
  return (
    <>
      <Button
        type="button"
        variant="ghost"
        size="icon"
        className={cn('h-8 w-8 shrink-0', className)}
        title={outcome === 'copied' ? 'Copied' : outcome === 'failed' ? 'Copy failed' : 'Copy'}
        aria-label={label}
        onClick={copy}
      >
        {outcome === 'copied' ? (
          <Check className="h-4 w-4" aria-hidden="true" />
        ) : (
          <Copy className="h-4 w-4" aria-hidden="true" />
        )}
      </Button>
      <span role="status" className="sr-only">
        {outcome === 'copied' ? `${sentence} copied` : ''}
      </span>
      <span role="alert" className="sr-only">
        {outcome === 'failed' ? 'Copy failed. Select the text and copy it manually.' : ''}
      </span>
    </>
  );
}
