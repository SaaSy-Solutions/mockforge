import { render, screen } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { expect, it } from 'vitest';
import { I18nProvider } from '../../../i18n/I18nProvider';
import { useAuthStore } from '../../../stores/useAuthStore';
import { useWorkspaceStore } from '../../../stores/useWorkspaceStore';
import { AppShell } from '../AppShell';

it('renders without a user and does not name a remembered workspace', () => {
  const workspace = { id: 'ws-1', name: 'Payments' } as never;
  useAuthStore.setState({ user: null, isAuthenticated: false });
  useWorkspaceStore.setState({ activeWorkspace: workspace, workspaces: [workspace] });

  render(
    <I18nProvider><MemoryRouter><AppShell><p>page</p></AppShell></MemoryRouter></I18nProvider>,
  );

  expect(screen.getByText('page')).toBeVisible();
  expect(screen.queryByText('Payments')).not.toBeInTheDocument();
});
