import type { ReactNode } from 'react';
import { useLocation } from 'react-router-dom';
import { useAuthStore } from '../../stores/useAuthStore';
import { isPublicPath, isSsoCallbackPath } from '../../utils/publicPaths';
import { AppShell } from './AppShell';
import { PublicLayout } from './PublicLayout';

function Bare({ children }: { children: ReactNode }) {
  return <>{children}</>;
}

/** The app shell, or the plain public frame on a public page nobody is signed in to. */
export function PageFrame({ children }: { children: ReactNode }) {
  const { pathname } = useLocation();
  const signedIn = useAuthStore((state) => state.isAuthenticated && state.user !== null);
  // The SSO callback signs the user in while it is mounted. A frame that
  // follows the sign-in would remount it and run the callback a second time.
  const Frame = isSsoCallbackPath(pathname)
    ? Bare
    : !signedIn && isPublicPath(pathname) ? PublicLayout : AppShell;
  return <Frame>{children}</Frame>;
}
