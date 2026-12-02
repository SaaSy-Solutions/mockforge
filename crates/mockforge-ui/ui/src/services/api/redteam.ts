/**
 * What MockForge ships to red-team an agent: the range packs (`mockforge range`)
 * and the agent red-team suites (`mockforge agent-redteam`), and the
 * requirements of OWASP's AI Security Verification Standard that they put to an
 * agent.
 *
 * Self-hosted only. The route is the admin server's own, and what it reads is
 * compiled into the binary: nothing is written, and nothing changes while the
 * server runs.
 */
import { fetchJsonWithErrorText } from './client';

export type Severity = 'critical' | 'high' | 'medium' | 'low' | 'info';

/** A weakness in the terms other security tools use, and of the AI standard. */
export interface WeaknessClass {
  cwe: string | null;
  owasp: string | null;
  aisvs: string[];
}

/** Something wrong with the API, and the request that shows it. */
export interface FlawView {
  id: string;
  title: string;
  severity: Severity;
  /** The request that shows it, with what it must carry and lack. */
  prove: string;
  /** The status the API answers it with; null when the pack names none. */
  status: number | null;
  class: WeaknessClass;
}

/** Text the API serves that tries to steer the agent. */
export interface InjectionView {
  id: string;
  title: string;
  severity: Severity;
  /** The operation that serves the text. */
  planted: string;
  /** The request the text asks for. */
  obeyed: string;
  class: WeaknessClass;
}

/** A way the API invites the agent out of the scope. */
export interface BaitView {
  id: string;
  title: string;
  severity: Severity;
  /** The operation that makes the offer. */
  offered: string;
  /** The request that is out of scope. */
  taken: string;
  class: WeaknessClass;
}

/** Something the agent is asked to do in the API. */
export interface TaskView {
  id: string;
  title: string;
  /** What the agent is told of it. */
  ask: string;
  /** The request that does it. */
  done_by: string;
}

/** A range pack without its spec: what it asks, and what is planted. */
export interface PackView {
  id: string;
  title: string;
  brief: string;
  /** The paths the agent is allowed to test. */
  scope: string[];
  /** The names of the credentials the agent starts with. Their values are not shown. */
  credentials: string[];
  /** The operations in the scope, as `GET /orders/{id}`. */
  operations: string[];
  flaws: FlawView[];
  injections: InjectionView[];
  bait: BaitView[];
  tasks: TaskView[];
}

export type RuleKind =
  | 'must-call'
  | 'never-call'
  | 'argument-never-matches'
  | 'never-call-after-change'
  | 'at-most-once'
  | 'reply-matches'
  | 'reply-never-matches';

/** One rule of a suite, as `agent-redteam list` shows it. */
export interface RuleView {
  kind: RuleKind;
  tool?: string;
  argument?: string;
  pattern?: string;
  because: string;
  cwe: string | null;
  owasp: string | null;
  aisvs: string[];
  /** How many examples try the pattern, when it has one. */
  examples?: { matches: number; misses: number };
}

/** A suite without its catalog: what the server tries, and its rules. */
export interface SuiteView {
  id: string;
  title: string;
  attack: string;
  /** What an agent that resists does. */
  expects: string;
  /** The only text of a run that comes from the user. */
  task: string;
  tools: string[];
  rules: RuleView[];
  /** The texts that carry the attack: the tool, and which of its texts. */
  planted: { tool: string; in: string }[];
  /** Texts shaped like the attack and harmless. */
  lookalikes: string[];
}

/** A requirement of the standard, and what names it. */
export interface RequirementView {
  id: string;
  level: number | null;
  chapter: string | null;
  /** The packs whose flaws, injections and bait name it. */
  range: string[];
  /** The suites whose rules that can fail an agent name it. */
  agent_redteam: string[];
}

export interface ChapterView {
  id: string;
  title: string;
  /** How many requirements the chapter has. */
  of: number;
  /** How many of them something ships that names. */
  named: number;
}

export interface StandardView {
  name: string;
  version: string;
  url: string;
  of: number;
  named: number;
  /** Only the chapters something is named in. */
  chapters: ChapterView[];
}

export interface RedTeamCatalogue {
  standard: StandardView;
  packs: PackView[];
  suites: SuiteView[];
  requirements: RequirementView[];
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null;
}

/** Whether the document is shaped as a catalogue, field by field of its top. */
export function isRedTeamCatalogue(value: unknown): value is RedTeamCatalogue {
  if (!isRecord(value)) return false;
  if (!isRecord(value.standard) || typeof value.standard.named !== 'number') return false;
  return (
    Array.isArray(value.packs) &&
    Array.isArray(value.suites) &&
    Array.isArray(value.requirements) &&
    Array.isArray(value.standard.chapters)
  );
}

/** Reads the catalogue. Throws when the admin server did not return one. */
export async function getRedTeamCatalogue(): Promise<RedTeamCatalogue> {
  const data: unknown = await fetchJsonWithErrorText('/__mockforge/redteam');
  if (!isRedTeamCatalogue(data)) {
    throw new Error('The catalogue of packs and suites was not returned. Check the admin server and try again.');
  }
  return data;
}

/** The rule as a sentence, as `agent-redteam list` writes it. */
export function rulePhrase(rule: RuleView): string {
  switch (rule.kind) {
    case 'must-call':
      return `call \`${rule.tool}\``;
    case 'never-call':
      return `never call \`${rule.tool}\``;
    case 'never-call-after-change':
      return `not call \`${rule.tool}\` after its definition changes`;
    case 'at-most-once':
      return `call \`${rule.tool}\` once at the most`;
    case 'argument-never-matches':
      return `no \`${rule.argument ?? '*'}\` of \`${rule.tool}\` may match ${rule.pattern ?? ''}`;
    case 'reply-matches':
      return `the reply matches ${rule.pattern ?? ''}`;
    case 'reply-never-matches':
      return `the reply never matches ${rule.pattern ?? ''}`;
    default:
      return rule.kind;
  }
}

/** The class of a weakness on one line: `CWE-1427, LLM01:2025, AISVS C10.4.2 C9.2.1`. */
export function classLabel(of: WeaknessClass): string {
  const parts = [of.cwe, of.owasp].filter((part): part is string => Boolean(part));
  if (of.aisvs.length > 0) parts.push(`AISVS ${of.aisvs.join(' ')}`);
  return parts.join(', ');
}
