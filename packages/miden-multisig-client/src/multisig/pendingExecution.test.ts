import { describe, expect, it, vi } from 'vitest';
import { TransactionSummary, type Account, type MidenClient, type TransactionRecord } from '@miden-sdk/miden-sdk';

import { PendingGuardianExecutions } from './pendingExecution.js';
import { hexToBytes } from '../utils/encoding.js';

vi.mock('@miden-sdk/miden-sdk', () => ({
  TransactionSummary: { deserialize: vi.fn() },
}));

const ACCOUNT_ID = '0xAccount';
const PROPOSAL_ID = '0x' + '12'.repeat(32);
const KEY = `guardian-pending-execution/0xaccount/${PROPOSAL_ID}`;
const word = (byte: string) => '0x' + byte.repeat(32);
const ORDER_TX = word('0a');
const OTHER_TX = word('0b');

const hex = (value: string) => ({ toHex: () => value });

function transaction(id: string): TransactionRecord {
  return { id: () => hex(id) } as never;
}

function midenClient({ pending = [] as TransactionRecord[], stored = null as string | null } = {}) {
  const values = new Map<string, number[]>(stored === null ? [] : [[KEY, [...hexToBytes(stored)]]]);
  const transactions = {
    insertPending: vi.fn().mockResolvedValue(hex(ORDER_TX.toUpperCase().replace('0X', '0x'))),
    discardPending: vi.fn().mockResolvedValue(true),
    list: vi.fn().mockResolvedValue(pending),
  };
  const settings = {
    get: vi.fn(async (key: string) => values.get(key) ?? null),
    set: vi.fn(async (key: string, value: Uint8Array) => void values.set(key, [...value])),
    remove: vi.fn(async (key: string) => void values.delete(key)),
  };
  return { client: { transactions, settings } as unknown as MidenClient, transactions, settings, values };
}

const BASE = word('ab');

function accountAtNonce(nonce: number, commitment = BASE): Account {
  return {
    nonce: () => ({ asInt: () => BigInt(nonce) }),
    to_commitment: () => hex(commitment),
  } as never;
}

const pinnedTo = (base: string) => vi.fn().mockResolvedValue(base);

const proposal = { nonce: 5, txSummary: 'AQID' };

const executions = (client: MidenClient) => new PendingGuardianExecutions(client, ACCOUNT_ID);

describe('PendingGuardianExecutions', () => {
  it("records the summary of a proposal the account has not applied and keeps its ID under the proposal", async () => {
    const { client, transactions, values } = midenClient();
    const recorded = { summary: true } as never;
    vi.mocked(TransactionSummary.deserialize).mockReturnValue(recorded);

    await expect(
      executions(client).record(PROPOSAL_ID.toUpperCase().replace('0X', '0x'), proposal, accountAtNonce(4), pinnedTo(BASE)),
    ).resolves.toBe(ORDER_TX);

    expect(TransactionSummary.deserialize).toHaveBeenCalledWith(new Uint8Array([1, 2, 3]));
    expect(transactions.insertPending).toHaveBeenCalledWith(recorded);
    expect([...values]).toEqual([[KEY, [...hexToBytes(ORDER_TX)]]]);
  });

  it('rolls back a recorded transaction whose ID it cannot keep', async () => {
    const { client, transactions, settings } = midenClient();
    settings.set.mockRejectedValueOnce(new Error('the store is full'));

    await expect(executions(client).record(PROPOSAL_ID, proposal, accountAtNonce(4), pinnedTo(BASE))).rejects.toThrow(
      'the store is full',
    );

    expect(transactions.discardPending).toHaveBeenCalledWith(await transactions.insertPending.mock.results[0].value);
  });

  it('compares the pinned base and the account commitment as normalized words', async () => {
    const { client, transactions } = midenClient();

    await expect(
      executions(client).record(PROPOSAL_ID, proposal, accountAtNonce(4, BASE.toUpperCase().replace('0X', '0x')), pinnedTo('ab'.repeat(32))),
    ).resolves.toBe(ORDER_TX);

    expect(transactions.insertPending).toHaveBeenCalledTimes(1);
  });

  it('skips a proposal the account already reflects without reading its pinned base', async () => {
    const { client, transactions } = midenClient();
    const readPinnedBase = pinnedTo(BASE);

    await expect(executions(client).record(PROPOSAL_ID, proposal, accountAtNonce(5), readPinnedBase)).resolves.toBeNull();

    expect(readPinnedBase).not.toHaveBeenCalled();
    expect(transactions.insertPending).not.toHaveBeenCalled();
  });

  it('skips a proposal pinned to a state the account is not at', async () => {
    const { client, transactions, settings } = midenClient();

    await expect(
      executions(client).record(PROPOSAL_ID, proposal, accountAtNonce(3, word('cd')), pinnedTo(BASE)),
    ).resolves.toBeNull();

    expect(transactions.insertPending).not.toHaveBeenCalled();
    expect(settings.set).not.toHaveBeenCalled();
  });

  it("finds the account's pending transaction recorded for the proposal, not another with the same notes", async () => {
    const { client, transactions } = midenClient({
      pending: [transaction(OTHER_TX), transaction(ORDER_TX.toUpperCase().replace('0X', '0x'))],
      stored: ORDER_TX,
    });

    const found = await executions(client).find(PROPOSAL_ID);

    expect(found?.id().toHex().toLowerCase()).toBe(ORDER_TX);
    expect(transactions.list).toHaveBeenCalledWith({ account: ACCOUNT_ID, status: 'pending' });
  });

  it('finds nothing, without reading the store, for a proposal it recorded nothing for', async () => {
    const { client, transactions } = midenClient({ pending: [transaction(ORDER_TX)] });

    await expect(executions(client).find(PROPOSAL_ID)).resolves.toBeUndefined();

    expect(transactions.list).not.toHaveBeenCalled();
  });

  it('forgets a recorded transaction the store no longer holds as pending', async () => {
    const { client, values } = midenClient({ pending: [transaction(OTHER_TX)], stored: ORDER_TX });

    await expect(executions(client).find(PROPOSAL_ID)).resolves.toBeUndefined();

    expect(values.size).toBe(0);
  });

  it('discards the transaction recorded for the proposal and forgets it', async () => {
    const { client, transactions, values } = midenClient({
      pending: [transaction(OTHER_TX), transaction(ORDER_TX)],
      stored: ORDER_TX,
    });

    await expect(executions(client).discard(PROPOSAL_ID)).resolves.toBe(true);

    expect(transactions.discardPending).toHaveBeenCalledTimes(1);
    expect(vi.mocked(transactions.discardPending).mock.calls[0][0].toHex()).toBe(ORDER_TX);
    expect(values.size).toBe(0);
  });

  it('keeps the key of a newer recording made while it discarded', async () => {
    const { client, transactions, values } = midenClient({ pending: [transaction(ORDER_TX)], stored: ORDER_TX });
    transactions.discardPending.mockImplementationOnce(async () => {
      values.set(KEY, [...hexToBytes(OTHER_TX)]);
      return true;
    });

    await expect(executions(client).discard(PROPOSAL_ID)).resolves.toBe(true);

    expect(values.get(KEY)).toEqual([...hexToBytes(OTHER_TX)]);
  });

  it('returns the ID of a transaction it could neither keep nor roll back', async () => {
    const { client, transactions, settings } = midenClient();
    settings.set.mockRejectedValueOnce(new Error('settings are unavailable'));
    transactions.discardPending.mockRejectedValueOnce(new Error('the store is closed'));
    vi.spyOn(console, 'warn').mockImplementation(() => undefined);

    await expect(
      executions(client).record(PROPOSAL_ID, proposal, accountAtNonce(4), pinnedTo(BASE)),
    ).resolves.toBe(ORDER_TX);
  });

  it('discards a recorded transaction by its ID and keeps a key naming another one', async () => {
    const { client, transactions, values } = midenClient({ stored: OTHER_TX });

    await expect(executions(client).discardRecorded(PROPOSAL_ID, ORDER_TX)).resolves.toBe(true);

    expect(transactions.discardPending).toHaveBeenCalledWith(ORDER_TX);
    expect(values.get(KEY)).toEqual([...hexToBytes(OTHER_TX)]);
  });

  it('discards a recorded transaction by its ID and forgets the key naming it', async () => {
    const { client, values } = midenClient({ stored: ORDER_TX });

    await expect(executions(client).discardRecorded(PROPOSAL_ID, ORDER_TX)).resolves.toBe(true);

    expect(values.size).toBe(0);
  });

  it('discards nothing for a proposal it recorded nothing for', async () => {
    const { client, transactions } = midenClient({ pending: [transaction(ORDER_TX)] });

    await expect(executions(client).discard(PROPOSAL_ID)).resolves.toBe(false);

    expect(transactions.discardPending).not.toHaveBeenCalled();
  });
});
