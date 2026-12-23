import type { ReactNode } from 'react';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router-dom';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { I18nProvider } from '../../../i18n/I18nProvider';
import { useAuthStore } from '../../../stores/useAuthStore';
import { HelpSupport } from '../HelpSupport';
import { UserProfile } from '../UserProfile';

const cloud = vi.hoisted(() => ({ enabled: true }));
vi.mock('../../../utils/cloudMode', () => ({ isCloudMode: () => cloud.enabled, getCloudApiBase: () => '' }));

const CLOUD = 'https://docs.mockforge.dev/cloud/hosted-mocks.html';
const SELF_HOSTED = 'https://docs.mockforge.dev/api/admin-ui-rest.html';

const show = (ui: ReactNode) => render(<MemoryRouter><I18nProvider>{ui}</I18nProvider></MemoryRouter>);

describe('documentation links', () => {
  beforeEach(() => {
    useAuthStore.setState({
      user: { id: '1', username: 'dana', email: 'dana@example.com', role: 'viewer' },
      isAuthenticated: true,
    });
  });

  it.each([
    ['cloud', true, 'Cloud Docs', CLOUD],
    ['self-hosted', false, 'API Docs', SELF_HOSTED],
  ])('sends %s users to the matching page from Help & Support', (_mode, enabled, label, href) => {
    cloud.enabled = enabled;
    show(<HelpSupport open onOpenChange={vi.fn()} />);
    expect(screen.getByRole('link', { name: label })).toHaveAttribute('href', href);
  });

  it.each([
    ['cloud', true, CLOUD],
    ['self-hosted', false, SELF_HOSTED],
  ])('sends %s users to the matching page from the account menu', async (_mode, enabled, href) => {
    cloud.enabled = enabled;
    show(<UserProfile />);
    await userEvent.click(screen.getByRole('button', { name: 'Account menu' }));
    expect(await screen.findByRole('menuitem', { name: 'Documentation' })).toHaveAttribute('href', href);
  });

  it('answers hosted mock questions in the help dialog only in cloud mode', async () => {
    cloud.enabled = true;
    const { unmount } = show(<HelpSupport open onOpenChange={vi.fn()} />);
    await userEvent.click(screen.getByText('FAQ', { selector: 'span' }));
    expect(screen.getByText('Which plans include hosted mocks?')).toBeVisible();
    unmount();

    cloud.enabled = false;
    show(<HelpSupport open onOpenChange={vi.fn()} />);
    await userEvent.click(screen.getByText('FAQ', { selector: 'span' }));
    expect(screen.queryByText('Which plans include hosted mocks?')).not.toBeInTheDocument();
    expect(screen.getByText('How do I create a new workspace?')).toBeVisible();
  });
});
