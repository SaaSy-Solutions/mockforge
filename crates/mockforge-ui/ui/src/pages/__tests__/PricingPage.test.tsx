import { render, screen } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { verifiedOwnerGateCopy } from '@/services/verifiedOwnerGate';
import { PricingPage } from '../PricingPage';

beforeEach(() => {
  vi.stubGlobal(
    'fetch',
    vi.fn(async () =>
      new Response(JSON.stringify({ trial_period_days: 14, annual_billing_available: false }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      }),
    ),
  );
});

function renderPricing() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <PricingPage />
    </QueryClientProvider>,
  );
}

describe('PricingPage Free plan copy', () => {
  // Before #1900 this said "Email verification is required for hosting and
  // platform AI" without saying whose email, or that upgrading lifts it.
  it('says whose email the Free plan gate is about, from the one account of the rule', async () => {
    renderPricing();

    const note = await screen.findByText(/Free hosted capacity and monthly allowances/);

    expect(note).toHaveTextContent(verifiedOwnerGateCopy.planNote);
    expect(note).toHaveTextContent("until its owner's email is verified");
    expect(note).toHaveTextContent('deploy a hosted mock');
    expect(note).toHaveTextContent('platform AI');
    expect(note).toHaveTextContent('or the organization can upgrade to a paid plan');
  });
});
