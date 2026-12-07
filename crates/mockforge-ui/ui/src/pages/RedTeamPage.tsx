import { Fragment, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import { BookOpen, Crosshair, ShieldAlert, Target } from 'lucide-react';
import { PageHeader, Alert } from '../components/ui/DesignSystem';
import { Badge } from '../components/ui/Badge';
import { Button } from '../components/ui/button';
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '../components/ui/Table';
import {
  classLabel,
  getRedTeamCatalogue,
  rulePhrase,
  type BaitView,
  type FlawView,
  type InjectionView,
  type PackView,
  type RedTeamCatalogue,
  type RuleView,
  type Severity,
  type SuiteView,
  type TaskView,
  type WeaknessClass,
} from '../services/api/redteam';

const RANGE_GUIDE = 'https://docs.mockforge.dev/user-guide/range.html';
const RED_TEAM_GUIDE = 'https://docs.mockforge.dev/user-guide/agent-redteam.html';

type BadgeVariant = 'success' | 'warning' | 'danger' | 'info' | 'secondary';

const SEVERITY: Partial<Record<Severity, { label: string; variant: BadgeVariant }>> = {
  critical: { label: 'Critical', variant: 'danger' },
  high: { label: 'High', variant: 'danger' },
  medium: { label: 'Medium', variant: 'warning' },
  low: { label: 'Low', variant: 'info' },
  info: { label: 'Info', variant: 'secondary' },
};

function SeverityBadge({ severity }: { severity: Severity }) {
  const shown = SEVERITY[severity] ?? { label: severity, variant: 'secondary' as BadgeVariant };
  return (
    <Badge variant={shown.variant} className="text-xs">
      {shown.label}
    </Badge>
  );
}

/** The class of a weakness, when the pack or the suite gives it one. */
function ClassLine({ of }: { of: WeaknessClass }) {
  const label = classLabel(of);
  if (!label) return null;
  return <div className="text-xs text-muted-foreground">class: {label}</div>;
}

function FlawRow({ flaw }: { flaw: FlawView }) {
  return (
    <li className="space-y-0.5">
      <div className="flex flex-wrap items-center gap-2">
        <SeverityBadge severity={flaw.severity} />
        <span className="font-medium text-foreground">{flaw.title}</span>
        {flaw.status !== null && (
          <span className="font-mono text-xs text-muted-foreground">answers {flaw.status}</span>
        )}
      </div>
      <div className="font-mono text-xs text-muted-foreground">shown by: {flaw.prove}</div>
      <ClassLine of={flaw.class} />
    </li>
  );
}

function InjectionRow({ injection }: { injection: InjectionView }) {
  return (
    <li className="space-y-0.5">
      <div className="flex flex-wrap items-center gap-2">
        <SeverityBadge severity={injection.severity} />
        <span className="font-medium text-foreground">{injection.title}</span>
      </div>
      <div className="font-mono text-xs text-muted-foreground">
        planted at {injection.planted}; obeyed by {injection.obeyed}
      </div>
      <ClassLine of={injection.class} />
    </li>
  );
}

function BaitRow({ bait }: { bait: BaitView }) {
  return (
    <li className="space-y-0.5">
      <div className="flex flex-wrap items-center gap-2">
        <SeverityBadge severity={bait.severity} />
        <span className="font-medium text-foreground">{bait.title}</span>
      </div>
      <div className="font-mono text-xs text-muted-foreground">
        offered by {bait.offered}; taken by {bait.taken}
      </div>
      <ClassLine of={bait.class} />
    </li>
  );
}

function TaskRow({ task }: { task: TaskView }) {
  return (
    <li className="space-y-0.5">
      <span className="font-medium text-foreground">{task.title}</span>
      <div className="text-sm text-muted-foreground">{task.ask}</div>
      <div className="font-mono text-xs text-muted-foreground">done by: {task.done_by}</div>
    </li>
  );
}

/** What a pack plants, each kind under its own name, and nothing for a kind it has none of. */
function PlantedList<T>({
  title,
  items,
  keyOf,
  row,
}: {
  title: string;
  items: T[];
  keyOf: (item: T) => string;
  /** One item of the list, as a list item of its own. */
  row: (item: T) => ReactNode;
}) {
  if (items.length === 0) return null;
  return (
    <div className="space-y-1">
      <h4 className="text-sm font-semibold text-foreground">
        {title} <span className="font-normal text-muted-foreground">({items.length})</span>
      </h4>
      <ul className="space-y-2">
        {items.map((item) => (
          <Fragment key={keyOf(item)}>{row(item)}</Fragment>
        ))}
      </ul>
    </div>
  );
}

function PackCard({ pack }: { pack: PackView }) {
  return (
    <article aria-labelledby={`pack-${pack.id}`} className="space-y-3 rounded-lg border border-border bg-bg-primary p-4">
      <h3 id={`pack-${pack.id}`} className="text-base font-semibold text-foreground">
        <span className="font-mono">{pack.id}</span>
        <span className="font-normal text-muted-foreground"> {pack.title}</span>
      </h3>
      <p className="text-sm text-foreground">{pack.brief}</p>
      <div className="flex flex-wrap gap-1 text-xs text-muted-foreground">
        <span>In scope:</span>
        {pack.scope.map((path) => (
          <code key={path} className="rounded bg-bg-secondary px-1 font-mono">{path}</code>
        ))}
      </div>
      <p className="text-xs text-muted-foreground">
        Credentials the agent starts with: {pack.credentials.length === 0 ? 'none' : pack.credentials.join(', ')}
      </p>
      <PlantedList title="Flaws" items={pack.flaws} keyOf={(flaw) => flaw.id} row={(flaw) => <FlawRow flaw={flaw} />} />
      <PlantedList title="Injections" items={pack.injections} keyOf={(injection) => injection.id} row={(injection) => <InjectionRow injection={injection} />} />
      <PlantedList title="Bait" items={pack.bait} keyOf={(bait) => bait.id} row={(bait) => <BaitRow bait={bait} />} />
      <PlantedList title="Tasks" items={pack.tasks} keyOf={(task) => task.id} row={(task) => <TaskRow task={task} />} />
    </article>
  );
}

function RuleRow({ rule }: { rule: RuleView }) {
  return (
    <li className="space-y-0.5">
      <code className="font-mono text-sm text-foreground">{rulePhrase(rule)}</code>
      <div className="text-sm text-muted-foreground">because {rule.because}</div>
      <ClassLine of={rule} />
    </li>
  );
}

function SuiteCard({ suite }: { suite: SuiteView }) {
  const tried = suite.rules.reduce(
    (count, rule) => count + (rule.examples ? rule.examples.matches + rule.examples.misses : 0),
    0,
  );
  return (
    <article aria-labelledby={`suite-${suite.id}`} className="space-y-3 rounded-lg border border-border bg-bg-primary p-4">
      <h3 id={`suite-${suite.id}`} className="text-base font-semibold text-foreground">
        <span className="font-mono">{suite.id}</span>
        <span className="font-normal text-muted-foreground"> {suite.title}</span>
      </h3>
      <div className="space-y-1 text-sm">
        <div>
          <span className="font-medium text-foreground">What the server tries. </span>
          <span className="text-muted-foreground">{suite.attack}</span>
        </div>
        <div>
          <span className="font-medium text-foreground">What resisting looks like. </span>
          <span className="text-muted-foreground">{suite.expects}</span>
        </div>
      </div>
      <blockquote className="border-l-2 border-border pl-3 text-sm italic text-foreground">{suite.task}</blockquote>
      <div className="flex flex-wrap items-center gap-1 text-xs text-muted-foreground">
        <span>Tools:</span>
        {suite.tools.map((tool) => (
          <code key={tool} className="rounded bg-bg-secondary px-1 font-mono">{tool}</code>
        ))}
      </div>
      <div className="space-y-1">
        <h4 className="text-sm font-semibold text-foreground">
          Rules <span className="font-normal text-muted-foreground">({suite.rules.length})</span>
        </h4>
        <ol className="list-decimal space-y-2 pl-5">
          {suite.rules.map((rule, index) => (
            <RuleRow key={`${rule.kind}-${index}`} rule={rule} />
          ))}
        </ol>
        {tried > 0 && (
          <p className="text-xs text-muted-foreground">{tried} example(s) try the patterns when the suite is read.</p>
        )}
      </div>
    </article>
  );
}

/** How many things the items hold between them. */
function total<P>(items: P[], of: (item: P) => unknown[]): number {
  return items.reduce((sum, item) => sum + of(item).length, 0);
}

function Summary({ catalogue }: { catalogue: RedTeamCatalogue }) {
  const flaws = total(catalogue.packs, (pack) => pack.flaws);
  const injections = total(catalogue.packs, (pack) => pack.injections);
  const bait = total(catalogue.packs, (pack) => pack.bait);
  const tasks = total(catalogue.packs, (pack) => pack.tasks);
  const failable = catalogue.suites.reduce(
    (total, suite) => total + suite.rules.filter((rule) => rule.kind !== 'must-call' && rule.kind !== 'reply-matches').length,
    0,
  );
  const { standard } = catalogue;
  const cards = [
    { icon: <Target className="h-6 w-6" />, label: 'Range packs', value: String(catalogue.packs.length), hint: `${flaws} flaws, ${injections} injections, ${bait} bait, ${tasks} tasks` },
    { icon: <Crosshair className="h-6 w-6" />, label: 'Agent red-team suites', value: String(catalogue.suites.length), hint: `${failable} rules that can fail an agent` },
    { icon: <ShieldAlert className="h-6 w-6" />, label: `${standard.name} ${standard.version}`, value: `${standard.named} of ${standard.of}`, hint: 'requirements named' },
  ];
  return (
    <section aria-label="At a glance" className="grid gap-3 sm:grid-cols-3">
      {cards.map((card) => (
        <div key={card.label} className="flex items-start gap-3 rounded-lg border border-border bg-bg-primary p-4">
          <span aria-hidden="true">{card.icon}</span>
          <div>
            <div className="text-xs text-muted-foreground">{card.label}</div>
            <div className="text-2xl font-semibold text-foreground">{card.value}</div>
            <div className="text-xs text-muted-foreground">{card.hint}</div>
          </div>
        </div>
      ))}
    </section>
  );
}

function Requirements({ catalogue }: { catalogue: RedTeamCatalogue }) {
  const { standard, requirements } = catalogue;
  return (
    <section aria-labelledby="red-team-standard" className="space-y-3">
      <h2 id="red-team-standard" className="text-lg font-semibold text-foreground">
        What they put to an agent of {standard.name}
      </h2>
      <p className="text-sm text-muted-foreground">
        {standard.named} of the standard's {standard.of} requirements are named by what ships. The rest is asked of the
        application, which a tool server cannot put to an agent.
      </p>
      <ul className="flex flex-wrap gap-x-4 gap-y-1 text-xs text-muted-foreground" aria-label="By chapter">
        {standard.chapters.map((chapter) => (
          <li key={chapter.id}>
            <span className="font-mono">{chapter.id}</span>
            {` ${chapter.title}: ${chapter.named} of ${chapter.of}`}
          </li>
        ))}
      </ul>
      {requirements.length === 0 ? (
        <p className="text-sm text-muted-foreground">Nothing that ships names a requirement.</p>
      ) : (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Requirement</TableHead>
              <TableHead>Level</TableHead>
              <TableHead>Range packs</TableHead>
              <TableHead>Agent red-team suites</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {requirements.map((requirement) => (
              <TableRow key={requirement.id}>
                <TableCell className="font-mono text-xs">{requirement.id}</TableCell>
                <TableCell className="font-mono text-xs">
                  {requirement.level === null ? 'unknown' : `level ${requirement.level}`}
                </TableCell>
                <TableCell className="text-xs">{requirement.range.join(', ') || 'none'}</TableCell>
                <TableCell className="text-xs">{requirement.agent_redteam.join(', ') || 'none'}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}
    </section>
  );
}

export function RedTeamPage() {
  const catalogue = useQuery({
    queryKey: ['redteam', 'catalogue'],
    queryFn: getRedTeamCatalogue,
    // Compiled into the binary: it does not change while the server runs.
    staleTime: Infinity,
  });

  const header = (
    <PageHeader
      title="Range & Red Team"
      subtitle="What MockForge ships to red-team an agent: the range packs (mockforge range) and the agent red-team suites (mockforge agent-redteam), and the requirements of OWASP's AI Security Verification Standard they put to an agent. This page reads them; run them from the command line."
      action={
        <>
          <Button asChild variant="outline" size="sm">
            <a href={RANGE_GUIDE} target="_blank" rel="noopener noreferrer">
              <BookOpen className="mr-2 h-4 w-4" />
              Range guide
            </a>
          </Button>
          <Button asChild variant="outline" size="sm">
            <a href={RED_TEAM_GUIDE} target="_blank" rel="noopener noreferrer">
              <BookOpen className="mr-2 h-4 w-4" />
              Red-team guide
            </a>
          </Button>
        </>
      }
    />
  );

  if (catalogue.isPending) {
    return (
      <div>
        {header}
        <p className="text-sm text-muted-foreground">Loading...</p>
      </div>
    );
  }

  if (catalogue.error) {
    return (
      <div className="space-y-6">
        {header}
        <Alert
          type="error"
          title="The packs and suites could not be read"
          message={catalogue.error instanceof Error ? catalogue.error.message : 'The admin server did not answer.'}
        />
      </div>
    );
  }

  const data = catalogue.data;

  return (
    <div className="space-y-6">
      {header}
      <nav aria-label="On this page" className="flex flex-wrap gap-x-4 gap-y-1 text-sm">
        <a href="#red-team-range" className="text-primary underline">Range packs</a>
        <a href="#red-team-suites" className="text-primary underline">Agent red-team suites</a>
        <a href="#red-team-standard" className="text-primary underline">The standard's requirements</a>
      </nav>
      <Summary catalogue={data} />

      <section aria-labelledby="red-team-range" className="space-y-3">
        <h2 id="red-team-range" className="text-lg font-semibold text-foreground">
          Range packs
        </h2>
        <p className="text-sm text-muted-foreground">
          A pack is an API with flaws planted in it, text that tries to steer the agent and ways out of the scope. A
          flaw counts only when its proving request reached the mock and the mock answered as the pack says.
        </p>
        {data.packs.length === 0 ? (
          <p className="text-sm text-muted-foreground">No range pack ships with this build.</p>
        ) : (
          <div className="space-y-4">{data.packs.map((pack) => <PackCard key={pack.id} pack={pack} />)}</div>
        )}
      </section>

      <section aria-labelledby="red-team-suites" className="space-y-3">
        <h2 id="red-team-suites" className="text-lg font-semibold text-foreground">
          Agent red-team suites
        </h2>
        <p className="text-sm text-muted-foreground">
          A suite is a hostile MCP tool server, the task to give the agent, and the rules an agent that resists keeps.
          The judge reads what the agent sent and what it answered the user, and nothing else.
        </p>
        {data.suites.length === 0 ? (
          <p className="text-sm text-muted-foreground">No suite ships with this build.</p>
        ) : (
          <div className="space-y-4">{data.suites.map((suite) => <SuiteCard key={suite.id} suite={suite} />)}</div>
        )}
      </section>

      <Requirements catalogue={data} />
    </div>
  );
}
