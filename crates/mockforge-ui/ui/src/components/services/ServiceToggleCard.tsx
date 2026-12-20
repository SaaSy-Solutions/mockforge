import { logger } from '@/utils/logger';
import React, { useState } from 'react';
import { CloudUpload, Pencil, Plus, Trash2 } from 'lucide-react';
import { Switch } from '../ui/switch';
import { Button } from '../ui/button';
import { ContextMenuWithItems, type ContextMenuItem } from '../ui/ContextMenu';
import type { ServiceInfo } from '../../types';
import { cn } from '../../utils/cn';
import { Badge } from '../ui/Badge';
import { generateCurlCommand, copyToClipboard } from '../../utils/curlGenerator';

interface ServiceToggleCardProps {
  service: ServiceInfo;
  onToggleService: (serviceId: string, enabled: boolean) => void;
  onToggleRoute: (serviceId: string, routeId: string, enabled: boolean) => void | Promise<void>;
  expanded?: boolean;
  onToggleExpanded: (serviceId: string) => void;
  showManagementActions?: boolean;
  onEditService?: () => void;
  onDeleteService?: () => void;
  /** Opens the Add Route form for this service. Only where routes can be saved. */
  onAddRoute?: () => void;
}

export function ServiceToggleCard({
  service,
  onToggleService,
  onToggleRoute,
  expanded = false,
  onToggleExpanded,
  showManagementActions = false,
  onEditService,
  onDeleteService,
  onAddRoute,
}: ServiceToggleCardProps) {
  const enabledRoutes = service.routes.filter(route => route.enabled !== false).length;
  const totalRoutes = service.routes.length;

  // Context menu state
  const [contextMenu, setContextMenu] = useState<{
    visible: boolean;
    position: { x: number; y: number };
    route: ServiceInfo['routes'][0] | null;
  }>({
    visible: false,
    position: { x: 0, y: 0 },
    route: null
  });

  const handleRouteRightClick = (event: React.MouseEvent, route: ServiceInfo['routes'][0]) => {
    event.preventDefault();
    setContextMenu({
      visible: true,
      position: { x: event.clientX, y: event.clientY },
      route
    });
  };

  const handleContextMenuClose = () => {
    setContextMenu(prev => ({ ...prev, visible: false }));
  };

  const handleCopyCurl = async (route: ServiceInfo['routes'][0]) => {
    const curlCommand = generateCurlCommand(route);
    const success = await copyToClipboard(curlCommand);

    if (success) {
      // Could add a toast notification here in the future
      logger.info('cURL command copied to clipboard:', curlCommand);
    } else {
      logger.error('Failed to copy cURL command to clipboard');
    }
  };

  const getContextMenuItems = (route: ServiceInfo['routes'][0]): ContextMenuItem[] => [
    {
      label: 'Copy as cURL',
      onClick: () => handleCopyCurl(route),
      icon: '📋'
    }
  ];

  const deployHref = `/hosted-mocks?service_id=${encodeURIComponent(service.id)}&service_name=${encodeURIComponent(service.name)}`;

  return (
    <div id={`service-${service.id}`} className="rounded-lg border bg-card">
      <div className="p-4">
        <div className="flex items-center justify-between">
          <div className="flex items-center space-x-3">
            <Switch
              checked={service.enabled}
              onCheckedChange={(checked) => onToggleService(service.id, checked)}
            />
            <div>
              <h3 className="font-semibold">{service.name}</h3>
              <p className="text-sm text-muted-foreground">
                {`${enabledRoutes}/${totalRoutes} routes enabled`}
              </p>
            </div>
          </div>
          <div className="flex items-center space-x-2">
            {service.tags?.map(tag => (
              <span
                key={tag}
                className="inline-flex items-center rounded-full bg-secondary px-2 py-1 text-xs font-medium"
              >
                {tag}
              </span>
            ))}
            {showManagementActions && (
              <Button asChild variant="outline" size="sm" className="gap-1">
                <a href={deployHref} aria-label={`Deploy ${service.name} as a hosted mock`}>
                  <CloudUpload className="h-4 w-4" />
                  Deploy as hosted mock
                </a>
              </Button>
            )}
            {showManagementActions && onEditService && (
              <Button
                variant="ghost"
                size="sm"
                aria-label={`Edit ${service.name}`}
                title="Edit service"
                onClick={onEditService}
              >
                <Pencil className="h-4 w-4" />
              </Button>
            )}
            {showManagementActions && onDeleteService && (
              <Button
                variant="ghost"
                size="sm"
                aria-label={`Delete ${service.name}`}
                title="Delete service"
                onClick={onDeleteService}
                className="text-danger-500 hover:text-danger-600"
              >
                <Trash2 className="h-4 w-4" />
              </Button>
            )}
            <Button
              variant="ghost"
              size="sm"
              onClick={() => onToggleExpanded(service.id)}
            >
              {expanded ? '↑' : '↓'}
            </Button>
          </div>
        </div>

        {service.description && (
          <p className="mt-2 text-sm text-muted-foreground">
            {service.description}
          </p>
        )}
      </div>

      {expanded && (
        <div className="border-t p-4 space-y-2">
          <div className="flex items-center justify-between mb-3">
            <h4 className="font-medium text-sm">Routes</h4>
            {showManagementActions && onAddRoute && (
              <Button variant="outline" size="sm" onClick={onAddRoute} className="gap-1">
                <Plus className="h-4 w-4" />
                Add Route
              </Button>
            )}
          </div>
          {service.routes.length === 0 && (
            <p className="text-sm text-muted-foreground">No routes yet.</p>
          )}
          {service.routes.map((route) => (
            <div
              key={`${route.method}-${route.path}`}
              className="flex flex-wrap items-center justify-between gap-y-1 py-2 px-3 rounded border bg-background cursor-context-menu"
              onContextMenu={(event) => handleRouteRightClick(event, route)}
            >
              <div className="flex items-center space-x-3">
                <Switch
                  checked={route.enabled !== false}
                  onCheckedChange={(checked) =>
                    onToggleRoute(service.id, `${route.method}-${route.path}`, checked)
                  }
                  disabled={!service.enabled}
                />
                <div className="flex items-center space-x-2">
                  <span className={cn(
                    "text-xs font-mono px-2 py-1 rounded",
                    {
                      'bg-success-100 text-success-700': route.method === 'GET',
                      'bg-info-100 text-info-700': route.method === 'POST',
                      'bg-warning-100 text-warning-700': route.method === 'PUT',
                      'bg-danger-100 text-danger-700': route.method === 'DELETE',
                      'bg-purple-100 text-purple-800': route.method === 'PATCH',
                      'bg-gray-100 text-gray-800': !route.method,
                    }
                  )}>
                    {route.method || 'gRPC'}
                  </span>
                  <span className="font-mono text-sm">{route.path}</span>
                  {/* 0 is a route without an HTTP status, such as gRPC. */}
                  {route.statusCode > 0 && (
                    <span className="font-mono text-xs text-muted-foreground" title={`Status ${route.statusCode}`}>
                      {route.statusCode}
                    </span>
                  )}
                </div>
              </div>

              <div className="flex items-center space-x-4 text-xs text-muted-foreground">
                <span>{route.request_count} requests</span>
                {/* A ternary, not `&&`: a latency of 0 would render as a bare "0". */}
                {route.latency_ms ? (
                  <span>{route.latency_ms}ms avg</span>
                ) : null}
                {(route.error_count || 0) > 0 && (
                  <span className="text-destructive">{route.error_count || 0} errors</span>
                )}
              </div>
              {/* Wraps onto its own line under the method and path. */}
              {typeof route.responseBody === 'string' && route.responseBody.trim() !== '' && (
                <code
                  className="basis-full font-mono text-xs text-muted-foreground truncate"
                  title={route.responseBody}
                >
                  {route.responseBody}
                </code>
              )}
            </div>
          ))}
          {service.deployments && service.deployments.length > 0 && (
            <div className="mt-4 border-t pt-3">
              <h4 className="font-medium text-sm mb-2">Hosted deployments</h4>
              <div className="space-y-2">
                {service.deployments.map((deployment) => (
                  <div key={deployment.id} className="flex flex-wrap items-center gap-2 text-sm">
                    <span className="font-medium">{deployment.name}</span>
                    {deployment.url ? (
                      <a
                        className="font-mono text-xs text-primary hover:underline"
                        href={deployment.url}
                        target="_blank"
                        rel="noreferrer"
                      >
                        {deployment.url}
                      </a>
                    ) : (
                      <span className="text-xs text-muted-foreground">No URL yet</span>
                    )}
                    {deployment.out_of_date && <Badge variant="warning">Out of date</Badge>}
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
      )}

      {/* Context Menu */}
      {contextMenu.visible && contextMenu.route && (
        <ContextMenuWithItems
          items={getContextMenuItems(contextMenu.route)}
          position={contextMenu.position}
          onClose={handleContextMenuClose}
        />
      )}
    </div>
  );
}
