import { describe, it, expect } from 'vitest';
import { callSucceeded, formatStatus, isGrpcCall } from '../requestLog';

describe('requestLog', () => {
  it('tells a gRPC call from the server that took it', () => {
    expect(isGrpcCall({ server_type: 'gRPC' })).toBe(true);
    expect(isGrpcCall({ server_type: 'HTTP' })).toBe(false);
    expect(isGrpcCall({})).toBe(false);
  });

  it('reads the status of an HTTP request by its range', () => {
    expect(callSucceeded({ status_code: 200 })).toBe(true);
    expect(callSucceeded({ status_code: 302 })).toBe(true);
    expect(callSucceeded({ status_code: 404 })).toBe(false);
    expect(callSucceeded({ status_code: 500 })).toBe(false);
    expect(formatStatus({ status_code: 404 })).toBe('404');
  });

  it('reads the status of a gRPC call by its code, where only OK succeeds', () => {
    const ok = { status_code: 0, server_type: 'gRPC' };
    const notFound = { status_code: 5, server_type: 'gRPC' };
    const unavailable = { status_code: 14, server_type: 'gRPC' };

    expect(callSucceeded(ok)).toBe(true);
    expect(callSucceeded(notFound)).toBe(false);
    expect(callSucceeded(unavailable)).toBe(false);
    expect(formatStatus(ok)).toBe('OK');
    expect(formatStatus(notFound)).toBe('NOT_FOUND');
    expect(formatStatus(unavailable)).toBe('UNAVAILABLE');
    expect(formatStatus({ status_code: 99, server_type: 'gRPC' })).toBe('UNKNOWN (99)');
  });
});
