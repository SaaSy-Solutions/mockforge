import type { RequestLog } from '../types';

const GRPC_STATUS_NAMES = [
  'OK',
  'CANCELLED',
  'UNKNOWN',
  'INVALID_ARGUMENT',
  'DEADLINE_EXCEEDED',
  'NOT_FOUND',
  'ALREADY_EXISTS',
  'PERMISSION_DENIED',
  'RESOURCE_EXHAUSTED',
  'FAILED_PRECONDITION',
  'ABORTED',
  'OUT_OF_RANGE',
  'UNIMPLEMENTED',
  'INTERNAL',
  'UNAVAILABLE',
  'DATA_LOSS',
  'UNAUTHENTICATED',
] as const;

type StatusFields = Pick<RequestLog, 'status_code' | 'server_type'>;

/** True for a gRPC call, whose `status_code` is a gRPC status code and not an HTTP one. */
export const isGrpcCall = (log: Pick<RequestLog, 'server_type'>): boolean => log.server_type === 'gRPC';

/** Whether the call succeeded: 2xx or 3xx for HTTP, `OK` for gRPC. */
export const callSucceeded = (log: StatusFields): boolean =>
  isGrpcCall(log) ? log.status_code === 0 : log.status_code >= 200 && log.status_code < 400;

/** The status as a short label: the number for HTTP, the name of the status for gRPC. */
export const formatStatus = (log: StatusFields): string =>
  isGrpcCall(log) ? (GRPC_STATUS_NAMES[log.status_code] ?? `UNKNOWN (${log.status_code})`) : String(log.status_code);
