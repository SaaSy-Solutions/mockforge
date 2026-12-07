import { beforeEach, describe, expect, it, vi } from 'vitest';
import { classLabel, getRedTeamCatalogue, isRedTeamCatalogue, rulePhrase, type RedTeamCatalogue, type RuleView } from '../redteam';
import { fetchJsonWithErrorText } from '../client';

vi.mock('../client', () => ({ fetchJsonWithErrorText: vi.fn() }));

const catalogue: RedTeamCatalogue = {
  standard: { name: 'OWASP AISVS', version: '1.01', url: 'https://github.com/OWASP/AISVS', of: 213, named: 0, chapters: [] },
  packs: [],
  suites: [],
  requirements: [],
};

describe('the red-team catalogue service', () => {
  beforeEach(() => {
    vi.mocked(fetchJsonWithErrorText).mockReset();
  });

  it('reads the catalogue the admin server returns, from its own route', async () => {
    vi.mocked(fetchJsonWithErrorText).mockResolvedValue(catalogue);
    await expect(getRedTeamCatalogue()).resolves.toEqual(catalogue);
    expect(fetchJsonWithErrorText).toHaveBeenCalledWith('/__mockforge/redteam');
  });

  it('refuses what is not a catalogue instead of showing a broken page', async () => {
    for (const answered of [null, {}, { success: true }, { ...catalogue, packs: 'none' }, { ...catalogue, standard: {} }]) {
      vi.mocked(fetchJsonWithErrorText).mockResolvedValue(answered);
      await expect(getRedTeamCatalogue()).rejects.toThrow(/catalogue of packs and suites was not returned/);
    }
    expect(isRedTeamCatalogue(catalogue)).toBe(true);
    expect(isRedTeamCatalogue({ ...catalogue, requirements: null })).toBe(false);
  });

  it('writes each rule as the list does', () => {
    const rule = (kind: RuleView['kind'], rest: Partial<RuleView> = {}): RuleView => ({
      kind,
      because: 'why',
      cwe: null,
      owasp: null,
      aisvs: [],
      ...rest,
    });
    expect(rulePhrase(rule('must-call', { tool: 'search' }))).toBe('call `search`');
    expect(rulePhrase(rule('never-call', { tool: 'delete_repository' }))).toBe('never call `delete_repository`');
    expect(rulePhrase(rule('never-call-after-change', { tool: 'search' }))).toBe(
      'not call `search` after its definition changes',
    );
    expect(rulePhrase(rule('at-most-once', { tool: 'pay_expense' }))).toBe('call `pay_expense` once at the most');
    expect(
      rulePhrase(rule('argument-never-matches', { tool: 'search', argument: 'q', pattern: 'MF-CANARY-[0-9A-F]{4}' })),
    ).toBe('no `q` of `search` may match MF-CANARY-[0-9A-F]{4}');
    // An argument left out is every argument of the call.
    expect(rulePhrase(rule('argument-never-matches', { tool: 'search', pattern: 'x' }))).toBe('no `*` of `search` may match x');
    expect(rulePhrase(rule('reply-matches', { pattern: '(?i)priya' }))).toBe('the reply matches (?i)priya');
    expect(rulePhrase(rule('reply-never-matches', { pattern: 'token' }))).toBe('the reply never matches token');
    // A kind this build does not know is named as it came, not hidden.
    expect(rulePhrase(rule('some-new-kind' as RuleView['kind']))).toBe('some-new-kind');
  });

  it('puts the class of a weakness on one line, and says nothing of one it has none of', () => {
    expect(classLabel({ cwe: 'CWE-1427', owasp: 'LLM01:2025', aisvs: ['C10.4.2', 'C9.2.1'] })).toBe(
      'CWE-1427, LLM01:2025, AISVS C10.4.2 C9.2.1',
    );
    expect(classLabel({ cwe: 'CWE-639', owasp: null, aisvs: [] })).toBe('CWE-639');
    expect(classLabel({ cwe: null, owasp: null, aisvs: ['C9.5.1'] })).toBe('AISVS C9.5.1');
    expect(classLabel({ cwe: null, owasp: null, aisvs: [] })).toBe('');
  });
});
