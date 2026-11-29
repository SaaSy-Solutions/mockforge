import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Mail, RefreshCw } from 'lucide-react';
import { toast } from 'sonner';
import { PageHeader, Alert, EmptyState } from '../components/ui/DesignSystem';
import { Button } from '../components/ui/button';
import { Badge } from '../components/ui/Badge';
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '../components/ui/Table';
import { webhooksApi, type WebhookDelivery } from '../services/api/webhooks';

/** The inbox follows the run: what is sent arrives here a moment later. */
const REFRESH_MS = 5000;

const OUTCOME: Record<WebhookDelivery['outcome'], { label: string; variant: 'success' | 'danger' | 'warning' }> = {
  taken: { label: 'Taken', variant: 'success' },
  refused: { label: 'Refused', variant: 'danger' },
  unreachable: { label: 'Unreachable', variant: 'warning' },
};

/** When a sending began, as a clock time. */
function clock(at: string): string {
  const time = new Date(at);
  return Number.isNaN(time.getTime()) ? at : time.toLocaleTimeString();
}

function outcomeBadge(delivery: WebhookDelivery) {
  const outcome = OUTCOME[delivery.outcome];
  return (
    <Badge variant={outcome.variant} className="font-mono text-xs">
      {outcome.label}
    </Badge>
  );
}

export function WebhookInboxPage() {
  const queryClient = useQueryClient();
  const events = useQuery({
    queryKey: ['webhooks', 'events'],
    queryFn: webhooksApi.listEvents,
    refetchInterval: REFRESH_MS,
  });
  // `null` is a mock that sends no webhooks; `undefined` is one still being asked.
  const playing = events.data != null;
  const deliveries = useQuery({
    queryKey: ['webhooks', 'deliveries'],
    queryFn: webhooksApi.listDeliveries,
    refetchInterval: playing ? REFRESH_MS : false,
    enabled: playing,
  });

  const invalidate = () => {
    queryClient.invalidateQueries({ queryKey: ['webhooks', 'deliveries'] });
  };
  const send = useMutation({
    mutationFn: (id: string) => webhooksApi.sendEvent(id),
    onSuccess: (_void: void, id: string) => {
      toast.success(`Sent ${id} to the application.`);
      invalidate();
    },
    onError: (err) => toast.error(err instanceof Error ? err.message : 'Failed to send the event'),
  });
  const replay = useMutation({
    mutationFn: (seq: number) => webhooksApi.replayDelivery(seq),
    onSuccess: (_void: void, seq: number) => {
      toast.success(`Sent sending ${seq} again as it was recorded.`);
      invalidate();
    },
    onError: (err) => toast.error(err instanceof Error ? err.message : 'Failed to replay the sending'),
  });

  const header = (
    <PageHeader
      title="Webhook Inbox"
      subtitle="What the mock sent as the provider and what became of it, by what reached your application. An event counts as taken only when your application answered with a success."
      action={
        <Button variant="outline" onClick={() => {
          void events.refetch();
          if (playing) void deliveries.refetch();
        }}>
          <RefreshCw className="mr-2 h-4 w-4" />
          Refresh
        </Button>
      }
    />
  );

  if (events.isPending) {
    return <div>{header}<p className="text-sm text-muted-foreground">Loading...</p></div>;
  }

  if (events.error) {
    return (
      <div className="space-y-6">
        {header}
        <Alert
          type="error"
          title="The inbox could not be read"
          message={events.error instanceof Error ? events.error.message : 'The mock did not answer.'}
        />
      </div>
    );
  }

  if (!playing) {
    return (
      <div className="space-y-6">
        {header}
        <EmptyState
          icon={<Mail className="h-12 w-12" />}
          title="The mock is sending no webhooks"
          description="Start the mock with 'serve --webhooks FILE' and every sending it makes for your application is listed here."
        />
      </div>
    );
  }

  const rows = [...(deliveries.data ?? [])].sort((a, b) => b.seq - a.seq);

  return (
    <div className="space-y-6">
      {header}
      {deliveries.error && (
        <Alert
          type="error"
          title="The sendings could not be read"
          message={deliveries.error instanceof Error ? deliveries.error.message : 'The mock did not answer.'}
        />
      )}

      <section aria-label="Events of the file" className="space-y-3">
        <h2 className="text-base font-semibold text-foreground">Events of the file</h2>
        <ul className="grid gap-3 sm:grid-cols-2">
          {(events.data ?? []).map((event) => (
            <li
              key={event.id}
              className="flex items-start justify-between gap-3 rounded-lg border border-border bg-bg-primary p-4"
            >
              <div className="min-w-0">
                <div className="truncate font-mono text-sm font-medium text-foreground">{event.id}</div>
                {event.title && (
                  <div className="truncate text-sm text-muted-foreground">{event.title}</div>
                )}
                <div className="mt-1 text-xs text-muted-foreground">
                  {event.on?.when
                    ? `After ${event.on.when.method ?? 'a request'} ${event.on.when.path ?? ''}, ${event.on.after ?? 'at once'}`
                    : `${event.on?.after ?? '0s'} after the mock starts`}
                </div>
              </div>
              <Button
                size="sm"
                variant="outline"
                disabled={send.isPending}
                onClick={() => send.mutate(event.id)}
              >
                Send now
              </Button>
            </li>
          ))}
        </ul>
      </section>

      <section aria-label="Sendings" className="space-y-3">
        <h2 className="text-base font-semibold text-foreground">Sendings</h2>
        {rows.length === 0 ? (
          <p className="text-sm text-muted-foreground">Nothing has been sent yet.</p>
        ) : (
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>#</TableHead>
                <TableHead>At</TableHead>
                <TableHead>Event</TableHead>
                <TableHead>Attempt</TableHead>
                <TableHead>Outcome</TableHead>
                <TableHead>Answer</TableHead>
                <TableHead>Fired by</TableHead>
                <TableHead className="text-right">Actions</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {rows.map((delivery) => (
                <TableRow key={delivery.seq}>
                  <TableCell className="font-mono text-xs">{delivery.seq}</TableCell>
                  <TableCell className="font-mono text-xs">{clock(delivery.at)}</TableCell>
                  <TableCell className="font-mono text-xs">{delivery.event}</TableCell>
                  <TableCell className="font-mono text-xs">{delivery.attempt}</TableCell>
                  <TableCell>{outcomeBadge(delivery)}</TableCell>
                  <TableCell className="font-mono text-xs">
                    {delivery.status ?? 'nothing'}
                  </TableCell>
                  <TableCell className="font-mono text-xs">{delivery.fired_by}</TableCell>
                  <TableCell className="text-right">
                    <Button
                      size="sm"
                      variant="ghost"
                      disabled={replay.isPending}
                      onClick={() => replay.mutate(delivery.seq)}
                    >
                      Replay
                    </Button>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        )}
      </section>
    </div>
  );
}
