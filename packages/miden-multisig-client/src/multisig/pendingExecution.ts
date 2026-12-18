import {
  TransactionSummary,
  type Account,
  type MidenClient,
  type TransactionRecord,
} from '@miden-sdk/miden-sdk';
import type { ProposalExecution } from '@openzeppelin/guardian-client';
import { ApprovalConfig } from './approvalConfig.js';
import type { Proposal, ProposalMetadata } from '../types/proposal.js';
import { base64ToUint8Array, bytesToHex, hexToBytes, normalizeHexWord } from '../utils/encoding.js';

type PendingProposal = Pick<Proposal, 'nonce' | 'txSummary' | 'metadata'>;

/** A listed proposal: its ID and the nonce it executes at. */
export interface ListedProposal {
  id: string;
  nonce: number;
}

const pendingChangeQueues = new WeakMap<MidenClient, Map<string, Promise<unknown>>>();

/** GUARDIAN's canonical head: the nonce and commitment of the account state it holds canonical. */
export interface CanonicalHead {
  nonce: bigint;
  commitment: string;
}

/** The chain reads settling a superseded pending transaction takes. */
export interface ChainReads {
  /** The account's on-chain commitment, or `null` when the node holds none. */
  readCommitment: () => Promise<string | null>;
  /** Syncs the store with the chain, committing the pending transactions that landed. */
  sync: () => Promise<void>;
}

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
   * Runs `change` after every pending-transaction change queued before it for this account in the
   * same Miden client, whichever `Multisig` or `MultisigClient` queued it, so recordings, discards
   * and settlements each see the store the one before left.
   */
  queue<T>(change: () => Promise<T>): Promise<T> {
    const queues = pendingChangeQueues.get(this.midenClient) ?? new Map<string, Promise<unknown>>();
    pendingChangeQueues.set(this.midenClient, queues);
    const key = this.accountId.toLowerCase();
    const queued = (queues.get(key) ?? Promise.resolve()).then(change);
    queues.set(key, queued.catch(() => undefined));
    return queued;
  }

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
    await this.keepApprovalConfig(proposalId, account);
    return transactionId;
  }

  /**
   * Keeps the signers and thresholds `account` had before the recorded transaction, the config
   * the proposals at its nonce were approved under, which the transaction may change. Without it a
   * listing checks those proposals against the changed config, so a failure is logged.
   */
  private async keepApprovalConfig(proposalId: string, account: Account): Promise<void> {
    try {
      const json = ApprovalConfig.fromAccount(account).toJson();
      await this.midenClient.settings.set(this.approvalConfigKeyOf(proposalId), new TextEncoder().encode(json));
    } catch (error) {
      console.warn(`Keeping the approval config of ${proposalId} failed`, error);
    }
  }

  /**
   * The config the account had before each pending transaction recorded for one of `proposals`,
   * by the nonce the proposal executes at: the config every proposal at that nonce was approved
   * under. An entry that cannot be read is logged and left out.
   */
  async approvalConfigsAt(proposals: ListedProposal[]): Promise<Map<number, ApprovalConfig>> {
    const configs = new Map<number, ApprovalConfig>();
    for (const proposal of proposals) {
      try {
        const config = await this.keptApprovalConfig(proposal.id);
        if (config !== null) {
          configs.set(proposal.nonce, config);
        }
      } catch (error) {
        console.warn(`Reading the approval config of ${proposal.id} failed`, error);
      }
    }
    return configs;
  }

  private async keptApprovalConfig(proposalId: string): Promise<ApprovalConfig | null> {
    const kept = await this.midenClient.settings.get<ArrayLike<number>>(this.approvalConfigKeyOf(proposalId));
    if (kept === null || (await this.find(proposalId)) === undefined) {
      return null;
    }
    return ApprovalConfig.fromJson(new TextDecoder().decode(Uint8Array.from(kept)));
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

  /**
   * Forgets the attempt kept for `proposalId` before a request whose answer may never arrive, so
   * a failure of an earlier attempt is never taken for one of the attempt it starts or joins, and
   * returns it, for a request that provably started nothing to keep again. Throws when the
   * attempt cannot be forgotten: a request sent while it is still kept could have its answer lost,
   * and a failure of the kept attempt would then roll back a transaction the new one may still land.
   */
  async takeAttempt(proposalId: string): Promise<number | null> {
    const kept = await this.requestedAttempt(proposalId);
    if (kept !== null) {
      await this.midenClient.settings.remove(this.attemptKeyOf(proposalId));
    }
    return kept;
  }

  /** Keeps the attempt GUARDIAN reported for a request while a transaction is recorded for it. */
  async keepAttempt(proposalId: string, attempt: number | null): Promise<void> {
    if (attempt === null || (await this.find(proposalId)) === undefined) {
      return;
    }
    await this.midenClient.settings
      .set(this.attemptKeyOf(proposalId), new TextEncoder().encode(String(attempt)))
      .catch((error) => console.warn(`Keeping the requested attempt of ${proposalId} failed`, error));
  }

  /**
   * Rolls back the pending transaction recorded for `proposalId` when its `failed` execution
   * failed the attempt last requested or a later one, and returns whether it did. Any other
   * execution leaves the transaction: a failure of an earlier attempt, or one when no attempt is
   * known, says nothing about the attempt the transaction may still land with.
   */
  async discardFailed(proposalId: string, execution: ProposalExecution): Promise<boolean> {
    if (execution.state !== 'failed' || execution.attempt === null) {
      return false;
    }
    const requested = await this.requestedAttempt(proposalId);
    if (requested === null || execution.attempt < requested) {
      return false;
    }
    return this.discard(proposalId);
  }

  private async requestedAttempt(proposalId: string): Promise<number | null> {
    const kept = await this.midenClient.settings.get<ArrayLike<number>>(this.attemptKeyOf(proposalId));
    return kept === null ? null : Number(new TextDecoder().decode(Uint8Array.from(kept)));
  }

  private async forget(proposalId: string): Promise<void> {
    await this.midenClient.settings.remove(this.metadataKeyOf(proposalId)).catch(() => undefined);
    await this.midenClient.settings.remove(this.attemptKeyOf(proposalId)).catch(() => undefined);
    await this.midenClient.settings.remove(this.approvalConfigKeyOf(proposalId)).catch(() => undefined);
    await this.midenClient.settings.remove(this.keyOf(proposalId));
  }

  /**
   * Settles the pending transaction `localAccount` reflects, a GUARDIAN execution left over for
   * example, once the chain holds GUARDIAN's canonical `head` at another commitment and a nonce
   * at or above the local one. At the same nonce another transaction landed there, so it is
   * rolled back. Ahead of it, the chain is synced first, which commits the transaction if it was
   * the one that landed; one still pending after that did not land and is rolled back. Returns
   * whether the store changed.
   */
  async settleSuperseded(localAccount: Account, head: CanonicalHead, chain: ChainReads): Promise<boolean> {
    const localNonce = localAccount.nonce().asInt();
    const localCommitment = normalizeHexWord(localAccount.to_commitment().toHex());
    if (head.nonce < localNonce || normalizeHexWord(head.commitment) === localCommitment) {
      return false;
    }
    const superseded = await this.pendingAt(localCommitment);
    if (superseded === undefined) {
      return false;
    }
    const onChain = await chain.readCommitment();
    if (onChain === null || normalizeHexWord(onChain) !== normalizeHexWord(head.commitment)) {
      return false;
    }
    if (head.nonce > localNonce) {
      await chain.sync();
      const stillPending = await this.pendingAt(localCommitment);
      if (stillPending === undefined || !sameTransaction(stillPending, superseded)) {
        return true;
      }
    }
    return this.midenClient.transactions.discardPending(superseded.id());
  }

  /** The account's pending transaction that leaves it at `commitment`, if any. */
  private async pendingAt(commitment: string): Promise<TransactionRecord | undefined> {
    const pending = await this.midenClient.transactions.list({ account: this.accountId, status: 'pending' });
    return pending.find((record) => normalizeHexWord(record.finalAccountState().toHex()) === commitment);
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

  private attemptKeyOf(proposalId: string): string {
    return `${this.keyOf(proposalId)}/attempt`;
  }

  private approvalConfigKeyOf(proposalId: string): string {
    return `${this.keyOf(proposalId)}/approval-config`;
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

type MetadataField = ProposalMetadata extends infer Metadata
  ? Metadata extends unknown
    ? keyof Metadata
    : never
  : never;

/**
 * Whether each metadata field describes the transaction, as the Rust SDK's
 * `ProposalMetadata::fingerprint` lists them. The description and the legacy chain anchor do not.
 */
const DESCRIBES_TRANSACTION: Record<MetadataField, boolean> = {
  proposalType: true,
  rawProposalType: true,
  description: false,
  saltHex: true,
  requiredSignatures: true,
  boundBlockNum: true,
  chainAnchor: false,
  targetThreshold: true,
  targetSignerCommitments: true,
  targetSignerSchemes: true,
  newGuardianPubkey: true,
  newGuardianEndpoint: true,
  targetProcedure: true,
  noteIds: true,
  metadataVersion: true,
  notes: true,
  recipientId: true,
  faucetId: true,
  amount: true,
  noteType: true,
  reclaimHeight: true,
  timelockHeight: true,
};

/**
 * The metadata fields that describe the transaction, as canonical JSON: keys sorted, absent
 * fields dropped and hex lowercased. Two copies of a proposal's metadata describe the same
 * transaction when their fingerprints are equal. Mirrors the Rust SDK's
 * `ProposalMetadata::fingerprint`.
 */
export function metadataFingerprint(metadata: ProposalMetadata): string {
  const transactionFields = Object.entries(metadata).filter(
    ([field]) => DESCRIBES_TRANSACTION[field as MetadataField] === true,
  );
  return JSON.stringify(canonical(Object.fromEntries(transactionFields)));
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

function sameTransaction(left: TransactionRecord, right: TransactionRecord): boolean {
  return normalizeHexWord(left.id().toHex()) === normalizeHexWord(right.id().toHex());
}
