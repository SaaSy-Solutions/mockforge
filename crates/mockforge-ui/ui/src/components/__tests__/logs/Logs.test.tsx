/**
 * @jest-environment jsdom
 */

import { render, screen, fireEvent } from '@testing-library/react';
import { describe, it, expect } from 'vitest';
import { LogEntry } from '../../logs/LogEntry';
import { LogDetails } from '../../logs/LogDetails';
import type { RequestLog } from '../../../types';

const mockLog: RequestLog = {
  id: '1',
  timestamp: '2024-01-01T12:00:00Z',
  method: 'GET',
  path: '/api/users',
  status_code: 200,
  response_time_ms: 45,
  response_size_bytes: 1024,
  headers: {},
};

describe('LogEntry', () => {
  it('renders log information', () => {
    render(<LogEntry log={mockLog} />);

    expect(screen.getByText('GET')).toBeInTheDocument();
    expect(screen.getByText('/api/users')).toBeInTheDocument();
  });

  it('applies correct status color for 2xx codes', () => {
    const { container } = render(<LogEntry log={mockLog} />);

    const statusElement = container.querySelector('.text-success-600');
    expect(statusElement).toBeInTheDocument();
  });

  it('applies correct status color for 4xx codes', () => {
    const log404 = { ...mockLog, status_code: 404 };
    const { container } = render(<LogEntry log={log404} />);

    const statusElement = container.querySelector('.text-warning-600');
    expect(statusElement).toBeInTheDocument();
  });

  it('applies correct status color for 5xx codes', () => {
    const log500 = { ...mockLog, status_code: 500 };
    const { container } = render(<LogEntry log={log500} />);

    const statusElement = container.querySelector('.text-danger-600');
    expect(statusElement).toBeInTheDocument();
  });

  it('applies correct method color for GET requests', () => {
    const { container } = render(<LogEntry log={mockLog} />);

    const methodElement = container.querySelector('.text-success-700');
    expect(methodElement).toBeInTheDocument();
  });

  it('applies correct method color for POST requests', () => {
    const postLog = { ...mockLog, method: 'POST' };
    const { container } = render(<LogEntry log={postLog} />);

    const methodElement = container.querySelector('.text-info-700');
    expect(methodElement).toBeInTheDocument();
  });

  it('applies correct method color for DELETE requests', () => {
    const deleteLog = { ...mockLog, method: 'DELETE' };
    const { container } = render(<LogEntry log={deleteLog} />);

    const methodElement = container.querySelector('.text-danger-700');
    expect(methodElement).toBeInTheDocument();
  });

  it('highlights selected log entry', () => {
    const { container } = render(<LogEntry log={mockLog} isSelected={true} />);

    const logEntry = container.firstChild;
    expect(logEntry).toHaveClass('bg-accent');
  });

  it('calls onSelect when clicked', () => {
    const mockOnSelect = vi.fn();
    render(<LogEntry log={mockLog} onSelect={mockOnSelect} />);

    const logEntry = screen.getByText('GET').closest('div');
    fireEvent.click(logEntry!);

    expect(mockOnSelect).toHaveBeenCalledWith(mockLog);
  });

  it('formats timestamp correctly', () => {
    render(<LogEntry log={mockLog} />);

    // Should display time in locale format
    const timeRegex = /\d{1,2}:\d{2}:\d{2}/;
    expect(screen.getByText(timeRegex)).toBeInTheDocument();
  });

  it('shows a forwarded gRPC call by the name of its status and marks it as proxied', () => {
    const forwarded: RequestLog = {
      ...mockLog,
      method: 'real.Greeter/SayHello',
      path: '/real.Greeter/SayHello',
      status_code: 0,
      server_type: 'gRPC',
      proxied: true,
      passthrough_target: 'http://localhost:50052',
    };
    render(<LogEntry log={forwarded} />);

    expect(screen.getByText('OK')).toHaveClass('text-success-600');
    expect(screen.getByText('OK')).toHaveAttribute('title', 'gRPC status 0');
    expect(screen.getByText('Proxied')).toHaveAttribute('title', 'http://localhost:50052');
  });

  it('shows a gRPC call that failed with the name of its status, as a failure', () => {
    const failed = { ...mockLog, status_code: 14, server_type: 'gRPC', proxied: true };
    render(<LogEntry log={failed} />);

    expect(screen.getByText('UNAVAILABLE')).toHaveClass('text-danger-600');
  });

  it('leaves an HTTP request as it was, without the mark of a forwarded call', () => {
    render(<LogEntry log={mockLog} />);

    expect(screen.getByText('200')).toBeInTheDocument();
    expect(screen.queryByText('Proxied')).not.toBeInTheDocument();
  });
});

describe('LogDetails', () => {
  const forwardedGrpcLog: RequestLog = {
    ...mockLog,
    method: 'real.Greeter/SayHello',
    path: '/real.Greeter/SayHello',
    status_code: 5,
    response_size_bytes: 23,
    server_type: 'gRPC',
    proxied: true,
    passthrough_target: 'http://localhost:50052',
  };

  it('names the gRPC status with its code and the service the call was forwarded to', () => {
    render(<LogDetails log={forwardedGrpcLog} onClose={() => {}} />);

    expect(screen.getByText('gRPC Status')).toBeInTheDocument();
    expect(screen.getByText('NOT_FOUND (5)')).toHaveClass('text-danger-600');
    expect(screen.getByText('Proxied')).toBeInTheDocument();
    expect(screen.getByText('Not mocked here: forwarded to http://localhost:50052')).toBeInTheDocument();
  });

  it('shows an HTTP request by its status code, with nothing about a forwarded call', () => {
    render(<LogDetails log={mockLog} onClose={() => {}} />);

    expect(screen.getByText('Status Code')).toBeInTheDocument();
    expect(screen.getByText('200')).toHaveClass('text-success-600');
    expect(screen.queryByText('Proxied')).not.toBeInTheDocument();
  });
});
