import { ConfirmEmailChangeForm } from '../components/auth/recovery/ConfirmEmailChangeForm';

/**
 * Public route matching the link the registry mails to a new email address
 * when a change is asked for. It is opened from that inbox, where there is
 * usually no session, so it sits outside the auth guard like the
 * password-reset pages.
 */
export function EmailChangeConfirmationPage() {
  return (
    <main className="min-h-screen flex items-center justify-center bg-background p-6">
      <div className="w-full max-w-md space-y-6 bg-card border rounded-lg p-6">
        <h1 className="text-2xl font-semibold">Confirm your new email address</h1>
        <ConfirmEmailChangeForm />
      </div>
    </main>
  );
}
