import type { ReactNode } from 'react';
import { render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter, Route, Routes } from 'react-router-dom';
import { beforeEach, expect, it, vi } from 'vitest';
import { useAuthStore } from '../../../stores/useAuthStore';
import { authApi } from '../../../services/authApi';
import { SsoCallbackPage } from '../../../pages/SsoCallbackPage';
import { PageFrame } from '../PageFrame';

vi.mock('../AppShell', () => ({
  AppShell: ({ children }: { children: ReactNode }) => <div data-testid="app-shell">{children}</div>,
}));

beforeEach(() => {
  useAuthStore.setState({ user: null, token: null, isAuthenticated: false, startTokenRefresh: vi.fn() });
});

it('runs the SSO callback once although it signs the user in while mounted', async () => {
  const getMe = vi.spyOn(authApi, 'getMe').mockResolvedValue({
    user_id: 'u-1',
    username: 'ada',
    email: 'ada@example.com',
    is_admin: false,
    is_verified: true,
    created_at: '2026-01-01T00:00:00Z',
  } as Awaited<ReturnType<typeof authApi.getMe>>);

  render(
    <MemoryRouter initialEntries={['/auth/sso/callback?token=jwt-1&org_slug=acme']}>
      <PageFrame>
        <Routes>
          <Route path="/auth/sso/callback" element={<SsoCallbackPage />} />
          <Route path="/" element={<p>home</p>} />
        </Routes>
      </PageFrame>
    </MemoryRouter>,
  );

  await waitFor(() => expect(useAuthStore.getState().user?.id).toBe('u-1'));
  expect(await screen.findByText('home')).toBeInTheDocument();
  expect(getMe).toHaveBeenCalledTimes(1);
  expect(useAuthStore.getState().token).toBe('jwt-1');
});
