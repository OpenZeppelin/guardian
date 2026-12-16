import {
  TransactionSummary,
  type Account,
  type MidenClient,
  type TransactionRecord,
} from '@miden-sdk/miden-sdk';
import type { Proposal, ProposalMetadata } from '../types/proposal.js';
import { base64ToUint8Array, bytesToHex, hexToBytes, normalizeHexWord } from '../utils/encoding.js';

type PendingProposal = Pick<Proposal, 'nonce' | 'txSummary' | 'metadata'>;

/**
 * A recording whose transaction ID could not be kept nor the transaction rolled back.
 * `transactionId` names the transaction it left pending in the store.
 */
export class UnkeptPendingTransactionError extends Error {
  constructor(
    readonly transactionId: string,
    cause: unknown,
    readonly rollback: unknown,
  ) {
    super(`The pending transaction ${transactionId} could not be kept nor rolled back`, { cause });
    this.name = 'UnkeptPendingTransactionError';
  }
}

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
   * rolled back, since nothing could find it again by its proposal; when that rollback fails too,
   * it throws {@link UnkeptPendingTransactionError}, which names the transaction left pending.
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
      try {
        await this.midenClient.transactions.discardPending(inserted);
      } catch (rollback) {
        throw new UnkeptPendingTransactionError(transactionId, error, rollback);
      }
      throw error;
    }
    await this.keepVerifiedMetadata(proposalId, proposal.metadata);
    return transactionId;
  }

  /**
   * Whether a pending transaction is recorded for `proposalId` and `metadata` is the metadata
   * the proposal was verified with when it was recorded. While it is, the proposal counts as
   * verified: the recorded transaction moved the account past the state it is rebuilt on.
   */
  async holdsVerified(proposalId: string, metadata: ProposalMetadata): Promise<boolean> {
    const kept = await this.midenClient.settings.get<ArrayLike<number>>(this.metadataKeyOf(proposalId));
    if (kept === null || new TextDecoder().decode(Uint8Array.from(kept)) !== metadataFingerprint(metadata)) {
      return false;
    }
    return (await this.find(proposalId)) !== undefined;
  }

  /**
   * Keeps the fingerprint of the metadata the recorded proposal was verified with. Without it the
   * proposal is only verified again by rebuilding it, so a failure is logged.
   */
  private async keepVerifiedMetadata(proposalId: string, metadata: ProposalMetadata): Promise<void> {
    await this.midenClient.settings
      .set(this.metadataKeyOf(proposalId), new TextEncoder().encode(metadataFingerprint(metadata)))
      .catch((error) => console.warn(`Keeping the verified metadata of ${proposalId} failed`, error));
  }

  private async forget(proposalId: string): Promise<void> {
    await this.midenClient.settings.remove(this.metadataKeyOf(proposalId)).catch(() => undefined);
    await this.midenClient.settings.remove(this.keyOf(proposalId));
  }

  /** The pending transaction recorded for `proposalId`, if the store still holds it. */
  async find(proposalId: string): Promise<TransactionRecord | undefined> {
    const transactionId = await this.keptTransactionId(proposalId);
    if (transactionId === null) {
      return undefined;
    }
    const pending = await this.midenClient.transactions.list({ account: this.accountId, status: 'pending' });
    const record = pending.find((candidate) => normalizeHexWord(candidate.id().toHex()) === transactionId);
    if (record === undefined) {
      await this.forget(proposalId);
    }
    return record;
  }

  /**
   * Rolls back the pending transaction recorded for `proposalId`, if the store holds it. Its key
   * is removed only while it still names that transaction, so a newer recording stays findable.
   */
  async discard(proposalId: string): Promise<boolean> {
    const record = await this.find(proposalId);
    if (record === undefined) {
      return false;
    }
    const transactionId = normalizeHexWord(record.id().toHex());
    const discarded = await this.midenClient.transactions.discardPending(record.id());
    if ((await this.keptTransactionId(proposalId)) === transactionId) {
      await this.forget(proposalId);
    }
    return discarded;
  }

  /**
   * Rolls back the pending transaction a request recorded, by its ID, and forgets its proposal's
   * key while the key still names it.
   */
  async discardRecorded(proposalId: string, transactionId: string): Promise<boolean> {
    const discarded = await this.midenClient.transactions.discardPending(normalizeHexWord(transactionId));
    if ((await this.keptTransactionId(proposalId)) === normalizeHexWord(transactionId)) {
      await this.forget(proposalId);
    }
    return discarded;
  }

  private async keptTransactionId(proposalId: string): Promise<string | null> {
    const kept = await this.midenClient.settings.get<ArrayLike<number>>(this.keyOf(proposalId));
    return kept === null ? null : normalizeHexWord(bytesToHex(Uint8Array.from(kept)));
  }

  private metadataKeyOf(proposalId: string): string {
    return `${this.keyOf(proposalId)}/metadata`;
  }

  private keyOf(proposalId: string): string {
    return `guardian-pending-execution/${this.accountId.toLowerCase()}/${normalizeHexWord(proposalId)}`;
  }
}

function summaryOf(proposal: PendingProposal): TransactionSummary {
  return TransactionSummary.deserialize(base64ToUint8Array(proposal.txSummary));
}

/**
 * `metadata` as canonical JSON: keys sorted, absent fields dropped and hex lowercased. Two copies
 * of a proposal's metadata describe the same transaction when their fingerprints are equal.
 */
export function metadataFingerprint(metadata: ProposalMetadata): string {
  return JSON.stringify(canonical(metadata));
}

function canonical(value: unknown): unknown {
  if (Array.isArray(value)) {
    return value.map(canonical);
  }
  if (typeof value === 'string') {
    return /^0x[0-9a-fA-F]+$/.test(value) ? value.toLowerCase() : value;
  }
  if (value !== null && typeof value === 'object') {
    return Object.fromEntries(
      Object.entries(value)
        .filter(([, field]) => field !== undefined)
        .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
        .map(([key, field]) => [key, canonical(field)]),
    );
  }
  return value;
}
