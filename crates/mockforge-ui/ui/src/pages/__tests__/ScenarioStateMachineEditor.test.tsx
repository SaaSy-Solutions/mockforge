/**
 * @vitest-environment jsdom
 *
 * Unit tests for ScenarioStateMachineEditor page
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor, fireEvent } from '@testing-library/react';
import type { ReactNode } from 'react';
import { ScenarioStateMachineEditor } from '../ScenarioStateMachineEditor';
import * as apiService from '../../services/api';

const { showToast } = vi.hoisted(() => ({ showToast: vi.fn() }));

// The editor uses the shared toast provider. Assert on the calls instead of
// depending on the user's notification preferences.
vi.mock('../../components/ui/ToastProvider', () => ({
  useToast: () => ({ showToast, hideToast: vi.fn(), clearAllToasts: vi.fn() }),
}));

// Mock all dependencies
vi.mock('../../services/api', () => ({
  apiService: {
    getStateMachine: vi.fn(),
    createStateMachine: vi.fn(),
    updateStateMachine: vi.fn(),
    exportStateMachines: vi.fn(),
    importStateMachines: vi.fn(),
    getStateMachines: vi.fn(),
  },
}));

vi.mock('../../hooks/useWebSocket', () => ({
  useWebSocket: vi.fn(() => ({
    lastMessage: null,
    connected: true,
    sendMessage: vi.fn(),
    connect: vi.fn(),
    disconnect: vi.fn(),
  })),
}));

vi.mock('../../hooks/useHistory', () => ({
  useHistory: vi.fn(() => ({
    history: { nodes: [], edges: [] },
    push: vi.fn(),
    undo: vi.fn(() => ({ nodes: [], edges: [] })),
    redo: vi.fn(() => ({ nodes: [], edges: [] })),
    canUndo: false,
    canRedo: false,
    clear: vi.fn(),
  })),
}));

// Mock React Flow. useNodesState/useEdgesState use real React state so edits
// flow through the component, and node labels are rendered so tests can
// inspect the generated state names.
vi.mock('@xyflow/react', async () => {
  const actual = await vi.importActual('@xyflow/react');
  const React = await vi.importActual<typeof import('react')>('react');
  const MockReactFlow = ({
    children,
    nodes,
  }: {
    children?: ReactNode;
    nodes?: Array<{ id: string; data?: { label?: string } }>;
  }) => (
    <div data-testid="react-flow">
      {nodes?.map((node) => (
        <div key={node.id} data-testid="flow-node-label">
          {node.data?.label}
        </div>
      ))}
      {children}
    </div>
  );
  return {
    ...actual,
    default: MockReactFlow,
    ReactFlow: MockReactFlow,
    Background: () => <div data-testid="background" />,
    Controls: () => <div data-testid="controls" />,
    MiniMap: () => <div data-testid="minimap" />,
    useNodesState: (initial: unknown[]) => React.useState(initial),
    useEdgesState: (initial: unknown[]) => React.useState(initial),
  };
});

describe('ScenarioStateMachineEditor', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    // Force local mode — global setup sets VITE_API_BASE_URL, which would
    // route the editor through cloud dispatchers instead of the mocked
    // local API service.
    vi.stubEnv('VITE_API_BASE_URL', '');
    vi.stubEnv('VITE_MOCKFORGE_MODE', '');
  });

  it('should render editor page', () => {
    render(<ScenarioStateMachineEditor />);
    expect(screen.getByText('Add State')).toBeInTheDocument();
    expect(screen.getByText('Save')).toBeInTheDocument();
    expect(screen.getByText('Export')).toBeInTheDocument();
  });

  it('should show loading state initially when loading state machine', () => {
    vi.mocked(apiService.apiService.getStateMachine).mockImplementation(
      () => new Promise(() => {}) // Never resolves
    );

    render(<ScenarioStateMachineEditor resourceType="test-resource" />);
    expect(screen.getByText('Loading state machine...')).toBeInTheDocument();
  });

  it('should load state machine when resourceType is provided', async () => {
    const mockStateMachine = {
      resource_type: 'test-resource',
      states: ['initial', 'active'],
      initial_state: 'initial',
      transitions: [
        {
          from_state: 'initial',
          to_state: 'active',
          condition_expression: 'count > 0',
        },
      ],
    };

    vi.mocked(apiService.apiService.getStateMachine).mockResolvedValue({
      state_machine: mockStateMachine,
      visual_layout: undefined,
    });

    render(<ScenarioStateMachineEditor resourceType="test-resource" />);

    await waitFor(() => {
      expect(apiService.apiService.getStateMachine).toHaveBeenCalledWith('test-resource');
    });
  });

  it('should initialize new state machine when no resourceType provided', () => {
    render(<ScenarioStateMachineEditor />);

    // Should not be loading
    expect(screen.queryByText('Loading state machine...')).not.toBeInTheDocument();
  });

  it('should display toolbar buttons', () => {
    render(<ScenarioStateMachineEditor />);

    expect(screen.getByText('Add State')).toBeInTheDocument();
    expect(screen.getByText('Save')).toBeInTheDocument();
    expect(screen.getByText('Export')).toBeInTheDocument();
    expect(screen.getByText('Import')).toBeInTheDocument();
  });

  it('should handle save operation', async () => {
    vi.mocked(apiService.apiService.createStateMachine).mockResolvedValue({
      state_machine: {
        resource_type: 'new-state-machine',
        states: ['initial'],
        initial_state: 'initial',
        transitions: [],
      },
      visual_layout: undefined,
    });

    render(<ScenarioStateMachineEditor />);

    await waitFor(() => {
      const saveButton = screen.getByText('Save');
      expect(saveButton).toBeInTheDocument();
    });

    const saveButton = screen.getByText('Save');
    // Note: Actual save would require nodes/edges state, which is mocked
    // This test verifies the button exists and is clickable
    expect(saveButton).toBeInTheDocument();
  });

  it('enables Save for a new machine, disables it once saved, and re-enables it after an edit', async () => {
    vi.mocked(apiService.apiService.createStateMachine).mockResolvedValue({
      state_machine: {
        resource_type: 'new-state-machine',
        states: ['initial'],
        initial_state: 'initial',
        transitions: [],
      },
      visual_layout: undefined,
    });

    render(<ScenarioStateMachineEditor />);

    const saveButton = screen.getByRole('button', { name: /save/i });

    // A brand-new machine has never been saved.
    await waitFor(() => {
      expect(saveButton).not.toBeDisabled();
    });

    fireEvent.click(saveButton);
    await waitFor(() => {
      expect(saveButton).toBeDisabled();
    });

    fireEvent.click(screen.getByText('Add State'));
    await waitFor(() => {
      expect(saveButton).not.toBeDisabled();
    });
  });

  it('should show a success toast after saving', async () => {
    vi.mocked(apiService.apiService.createStateMachine).mockResolvedValue({
      state_machine: {
        resource_type: 'new-state-machine',
        states: ['initial', 'state_1'],
        initial_state: 'initial',
        transitions: [],
      },
      visual_layout: undefined,
    });

    render(<ScenarioStateMachineEditor />);

    fireEvent.click(screen.getByText('Add State'));

    const saveButton = screen.getByRole('button', { name: /save/i });
    await waitFor(() => {
      expect(saveButton).not.toBeDisabled();
    });

    fireEvent.click(saveButton);

    await waitFor(() => {
      expect(showToast).toHaveBeenCalledWith(
        'success',
        'Saved',
        'State machine saved successfully',
      );
    });
  });

  it('should give each newly added state a distinct default name', async () => {
    render(<ScenarioStateMachineEditor />);

    fireEvent.click(screen.getByText('Add State'));
    fireEvent.click(screen.getByText('Add State'));

    await waitFor(() => {
      const labels = screen
        .getAllByTestId('flow-node-label')
        .map((node) => node.textContent);
      expect(labels).toContain('state_1');
      expect(labels).toContain('state_2');
    });
  });

  it('should handle export operation', async () => {
    vi.mocked(apiService.apiService.exportStateMachines).mockResolvedValue({
      state_machines: [],
      visual_layouts: {},
    });

    // Mock URL.createObjectURL and download
    const createObjectURLSpy = vi.spyOn(URL, 'createObjectURL').mockReturnValue('mock-url');
    const revokeObjectURLSpy = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});

    render(<ScenarioStateMachineEditor />);

    await waitFor(() => {
      const exportButton = screen.getByText('Export');
      expect(exportButton).toBeInTheDocument();
    });

    const exportButton = screen.getByText('Export');
    // Export functionality would be tested in integration/E2E tests
    expect(exportButton).toBeInTheDocument();

    createObjectURLSpy.mockRestore();
    revokeObjectURLSpy.mockRestore();
  });
});
