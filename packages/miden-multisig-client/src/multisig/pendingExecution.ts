import {
  TransactionSummary,
  type Account,
  type MidenClient,
  type TransactionRecord,
} from '@miden-sdk/miden-sdk';
import type { Proposal } from '../types/proposal.js';
import { base64ToUint8Array, bytesToHex, hexToBytes, normalizeHexWord } from '../utils/encoding.js';

type PendingProposal = Pick<Proposal, 'nonce' | 'txSummary'>;

/**
 * The transactions of proposals that GUARDIAN executes, recorded as pending in this client's
 * Miden store so their account and note changes, private output notes included, are local
 * before the transaction lands and a sync commits them. Each record's transaction ID is kept in
 * the store's settings under its proposal, as its bytes, so a record is found and rolled back by that ID, after
 * a restart too: the transactions of competing proposals can share their notes and expiration,
 * and only the ID tells them apart. Mirrors the Rust SDK's pending executions.
 */
export class PendingGuardianExecutions {
  constructor(
    private readonly midenClient: MidenClient,
    private readonly accountId: string,
  ) {}

  /**
   * Records `proposal`'s transaction as pending and returns its ID, or `null` when it does not.
   * It records only when `account` is at the state GUARDIAN pinned the proposal to, which
   * `readPinnedBase` returns: on any other state the summary would not apply as executed, and
   * the client catches up on its next sync instead. A transaction whose ID cannot be kept is
   * rolled back, since nothing could find it again.
   */
  async record(
    proposalId: string,
    proposal: PendingProposal,
    account: Account,
    readPinnedBase: () => Promise<string>,
  ): Promise<string | null> {
    if (Number(account.nonce().asInt()) >= proposal.nonce) {
      return null;
    }
    const pinnedBase = normalizeHexWord(await readPinnedBase());
    if (normalizeHexWord(account.to_commitment().toHex()) !== pinnedBase) {
      return null;
    }
    const inserted = await this.midenClient.transactions.insertPending(summaryOf(proposal));
    const transactionId = normalizeHexWord(inserted.toHex());
    try {
      await this.midenClient.settings.set(this.keyOf(proposalId), hexToBytes(transactionId));
    } catch (error) {
      await this.midenClient.transactions.discardPending(inserted).catch(() => false);
      throw error;
    }
    return transactionId;
  }

  /** The pending transaction recorded for `proposalId`, if the store still holds it. */
  async find(proposalId: string): Promise<TransactionRecord | undefined> {
    const key = this.keyOf(proposalId);
    const kept = await this.midenClient.settings.get<ArrayLike<number>>(key);
    if (kept === null) {
      return undefined;
    }
    const transactionId = normalizeHexWord(bytesToHex(Uint8Array.from(kept)));
    const pending = await this.midenClient.transactions.list({ account: this.accountId, status: 'pending' });
    const record = pending.find((candidate) => normalizeHexWord(candidate.id().toHex()) === transactionId);
    if (record === undefined) {
      await this.midenClient.settings.remove(key);
    }
    return record;
  }

  /** Rolls back the pending transaction recorded for `proposalId`, if the store holds it. */
  async discard(proposalId: string): Promise<boolean> {
    const record = await this.find(proposalId);
    if (record === undefined) {
      return false;
    }
    const discarded = await this.midenClient.transactions.discardPending(record.id());
    await this.midenClient.settings.remove(this.keyOf(proposalId));
    return discarded;
  }

  private keyOf(proposalId: string): string {
    return `guardian-pending-execution/${this.accountId.toLowerCase()}/${normalizeHexWord(proposalId)}`;
  }
}

function summaryOf(proposal: PendingProposal): TransactionSummary {
  return TransactionSummary.deserialize(base64ToUint8Array(proposal.txSummary));
}
