import React, { useEffect, useState } from 'react';
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '../ui/Dialog';
import { Button } from '../ui/button';
import { Input } from '../ui/input';
import { Label } from '../ui/label';
import { Textarea } from '../ui/textarea';
import { useServiceStore } from '../../stores/useServiceStore';
import { useWorkspaceStore } from '../../stores/useWorkspaceStore';
import { useDiscardConfirmation } from '@/hooks/useDiscardConfirmation';

interface NewServiceDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

export function NewServiceDialog({ open, onOpenChange }: NewServiceDialogProps) {
  const createService = useServiceStore((s) => s.createService);
  const workspaceFilter = useServiceStore((s) => s.workspaceFilter);
  const workspaces = useWorkspaceStore((s) => s.workspaces);
  const activeWorkspace = useWorkspaceStore((s) => s.activeWorkspace);
  const loadWorkspaces = useWorkspaceStore((s) => s.loadWorkspaces);
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [baseUrl, setBaseUrl] = useState('');
  const [workspaceId, setWorkspaceId] = useState<string>('');
  // The workspace the form started with. Any other field is an edit too.
  const [initialWorkspaceId, setInitialWorkspaceId] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // The current workspace: the one this page is filtered to, else the one in
  // use across the app. Before #1903 this fell back to "No workspace", so a
  // new service landed outside the workspace the user had just created.
  const defaultWorkspaceId = workspaceFilter ?? activeWorkspace?.id ?? '';
  // Name the current workspace by its own entry while its list is loading.
  const workspaceOptions =
    activeWorkspace && !workspaces.some((w) => w.id === activeWorkspace.id)
      ? [...workspaces, activeWorkspace]
      : workspaces;

  useEffect(() => {
    if (open && workspaces.length === 0) {
      void loadWorkspaces();
    }
  }, [open, workspaces.length, loadWorkspaces]);

  useEffect(() => {
    // Only while the workspace is still the one the form started with: once
    // the user has chosen one, a default that arrives late must not replace it.
    if (open && workspaceId === initialWorkspaceId) {
      setWorkspaceId(defaultWorkspaceId);
      setInitialWorkspaceId(defaultWorkspaceId);
    }
  }, [open, defaultWorkspaceId, workspaceId, initialWorkspaceId]);

  const isDirty =
    name !== '' || description !== '' || baseUrl !== '' || workspaceId !== initialWorkspaceId;

  const reset = () => {
    setName('');
    setDescription('');
    setBaseUrl('');
    setWorkspaceId(defaultWorkspaceId);
    setInitialWorkspaceId(defaultWorkspaceId);
    setError(null);
    setSubmitting(false);
  };

  const discard = () => {
    reset();
    onOpenChange(false);
  };

  // Escape, the backdrop and Cancel all come through here (#1903).
  const requestClose = useDiscardConfirmation({
    isDirty,
    message: 'Discard this new service?',
    discard,
    disabled: submitting,
  });

  const handleClose = (next: boolean) => {
    if (next) onOpenChange(true);
    else void requestClose();
  };

  const canSubmit = name.trim().length > 0 && !submitting;

  const handleSubmit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!canSubmit) return;
    setSubmitting(true);
    setError(null);
    try {
      await createService({
        name: name.trim(),
        description: description.trim(),
        base_url: baseUrl.trim(),
        workspace_id: workspaceId === '' ? null : workspaceId,
      });
      reset();
      onOpenChange(false);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to create service');
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={handleClose}>
      <DialogContent className="max-w-lg">
        <DialogHeader>
          <DialogTitle>Add Service</DialogTitle>
        </DialogHeader>
        <form onSubmit={handleSubmit} className="space-y-4 pt-4">
          <div className="space-y-2">
            <Label htmlFor="service-name" required>Name</Label>
            <Input
              id="service-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="User Service"
              autoFocus
              required
            />
          </div>
          <div className="space-y-2">
            <Label htmlFor="service-description">Description</Label>
            <Textarea
              id="service-description"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              placeholder="Handles user authentication and profile management"
              rows={3}
            />
          </div>
          <div className="space-y-2">
            <Label htmlFor="service-base-url">Base URL</Label>
            <Input
              id="service-base-url"
              value={baseUrl}
              onChange={(e) => setBaseUrl(e.target.value)}
              placeholder="https://api.example.com"
            />
          </div>
          <div className="space-y-2">
            <Label htmlFor="service-workspace">Workspace</Label>
            <select
              id="service-workspace"
              value={workspaceId}
              onChange={(e) => setWorkspaceId(e.target.value)}
              className="flex h-10 w-full rounded-md border border-input bg-background px-3 py-2 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              <option value="">No workspace</option>
              {workspaceOptions.map((w) => (
                <option key={w.id} value={w.id}>{w.name}</option>
              ))}
            </select>
          </div>
          {error && (
            <p role="alert" className="text-sm text-danger-500">
              {error}
            </p>
          )}
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={() => handleClose(false)} disabled={submitting}>
              Cancel
            </Button>
            <Button type="submit" disabled={!canSubmit}>
              {submitting ? 'Creating...' : 'Create Service'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
