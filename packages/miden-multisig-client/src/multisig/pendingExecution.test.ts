import { describe, expect, it, vi } from 'vitest';
import { TransactionSummary, type Account, type MidenClient, type TransactionRecord } from '@miden-sdk/miden-sdk';
import type { ProposalExecution } from '@openzeppelin/guardian-client';

import { PendingGuardianExecutions } from './pendingExecution.js';

vi.mock('@miden-sdk/miden-sdk', () => ({
  TransactionSummary: { deserialize: vi.fn() },
}));

const ACCOUNT_ID = '0xaccount';

interface Fingerprint {
  outputNotes: string;
  nullifiers: string[];
  expiration: number;
}

const ORDER: Fingerprint = { outputNotes: '0xout', nullifiers: ['0xb', '0xa'], expiration: 120 };

const hex = (value: string) => ({ toHex: () => value });

function summary({ outputNotes, nullifiers, expiration }: Fingerprint): TransactionSummary {
  return {
    outputNotes: () => ({ commitment: () => hex(outputNotes) }),
    inputNotes: () => ({ notes: () => nullifiers.map((nullifier) => ({ note: () => ({ nullifier: () => hex(nullifier) }) })) }),
    userParams: () => [{ asInt: () => BigInt(expiration) }],
  } as never;
}

function transaction(id: string, { outputNotes, nullifiers, expiration }: Fingerprint): TransactionRecord {
  return {
    id: () => hex(id),
    expirationBlockNum: () => expiration,
    outputNotes: () => ({ commitment: () => hex(outputNotes) }),
    inputNoteNullifiers: () => [...nullifiers].reverse().map(hex),
  } as never;
}

function midenClient(pending: TransactionRecord[] = []) {
  const transactions = {
    insertPending: vi.fn().mockResolvedValue(hex('0xinserted')),
    discardPending: vi.fn().mockResolvedValue(true),
    list: vi.fn().mockResolvedValue(pending),
  };
  return { client: { transactions } as unknown as MidenClient, transactions };
}

function accountAtNonce(nonce: number): Account {
  return { nonce: () => ({ asInt: () => BigInt(nonce) }) } as never;
}

const proposal = { nonce: 5, txSummary: 'AQID' };

function proposalOf(fingerprint: Fingerprint) {
  vi.mocked(TransactionSummary.deserialize).mockReturnValue(summary(fingerprint));
  return proposal;
}

function execution(state: ProposalExecution['state'], deltaNonce: number | null): ProposalExecution {
  return {
    accountId: ACCOUNT_ID,
    proposalId: '0xproposal',
    state,
    error: null,
    deltaNonce,
    newlyAccepted: true,
    proposalExists: true,
    ignoredSignatures: 0,
    updatedAt: '2026-12-11T00:00:00Z',
  };
}

describe('PendingGuardianExecutions', () => {
  it('records the summary of a proposal the account has not applied', async () => {
    const { client, transactions } = midenClient();
    const recorded = summary(ORDER);
    vi.mocked(TransactionSummary.deserialize).mockReturnValue(recorded);

    await expect(new PendingGuardianExecutions(client, ACCOUNT_ID).record(proposal, accountAtNonce(4))).resolves.toBe(true);

    expect(TransactionSummary.deserialize).toHaveBeenCalledWith(new Uint8Array([1, 2, 3]));
    expect(transactions.insertPending).toHaveBeenCalledWith(recorded);
  });

  it('skips a proposal the account already reflects', async () => {
    const { client, transactions } = midenClient();

    await expect(
      new PendingGuardianExecutions(client, ACCOUNT_ID).record(proposalOf(ORDER), accountAtNonce(5)),
    ).resolves.toBe(false);

    expect(transactions.insertPending).not.toHaveBeenCalled();
  });

  it("discards the account's pending transaction that matches the proposal", async () => {
    const other = { ...ORDER, outputNotes: '0xother' };
    const { client, transactions } = midenClient([transaction('0xother', other), transaction('0xorder', ORDER)]);

    await expect(new PendingGuardianExecutions(client, ACCOUNT_ID).discard(proposalOf(ORDER))).resolves.toBe(true);

    expect(transactions.list).toHaveBeenCalledWith({ account: ACCOUNT_ID, status: 'pending' });
    expect(transactions.discardPending).toHaveBeenCalledTimes(1);
    expect(vi.mocked(transactions.discardPending).mock.calls[0][0].toHex()).toBe('0xorder');
  });

  it.each([
    ['output notes', { ...ORDER, outputNotes: '0xother' }],
    ['input notes', { ...ORDER, nullifiers: ['0xa'] }],
    ['expiration', { ...ORDER, expiration: 121 }],
  ])('discards nothing when no pending transaction has the same %s', async (_, stored) => {
    const { client, transactions } = midenClient([transaction('0xstored', stored)]);

    await expect(new PendingGuardianExecutions(client, ACCOUNT_ID).discard(proposalOf(ORDER))).resolves.toBe(false);

    expect(transactions.discardPending).not.toHaveBeenCalled();
  });

  it('discards a transaction whose execution failed before it committed to a delta nonce', async () => {
    const { client, transactions } = midenClient([transaction('0xorder', ORDER)]);

    await new PendingGuardianExecutions(client, ACCOUNT_ID).settle(proposalOf(ORDER), execution('failed', null));

    expect(transactions.discardPending).toHaveBeenCalledTimes(1);
  });

  it.each([
    ['a failure after the delta nonce', execution('failed', 5)],
    ['a committed execution', execution('committed', 5)],
  ])('keeps the transaction pending on %s', async (_, settled) => {
    const { client, transactions } = midenClient([transaction('0xorder', ORDER)]);

    await new PendingGuardianExecutions(client, ACCOUNT_ID).settle(proposalOf(ORDER), settled);

    expect(transactions.list).not.toHaveBeenCalled();
    expect(transactions.discardPending).not.toHaveBeenCalled();
  });
});
