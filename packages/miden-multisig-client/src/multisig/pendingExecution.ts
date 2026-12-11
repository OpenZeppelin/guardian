import {
  TransactionSummary,
  type Account,
  type MidenClient,
  type TransactionRecord,
} from '@miden-sdk/miden-sdk';
import type { ProposalExecution } from '@openzeppelin/guardian-client';
import type { Proposal } from '../types/proposal.js';
import { summaryApprovalExpirationBlockNum } from '../transaction/summary.js';
import { base64ToUint8Array } from '../utils/encoding.js';

type PendingProposal = Pick<Proposal, 'nonce' | 'txSummary'>;

/**
 * What identifies the pending transaction a summary records: its notes and its approval
 * expiration, which the store keeps as the transaction's expiration block.
 */
class PendingTransactionMatch {
  private constructor(
    private readonly outputNotesCommitment: string,
    private readonly inputNoteNullifiers: string,
    private readonly expirationBlockNum: number | undefined,
  ) {}

  static of(summary: TransactionSummary): PendingTransactionMatch {
    const nullifiers = summary.inputNotes().notes().map((note) => note.note().nullifier().toHex());
    return new PendingTransactionMatch(
      summary.outputNotes().commitment().toHex(),
      nullifiers.sort().join(),
      summaryApprovalExpirationBlockNum(summary),
    );
  }

  matches(record: TransactionRecord): boolean {
    return (
      record.expirationBlockNum() === this.expirationBlockNum &&
      record.outputNotes().commitment().toHex() === this.outputNotesCommitment &&
      record.inputNoteNullifiers().map((nullifier) => nullifier.toHex()).sort().join() ===
        this.inputNoteNullifiers
    );
  }
}

/**
 * The transactions of proposals that GUARDIAN executes, recorded as pending in this client's
 * Miden store so their account and note changes, private output notes included, are local
 * before the transaction lands and a sync commits them. The store is the only record of them,
 * so they can be rolled back after a restart.
 */
export class PendingGuardianExecutions {
  constructor(
    private readonly midenClient: MidenClient,
    private readonly accountId: string,
  ) {}

  /**
   * Records `proposal`'s transaction as pending, unless `account` already reflects it, and
   * returns whether it did.
   */
  async record(proposal: PendingProposal, account: Account): Promise<boolean> {
    if (Number(account.nonce().asInt()) >= proposal.nonce) {
      return false;
    }
    await this.midenClient.transactions.insertPending(summaryOf(proposal));
    return true;
  }

  /** Rolls back the pending transaction of `proposal`, if the store holds one. */
  async discard(proposal: PendingProposal): Promise<boolean> {
    const match = PendingTransactionMatch.of(summaryOf(proposal));
    const pending = await this.midenClient.transactions.list({ account: this.accountId, status: 'pending' });
    const record = pending.find((candidate) => match.matches(candidate));
    if (record === undefined) {
      return false;
    }
    return this.midenClient.transactions.discardPending(record.id());
  }

  /**
   * Rolls back the transaction of an execution that failed before it committed to a delta
   * nonce, so it cannot land. One that failed after may still land, so it stays pending until
   * a sync commits it or it expires.
   */
  async settle(proposal: PendingProposal, execution: ProposalExecution): Promise<void> {
    if (execution.state === 'failed' && execution.deltaNonce === null) {
      await this.discard(proposal);
    }
  }
}

function summaryOf(proposal: PendingProposal): TransactionSummary {
  return TransactionSummary.deserialize(base64ToUint8Array(proposal.txSummary));
}
