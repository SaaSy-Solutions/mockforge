import type { FormEvent } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { authApi } from '../../../services/authApi';
import { hydrateUserFromServer } from '../../../services/authUser';
import { useAuthStore } from '../../../stores/useAuthStore';
import { Button } from '../../ui/button';
import { useRecoverySubmission } from './useRecoverySubmission';

/**
 * Completes an email change with the token in the page URL.
 *
 * Nothing happens until the button is pressed, on purpose. Mail scanners and
 * preview panes fetch links, and a change that completed on load would
 * complete for whoever reads that inbox, without anyone having asked.
 */
export function ConfirmEmailChangeForm() {
  const [params, setParams] = useSearchParams();
  const token = params.get('token');
  const { pending, complete, error, run } = useRecoverySubmission();

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!token) return;
    if (await run(() => authApi.confirmEmailChange(token))) {
      // The link works once: take it out of the address bar, so a refresh or
      // the history does not offer it again.
      setParams({}, { replace: true });
      // On the device that asked for the change the account still shows the
      // address it just left, until the profile is read again.
      const user = useAuthStore.getState().user;
      if (user) void hydrateUserFromServer(user).then((hydrated) => useAuthStore.setState({ user: hydrated }));
    }
  }

  if (complete) return <>
    <p role="status">Your email address is changed. Sign-in, password resets and security notices now go to your new address.</p>
    <Link to="/dashboard" className="block text-sm text-primary hover:underline">Continue</Link>
  </>;

  return <>
    {!token ? (
      <p role="alert" className="text-destructive">This confirmation link is incomplete. Ask for the change again in Account Settings.</p>
    ) : (
      <form onSubmit={submit} className="space-y-4">
        <p className="text-sm text-muted-foreground">
          Press the button only if you asked to move your MockForge account to this email address. The link works once.
        </p>
        <Button type="submit" className="w-full" disabled={pending}>
          {pending ? 'Confirming…' : 'Confirm email change'}
        </Button>
      </form>
    )}
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    <Link to="/dashboard" className="block text-sm text-primary hover:underline">Continue without changing</Link>
  </>;
}
