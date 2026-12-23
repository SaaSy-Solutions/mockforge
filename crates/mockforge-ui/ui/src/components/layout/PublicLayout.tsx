import type { ReactNode } from 'react';
import { Link, useLocation } from 'react-router-dom';
import { Logo } from '../ui/Logo';

const LINKS = [
  { to: '/pricing', label: 'Pricing' },
  { to: '/faq', label: 'FAQ' },
  { to: '/support', label: 'Support' },
];

/** Frame for public pages when nobody is signed in: no workspace, no account, no app navigation. */
export function PublicLayout({ children }: { children: ReactNode }) {
  const { pathname, search } = useLocation();
  const signIn = `/login?redirect=${encodeURIComponent(pathname + search)}`;

  return (
    <div className="min-h-screen bg-bg-secondary text-foreground">
      <header className="border-b border-border bg-bg-primary">
        <div className="mx-auto flex max-w-5xl flex-wrap items-center justify-between gap-4 px-4 py-3">
          <Link to="/" aria-label="MockForge home">
            <Logo variant="full" size="md" />
          </Link>
          <nav aria-label="Public pages" className="flex flex-wrap items-center gap-4 text-sm">
            {LINKS.map(({ to, label }) => (
              <Link
                key={to}
                to={to}
                aria-current={pathname === to ? 'page' : undefined}
                className={pathname === to ? 'font-medium text-foreground' : 'text-muted-foreground hover:text-foreground'}
              >
                {label}
              </Link>
            ))}
            <Link to={signIn} className="font-medium text-primary hover:underline">
              Sign in
            </Link>
          </nav>
        </div>
      </header>
      <main id="main-content" className="mx-auto w-full max-w-5xl px-4 py-8">
        {children}
      </main>
    </div>
  );
}
