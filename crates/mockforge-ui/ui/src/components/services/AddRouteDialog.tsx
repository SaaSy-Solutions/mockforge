import React, { useEffect, useRef, useState } from 'react';
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '../ui/Dialog';
import { Button } from '../ui/button';
import { Input } from '../ui/input';
import { Label } from '../ui/label';
import { Textarea } from '../ui/textarea';
import { useServiceStore } from '../../stores/useServiceStore';
import { useDiscardConfirmation } from '@/hooks/useDiscardConfirmation';
import type { ServiceInfo } from '../../types';

interface AddRouteDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** The service the route is added to. Null while the dialog is closed. */
  service: ServiceInfo | null;
}

const ROUTE_METHODS = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD', 'OPTIONS'] as const;
type RouteMethod = (typeof ROUTE_METHODS)[number];

interface RouteDraft {
  method: RouteMethod;
  path: string;
  /** Kept as typed so a half-entered status such as "20." is not clobbered. */
  statusCode: string;
  responseBody: string;
}

const PRISTINE: RouteDraft = { method: 'GET', path: '', statusCode: '200', responseBody: '' };

type FieldErrors = { path?: string; statusCode?: string; save?: string };

/**
 * Check the draft before it is saved. A route is picked out by its method and
 * path everywhere in the UI, so a second one with the same pair could not be
 * told apart from the first.
 */
function validateRouteDraft(
  draft: RouteDraft,
  existing: Pick<ServiceInfo['routes'][number], 'method' | 'path'>[],
): FieldErrors {
  const errors: FieldErrors = {};
  const path = draft.path.trim();
  if (path === '') errors.path = 'Enter a path';
  else if (!path.startsWith('/')) errors.path = 'Path must start with /';
  else if (existing.some((route) => route.method === draft.method && route.path === path)) {
    errors.path = `A ${draft.method} ${path} route already exists on this service`;
  }

  const status = Number(draft.statusCode.trim());
  if (draft.statusCode.trim() === '' || !Number.isInteger(status) || status < 100 || status > 599) {
    errors.statusCode = 'Status must be a whole number from 100 to 599';
  }
  return errors;
}

/**
 * Services > Routes > Add Route (#1901). Saves through the route API the
 * routes are already saved under: the service's `routes` array.
 */
export function AddRouteDialog({ open, onOpenChange, service }: AddRouteDialogProps) {
  const addRoute = useServiceStore((s) => s.addRoute);
  const [draft, setDraft] = useState<RouteDraft>(PRISTINE);
  const [errors, setErrors] = useState<FieldErrors>({});
  const [submitting, setSubmitting] = useState(false);
  const pathField = useRef<HTMLInputElement>(null);
  const statusField = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (open) {
      setDraft(PRISTINE);
      setErrors({});
      setSubmitting(false);
    }
  }, [open]);

  const isDirty =
    draft.method !== PRISTINE.method ||
    draft.path !== '' ||
    draft.statusCode !== PRISTINE.statusCode ||
    draft.responseBody !== '';

  const discard = () => {
    setDraft(PRISTINE);
    onOpenChange(false);
  };

  // Escape, the backdrop and Cancel all come through here.
  const requestClose = useDiscardConfirmation({
    isDirty,
    message: 'Discard this new route?',
    discard,
    disabled: submitting,
  });

  const handleClose = (next: boolean) => {
    if (next) onOpenChange(true);
    else void requestClose();
  };

  const update = (patch: Partial<RouteDraft>) => {
    setDraft((current) => ({ ...current, ...patch }));
    setErrors((current) => {
      const next = { ...current };
      for (const field of Object.keys(patch)) delete next[field as keyof FieldErrors];
      // Whether the path is already taken depends on the method with it.
      if ('method' in patch) delete next.path;
      return next;
    });
  };

  const canSubmit = draft.path.trim() !== '' && !submitting;

  const handleSubmit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!service) return;
    const found = validateRouteDraft(draft, service.routes);
    setErrors(found);
    if (found.path || found.statusCode) {
      (found.path ? pathField : statusField).current?.focus();
      return;
    }

    setSubmitting(true);
    const body = draft.responseBody.trim();
    try {
      await addRoute(service.id, {
        method: draft.method,
        path: draft.path.trim(),
        statusCode: Number(draft.statusCode),
        // Nothing typed is a route without a body, not one with an empty body.
        ...(body === '' ? {} : { responseBody: draft.responseBody }),
      });
      onOpenChange(false);
      setDraft(PRISTINE);
    } catch (err) {
      // What was typed is kept, so a refused save costs the user nothing.
      setErrors({ save: err instanceof Error ? err.message : 'Failed to add route' });
    } finally {
      setSubmitting(false);
    }
  };

  if (!service) return null;

  return (
    <Dialog open={open} onOpenChange={handleClose}>
      <DialogContent className="max-w-lg">
        <DialogHeader>
          <DialogTitle>Add Route to {service.name}</DialogTitle>
        </DialogHeader>
        {/* Native validation is off so the status is judged in one place, and
            the same message is shown in every browser. */}
        <form noValidate onSubmit={handleSubmit} className="space-y-4 pt-4">
          <div className="space-y-2">
            <Label htmlFor="add-route-method">Method</Label>
            <select
              id="add-route-method"
              value={draft.method}
              onChange={(e) => update({ method: e.target.value as RouteMethod })}
              className="flex h-10 w-full rounded-md border border-input bg-background px-3 py-2 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              {ROUTE_METHODS.map((method) => (
                <option key={method} value={method}>{method}</option>
              ))}
            </select>
          </div>
          <div className="space-y-2">
            <Label htmlFor="add-route-path" required>Path</Label>
            <Input
              ref={pathField}
              id="add-route-path"
              value={draft.path}
              onChange={(e) => update({ path: e.target.value })}
              placeholder="/api/users"
              autoComplete="off"
              spellCheck={false}
              className="font-mono"
              error={errors.path}
              errorId="add-route-path-error"
            />
            {errors.path && (
              <p id="add-route-path-error" className="text-sm text-danger-500">{errors.path}</p>
            )}
          </div>
          <div className="space-y-2">
            <Label htmlFor="add-route-status">Status</Label>
            <Input
              ref={statusField}
              id="add-route-status"
              type="number"
              min={100}
              max={599}
              step={1}
              value={draft.statusCode}
              onChange={(e) => update({ statusCode: e.target.value })}
              error={errors.statusCode}
              errorId="add-route-status-error"
            />
            {errors.statusCode && (
              <p id="add-route-status-error" className="text-sm text-danger-500">{errors.statusCode}</p>
            )}
          </div>
          <div className="space-y-2">
            <Label htmlFor="add-route-body">Response body</Label>
            <Textarea
              id="add-route-body"
              value={draft.responseBody}
              onChange={(e) => update({ responseBody: e.target.value })}
              placeholder='{"id": 1, "name": "Ada"}'
              rows={5}
              className="font-mono"
            />
            <p className="text-xs text-muted-foreground">Sent back as the response. Leave empty for no body.</p>
          </div>
          {errors.save && (
            <p role="alert" className="text-sm text-danger-500">
              {errors.save}
            </p>
          )}
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={() => handleClose(false)} disabled={submitting}>
              Cancel
            </Button>
            <Button type="submit" disabled={!canSubmit}>
              {submitting ? 'Saving…' : 'Add Route'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
