/**
 * @jest-environment jsdom
 */

import { fireEvent, render, screen } from '@testing-library/react';
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { ErrorBoundary } from '../../error/ErrorBoundary';
import * as errorReporting from '../../../services/errorReporting';
import { installChunkReloadHandler, resetReloadPendingForTests } from '../../../utils/chunkReload';

// Mock component that throws an error
const ThrowError = ({ shouldThrow = false }) => {
  if (shouldThrow) {
    throw new Error('Test error message');
  }
  return <div data-testid="working-component">Working Component</div>;
};

// Mock the error reporting service
vi.mock('../../../services/errorReporting', () => ({
  reportError: vi.fn(),
  clearErrors: vi.fn(),
}));

describe('ErrorBoundary', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    resetReloadPendingForTests();
    // Suppress console.error for these tests
    vi.spyOn(console, 'error').mockImplementation(() => {});
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('recovers on route navigation without requiring a reload', () => {
    const { rerender } = render(<ErrorBoundary resetKey="/resilience"><ThrowError shouldThrow /></ErrorBoundary>);
    expect(screen.getByTestId('error-boundary-fallback')).toBeInTheDocument();
    rerender(<ErrorBoundary resetKey="/cloud-recorder"><ThrowError /></ErrorBoundary>);
    expect(screen.getByTestId('working-component')).toBeInTheDocument();
    expect(screen.queryByTestId('error-boundary-fallback')).not.toBeInTheDocument();
  });

  it('shows the loading state, unreported, for the TypeError that follows a handled preloadError', () => {
    window.sessionStorage.clear();
    const reload = vi.fn();
    const target = new EventTarget();
    installChunkReloadHandler(target as unknown as Window, { reload });

    // Vite reports the missing chunk; the handler cancels the rethrow and reloads.
    const preload = new Event('vite:preloadError', { cancelable: true });
    target.dispatchEvent(preload);
    expect(preload.defaultPrevented).toBe(true);
    expect(reload).toHaveBeenCalledTimes(1);

    // The import then resolves to undefined and the lazy wrapper's
    // `m.FAQPage` throws a TypeError that names no chunk.
    const LazyWrapperFallout = () => {
      throw new TypeError("Cannot read properties of undefined (reading 'FAQPage')");
    };
    render(<ErrorBoundary><LazyWrapperFallout /></ErrorBoundary>);

    expect(screen.getByRole('status')).toHaveTextContent('Loading the latest version');
    expect(screen.queryByTestId('error-boundary-fallback')).not.toBeInTheDocument();
    expect(errorReporting.reportError).not.toHaveBeenCalled();
    expect(reload).toHaveBeenCalledTimes(1);
    window.sessionStorage.clear();
  });

  it('reloads once when a lazy page chunk is gone after a deploy', () => {
    const reload = vi.fn();
    vi.spyOn(window, 'location', 'get').mockReturnValue({ ...window.location, reload });
    window.sessionStorage.clear();
    const StaleChunk = () => {
      throw new TypeError('Failed to fetch dynamically imported module: /assets/FAQPage-old.js');
    };

    const first = render(<ErrorBoundary><StaleChunk /></ErrorBoundary>);
    expect(reload).toHaveBeenCalledTimes(1);
    expect(screen.getByRole('status')).toHaveTextContent('Loading the latest version');
    first.unmount();
    // The reload lands: a fresh page with nothing pending.
    resetReloadPendingForTests();

    // The reloaded page still cannot load it: show the error, do not loop.
    render(<ErrorBoundary><StaleChunk /></ErrorBoundary>);
    expect(reload).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId('error-boundary-fallback')).toBeInTheDocument();

    // Try Again reloads instead of re-rendering the cached failed import.
    fireEvent.click(screen.getByRole('button', { name: /try again/i }));
    expect(reload).toHaveBeenCalledTimes(2);
    window.sessionStorage.clear();
  });

  it('renders children when there are no errors', () => {
    render(
      <ErrorBoundary>
        <ThrowError shouldThrow={false} />
      </ErrorBoundary>
    );

    expect(screen.getByTestId('working-component')).toBeInTheDocument();
  });

  it('renders error fallback UI when child component throws', () => {
    render(
      <ErrorBoundary>
        <ThrowError shouldThrow={true} />
      </ErrorBoundary>
    );

    expect(screen.queryByTestId('working-component')).not.toBeInTheDocument();
    expect(screen.getByTestId('error-boundary-fallback')).toBeInTheDocument();
    expect(screen.getByText(/something went wrong/i)).toBeInTheDocument();
  });

  it('displays error message in development mode', () => {
    const originalEnv = process.env.NODE_ENV;
    process.env.NODE_ENV = 'development';

    render(
      <ErrorBoundary>
        <ThrowError shouldThrow={true} />
      </ErrorBoundary>
    );

    expect(screen.getByText(/test error message/i)).toBeInTheDocument();

    process.env.NODE_ENV = originalEnv;
  });

  it('shows error details in development mode', () => {
    render(
      <ErrorBoundary>
        <ThrowError shouldThrow={true} />
      </ErrorBoundary>
    );

    // In development mode (which is the test environment), error details should be visible
    expect(screen.getByText(/test error message/i)).toBeInTheDocument();
    expect(screen.getByText(/component stack/i)).toBeInTheDocument();
  });

  it('reports error to error tracking service', () => {
    render(
      <ErrorBoundary>
        <ThrowError shouldThrow={true} />
      </ErrorBoundary>
    );

    expect(errorReporting.reportError).toHaveBeenCalledTimes(1);
    expect(errorReporting.reportError).toHaveBeenCalledWith(
      expect.objectContaining({
        message: 'Test error message',
        stack: expect.any(String),
      }),
      expect.objectContaining({
        componentStack: expect.any(String),
      })
    );
  });

  it('provides retry functionality', () => {
    const { rerender } = render(
      <ErrorBoundary>
        <ThrowError shouldThrow={true} />
      </ErrorBoundary>
    );

    const retryButton = screen.getByRole('button', { name: /try again/i });
    expect(retryButton).toBeInTheDocument();

    // Click retry button
    retryButton.click();

    // Re-render with working component
    rerender(
      <ErrorBoundary>
        <ThrowError shouldThrow={false} />
      </ErrorBoundary>
    );

    expect(screen.getByTestId('working-component')).toBeInTheDocument();
    expect(screen.queryByTestId('error-boundary-fallback')).not.toBeInTheDocument();
  });

  it('handles multiple consecutive errors', () => {
    const { rerender } = render(
      <ErrorBoundary>
        <ThrowError shouldThrow={false} />
      </ErrorBoundary>
    );

    // First error
    rerender(
      <ErrorBoundary>
        <ThrowError shouldThrow={true} />
      </ErrorBoundary>
    );

    expect(screen.getByTestId('error-boundary-fallback')).toBeInTheDocument();

    // Reset and cause another error
    const retryButton = screen.getByRole('button', { name: /try again/i });
    retryButton.click();

    rerender(
      <ErrorBoundary>
        <ThrowError shouldThrow={true} />
      </ErrorBoundary>
    );

    expect(screen.getByTestId('error-boundary-fallback')).toBeInTheDocument();
    expect(errorReporting.reportError).toHaveBeenCalledTimes(2);
  });

  it('renders custom fallback component when provided', () => {
    const CustomFallback = ({ error, resetError }: { error: Error; resetError: () => void }) => (
      <div data-testid="custom-fallback">
        <h1>Custom Error UI</h1>
        <p>{error.message}</p>
        <button onClick={resetError}>Reset</button>
      </div>
    );

    render(
      <ErrorBoundary fallback={CustomFallback}>
        <ThrowError shouldThrow={true} />
      </ErrorBoundary>
    );

    expect(screen.getByTestId('custom-fallback')).toBeInTheDocument();
    expect(screen.getByText('Custom Error UI')).toBeInTheDocument();
    expect(screen.queryByTestId('error-boundary-fallback')).not.toBeInTheDocument();
  });

  it('handles errors during error reporting gracefully', () => {
    vi.mocked(errorReporting.reportError).mockImplementation(() => {
      throw new Error('Error reporting failed');
    });

    // Should not crash even if error reporting fails
    render(
      <ErrorBoundary>
        <ThrowError shouldThrow={true} />
      </ErrorBoundary>
    );

    expect(screen.getByTestId('error-boundary-fallback')).toBeInTheDocument();
  });

  it('provides error context information', () => {
    render(
      <ErrorBoundary>
        <ThrowError shouldThrow={true} />
      </ErrorBoundary>
    );

    expect(errorReporting.reportError).toHaveBeenCalledWith(
      expect.any(Error),
      expect.objectContaining({
        componentStack: expect.stringContaining('ThrowError'),
      })
    );
  });
});
