import { GuardianHttpError } from '@openzeppelin/guardian-client';

/**
 * Whether GUARDIAN answered an execution request with a refusal that proves the request started
 * nothing: a client error carrying a GUARDIAN code, but not a busy one, which another request
 * holding the account may cause. A server error may come after the execution started.
 */
export function isConclusiveRefusal(error: unknown): boolean {
  return (
    error instanceof GuardianHttpError &&
    error.rawCode !== null &&
    error.status >= 400 &&
    error.status < 500 &&
    error.code !== 'execution_busy'
  );
}

/**
 * An execution request failed in a way that may have started an execution: its answer was lost,
 * or GUARDIAN was busy. The proposal's transaction stays recorded as pending in the Miden store:
 * follow the execution with `executionStatus`, and roll the transaction back with
 * `discardPendingExecution` once the app decides it can no longer land.
 * `cause` is the request's error, as the request would report it. Mirrors the Rust SDK's
 * `MultisigError::GuardianExecutionInDoubt`.
 */
export class GuardianExecutionInDoubtError extends Error {
  readonly proposalId: string;
  readonly pendingTransactionId: string;

  constructor(details: { proposalId: string; pendingTransactionId: string; cause: unknown }) {
    super(
      `GUARDIAN may be executing proposal ${details.proposalId}: the request failed, so transaction ` +
        `${details.pendingTransactionId} stays pending`,
      { cause: details.cause },
    );
    this.name = 'GuardianExecutionInDoubtError';
    this.proposalId = details.proposalId;
    this.pendingTransactionId = details.pendingTransactionId;
  }
}
