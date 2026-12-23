import type { ReactNode } from 'react';
import { useLocation } from 'react-router-dom';
import { useAuthStore } from '../../stores/useAuthStore';
import { isPublicPath } from '../../utils/publicPaths';
import { AppShell } from './AppShell';
import { PublicLayout } from './PublicLayout';

/** The app shell, or the plain public frame on a public page nobody is signed in to. */
export function PageFrame({ children }: { children: ReactNode }) {
  const { pathname } = useLocation();
  const signedIn = useAuthStore((state) => state.isAuthenticated && state.user !== null);
  const Frame = !signedIn && isPublicPath(pathname) ? PublicLayout : AppShell;
  return <Frame>{children}</Frame>;
}
