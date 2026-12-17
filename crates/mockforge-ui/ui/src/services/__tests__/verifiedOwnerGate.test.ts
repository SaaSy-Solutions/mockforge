import { describe, expect, it } from 'vitest';
import { isVerifiedOwnerRefusal, verifiedOwnerGateCopy as copy } from '../verifiedOwnerGate';

/**
 * The sentence the registry answers when it refuses, copied from
 * `require_verified_free_owner` (handlers/entitlements.rs).
 */
const REGISTRY_REFUSAL =
  "Verify the organization owner's email before using Free platform-funded resources";

/** Every explanation a screen can show, by name. */
const explanations = (Object.entries(copy) as [keyof typeof copy, string][]).filter(
  ([name]) => name !== 'ownerTitle',
);

describe.each(explanations)('verifiedOwnerGateCopy.%s', (_name, text) => {
  it('is about the owner, on the Free plan', () => {
    expect(text).toContain('Free plan');
    expect(text).toMatch(/owner/i);
  });

  it('names each action the gate blocks', () => {
    expect(text).toContain('deploy a hosted mock');
    expect(text).toContain('platform AI');
  });

  it('says that AI on the member\'s own provider keys is not blocked', () => {
    expect(text).toContain('AI with your own provider keys is not affected.');
  });

  it('gives both ways to lift it', () => {
    expect(text).toMatch(/verif[a-z]* (their|your|this) email/i);
    expect(text).toMatch(/upgrad(e|ing)/i);
  });
});

describe('whose email each explanation asks for', () => {
  /** Where a text says who has to own the organization for "your email" to apply. */
  const OWNERSHIP = /\byou (own|are its owner)\b|someone else owns/i;
  const YOURS = /\byour email\b|\byours\b/;

  it('never asks a reader who may not be the owner to verify "your email"', () => {
    // The refusal is shown to whoever pressed Deploy, member or owner.
    expect(copy.refusal).not.toMatch(YOURS);
  });

  it('says the reader has to own the organization before it says "your email"', () => {
    for (const text of [copy.planNote, copy.accountNotice, copy.ownerNotice]) {
      const firstYours = text.search(YOURS);
      if (firstYours === -1) continue;
      const firstOwnership = text.search(OWNERSHIP);
      expect(firstOwnership, text).toBeGreaterThanOrEqual(0);
      expect(firstOwnership, text).toBeLessThan(firstYours);
    }
  });

  it('keeps the plan copy true for a member, who cannot lift the gate themselves', () => {
    expect(copy.planNote).toContain('Otherwise its owner has to');
    expect(copy.accountNotice).toContain("it is the owner's email that matters, not yours");
  });
});

describe('recognizing the registry\'s refusal', () => {
  it('recognizes the sentence the registry answers, with and without its error prefix', () => {
    expect(isVerifiedOwnerRefusal(REGISTRY_REFUSAL)).toBe(true);
    expect(isVerifiedOwnerRefusal(`Validation failed: ${REGISTRY_REFUSAL}`)).toBe(true);
  });

  it('does not mistake another refusal for the gate', () => {
    for (const other of [
      'Invalid request: Slug must be 1-63 ASCII letters, digits or hyphens',
      'Resource limit exceeded: Hosted mock limit reached. Delete an existing deployment',
      'Permission denied',
      'Workspace does not belong to this organization',
      '',
    ]) {
      expect(isVerifiedOwnerRefusal(other), other).toBe(false);
    }
  });

  it('says what the registry\'s one line leaves out: the actions, the exemption, and the upgrade', () => {
    expect(copy.refusal).toMatch(/deploy a hosted mock/);
    expect(copy.refusal).toContain('AI with your own provider keys is not affected.');
    expect(copy.refusal).toMatch(/upgrade/);
  });
});

/**
 * Every TypeScript source in the app, as text. Reading them through Vite
 * keeps this test free of file-system access, which the unit tests do not have.
 * Keys are absolute from the project root, e.g. `/src/pages/BillingPage.tsx`.
 */
const APP_SOURCES = import.meta.glob<string>('/src/**/*.{ts,tsx}', {
  eager: true,
  import: 'default',
  query: '?raw',
});

/** Every screen that explains the gate, and so must take its words from the source. */
const SURFACES = [
  '/src/components/auth/AccountSettings.tsx',
  '/src/pages/BillingPage.tsx',
  '/src/pages/PricingPage.tsx',
  '/src/components/hosted/DeployVerificationNotice.tsx',
  '/src/pages/HostedMocksPage.tsx',
];

/** Accounts of the gate that were wrong or incomplete. No file may carry one again. */
const RETIRED = [
  'Every feature works without it',
  'Verify your email to deploy a mock or use platform AI',
  'Email verification is required for hosting and platform AI',
  "Hosted deploys on the Free plan are blocked until the organization owner's email is verified",
];

describe('one source for the gate', () => {
  it.each(SURFACES)('%s takes the gate\'s words from the source', (file) => {
    const source = APP_SOURCES[file];
    expect(source, file).toBeTypeOf('string');
    expect(source, file).toMatch(/verifiedOwnerGateCopy/);
    for (const phrase of RETIRED) expect(source, phrase).not.toContain(phrase);
  });

  it('lets no file in the app carry an account of the gate that was retired', () => {
    const offenders = Object.entries(APP_SOURCES)
      .filter(([path]) => !path.includes('/__tests__/') && !/\.test\.|\.spec\./.test(path))
      .filter(([, source]) => RETIRED.some((phrase) => source.includes(phrase)))
      .map(([path]) => path);
    expect(offenders).toEqual([]);
  });
});
