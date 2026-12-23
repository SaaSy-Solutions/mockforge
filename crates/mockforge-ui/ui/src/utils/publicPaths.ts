const SSO_CALLBACK_PATH = '/auth/sso/callback';

/**
 * Pages that render without a session: pricing, support, verification
 * landings, and the SSO callback (the user is not authenticated yet when the
 * IdP redirects back). Legal documents (/legal/*) are routed in App.tsx
 * outside AuthGuard entirely.
 */
const PUBLIC_PREFIXES = [
  '/pricing',
  '/faq',
  '/support',
  '/verify-email',
  '/waitlist',
  SSO_CALLBACK_PATH,
];

export const isPublicPath = (pathname: string): boolean =>
  PUBLIC_PREFIXES.some((prefix) => pathname.startsWith(prefix));

/**
 * Whether a remembered session should be checked before the page is drawn. The
 * SSO callback is creating the session, so an old one must not be restored
 * underneath it.
 */
export const restoresSession = (pathname: string): boolean =>
  !isSsoCallbackPath(pathname);

/** The SSO callback, which signs the user in while it is on screen. */
export const isSsoCallbackPath = (pathname: string): boolean =>
  pathname.startsWith(SSO_CALLBACK_PATH);
