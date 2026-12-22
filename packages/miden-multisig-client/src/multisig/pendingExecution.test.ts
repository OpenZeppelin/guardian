import { describe, expect, it, vi } from 'vitest';
import { TransactionSummary, type Account, type MidenClient, type TransactionRecord } from '@miden-sdk/miden-sdk';

import { PendingGuardianExecutions, UnkeptPendingTransactionError, metadataFingerprint } from './pendingExecution.js';
import { ApprovalConfig } from './approvalConfig.js';
import type { ProposalExecution } from '@openzeppelin/guardian-client';
import type { ProposalMetadata } from '../types/proposal.js';
import { hexToBytes } from '../utils/encoding.js';

vi.mock('@miden-sdk/miden-sdk', () => ({
  TransactionSummary: { deserialize: vi.fn() },
}));

const BASE_SIGNERS = ['0x' + 'aa'.repeat(32), '0x' + 'dd'.repeat(32)];

vi.mock('../inspector.js', () => ({
  AccountInspector: {
    fromAccount: vi.fn(() => ({
      signerCommitments: BASE_SIGNERS,
      threshold: 2,
      procedureThresholds: new Map([['send_asset', 1]]),
    })),
  },
  assertCompleteDetectedConfig: vi.fn(),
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

const metadata: ProposalMetadata = {
  proposalType: 'p2id',
  description: '',
  recipientId: '0xAB' + 'cd'.repeat(14),
  faucetId: '0x' + 'ef'.repeat(15),
  amount: '1',
  saltHex: word('01'),
};
const proposal = { nonce: 5, txSummary: 'AQID', metadata };
const METADATA_KEY = `${KEY}/metadata`;
const CONFIG_KEY = `${KEY}/approval-config`;
const BASE_CONFIG = new ApprovalConfig(BASE_SIGNERS, 2, new Map([['send_asset', 1]]));
const configBytes = (config: ApprovalConfig) => [...new TextEncoder().encode(config.toJson())];
const fingerprintBytes = (value: ProposalMetadata) => [...new TextEncoder().encode(metadataFingerprint(value))];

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
    expect([...values]).toEqual([
      [KEY, [...hexToBytes(ORDER_TX)]],
      [METADATA_KEY, fingerprintBytes(metadata)],
      [CONFIG_KEY, configBytes(BASE_CONFIG)],
    ]);
  });

  it('gives the config before a recorded transaction for the proposals at its nonce while it is pending', async () => {
    const { client, values } = midenClient({ pending: [transaction(ORDER_TX)], stored: ORDER_TX });
    values.set(CONFIG_KEY, configBytes(BASE_CONFIG));

    const configs = await executions(client).approvalConfigsAt([{ id: PROPOSAL_ID, nonce: 5 }]);

    expect([...configs.keys()]).toEqual([5]);
    expect(configs.get(5)?.signerCommitments).toEqual(BASE_SIGNERS);
    expect(configs.get(5)?.effectiveThreshold('p2id')).toBe(2);
    expect(configs.get(5)?.effectiveThreshold('add_signer')).toBe(2);
  });

  it('gives no config once the recorded transaction is no longer pending, and forgets it', async () => {
    const { client, values } = midenClient({ stored: ORDER_TX });
    values.set(CONFIG_KEY, configBytes(BASE_CONFIG));

    await expect(executions(client).approvalConfigsAt([{ id: PROPOSAL_ID, nonce: 5 }])).resolves.toEqual(new Map());

    expect(values.has(CONFIG_KEY)).toBe(false);
  });

  it('leaves out only a config entry it cannot read', async () => {
    const otherId = '0x' + '34'.repeat(32);
    const { client, values } = midenClient({ pending: [transaction(ORDER_TX)], stored: ORDER_TX });
    values.set(CONFIG_KEY, configBytes(BASE_CONFIG));
    values.set(`guardian-pending-execution/0xaccount/${otherId}`, [...hexToBytes(ORDER_TX)]);
    values.set(`guardian-pending-execution/0xaccount/${otherId}/approval-config`, [...new TextEncoder().encode('{')]);
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);

    const configs = await executions(client).approvalConfigsAt([
      { id: otherId, nonce: 6 },
      { id: PROPOSAL_ID, nonce: 5 },
    ]);

    expect([...configs.keys()]).toEqual([5]);
    expect(warn).toHaveBeenCalledTimes(1);
    warn.mockRestore();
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

  it('throws the ID and both errors of a transaction it could neither keep nor roll back', async () => {
    const { client, transactions, settings } = midenClient();
    const keepError = new Error('settings are unavailable');
    const rollbackError = new Error('the store is closed');
    settings.set.mockRejectedValueOnce(keepError);
    transactions.discardPending.mockRejectedValueOnce(rollbackError);

    const failure = await executions(client)
      .record(PROPOSAL_ID, proposal, accountAtNonce(4), pinnedTo(BASE))
      .catch((error: unknown) => error);

    expect(failure).toBeInstanceOf(UnkeptPendingTransactionError);
    expect(failure).toMatchObject({ transactionId: ORDER_TX, cause: keepError, rollback: rollbackError });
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

  it('holds a recorded proposal verified only with the metadata it was recorded with', async () => {
    const { client, values } = midenClient({ pending: [transaction(ORDER_TX)], stored: ORDER_TX });
    values.set(METADATA_KEY, fingerprintBytes(metadata));
    const pending = executions(client);

    await expect(
      pending.holdsVerified(PROPOSAL_ID, { ...metadata, recipientId: metadata.recipientId.toLowerCase() }),
    ).resolves.toBe(true);
    await expect(pending.holdsVerified(PROPOSAL_ID, { ...metadata, amount: '100' })).resolves.toBe(false);
  });

  it('holds nothing verified once the recorded transaction is no longer pending, and forgets both keys', async () => {
    const { client, values } = midenClient({ stored: ORDER_TX });
    values.set(METADATA_KEY, fingerprintBytes(metadata));

    await expect(executions(client).holdsVerified(PROPOSAL_ID, metadata)).resolves.toBe(false);

    expect(values.size).toBe(0);
  });

  it('fingerprints metadata independently of key order, absent fields and hex casing', () => {
    const { saltHex, ...rest } = metadata;
    const reordered = { noteType: undefined, ...rest, saltHex: saltHex?.toUpperCase().replace('0X', '0x') };
    expect(metadataFingerprint(reordered as ProposalMetadata)).toBe(metadataFingerprint(metadata));
    expect(metadataFingerprint({ ...metadata, amount: '2' })).not.toBe(metadataFingerprint(metadata));
  });

  describe('settleSuperseded', () => {
    const LOCAL = word('aa');
    const HEAD = word('bb');
    const leaving = (id: string, finalState: string) =>
      ({ id: () => hex(id), finalAccountState: () => hex(finalState) }) as unknown as TransactionRecord;
    const recorded = leaving(ORDER_TX, LOCAL);
    const chain = (onChain: string | null, afterSync?: () => void) => ({
      readCommitment: vi.fn().mockResolvedValue(onChain),
      sync: vi.fn(async () => afterSync?.()),
    });

    it('rolls back the transaction another one landed instead of at its nonce, without syncing', async () => {
      const { client, transactions } = midenClient({ pending: [leaving(OTHER_TX, word('cc')), recorded] });
      const reads = chain(HEAD.toUpperCase().replace('0X', '0x'));

      await expect(
        executions(client).settleSuperseded(accountAtNonce(5, LOCAL), { nonce: 5n, commitment: HEAD }, reads),
      ).resolves.toBe(true);
      expect(reads.sync).not.toHaveBeenCalled();
      expect(transactions.discardPending.mock.calls.map(([id]) => id.toHex())).toEqual([ORDER_TX]);
    });

    it('rolls back the transaction the chain moved past and the sync did not commit', async () => {
      const { client, transactions } = midenClient({ pending: [recorded] });
      const reads = chain(HEAD);

      await expect(
        executions(client).settleSuperseded(accountAtNonce(5, LOCAL), { nonce: 7n, commitment: HEAD }, reads),
      ).resolves.toBe(true);
      expect(reads.sync).toHaveBeenCalledTimes(1);
      expect(transactions.discardPending.mock.calls.map(([id]) => id.toHex())).toEqual([ORDER_TX]);
    });

    it('keeps the transaction the sync committed because it landed', async () => {
      const { client, transactions } = midenClient({ pending: [recorded] });
      const reads = chain(HEAD, () => transactions.list.mockResolvedValue([]));

      await expect(
        executions(client).settleSuperseded(accountAtNonce(5, LOCAL), { nonce: 7n, commitment: HEAD }, reads),
      ).resolves.toBe(true);
      expect(transactions.discardPending).not.toHaveBeenCalled();
    });

    it.each([
      ['the chain holds another commitment', word('cc'), 5n, HEAD],
      ['the chain holds nothing', null, 5n, HEAD],
      ['GUARDIAN is behind', HEAD, 4n, HEAD],
      ['GUARDIAN holds the local commitment', LOCAL, 5n, LOCAL],
    ])('keeps the transaction when %s', async (_label, onChain, nonce, commitment) => {
      const { client, transactions } = midenClient({ pending: [recorded] });
      const reads = chain(onChain);

      await expect(
        executions(client).settleSuperseded(accountAtNonce(5, LOCAL), { nonce, commitment }, reads),
      ).resolves.toBe(false);
      expect(reads.sync).not.toHaveBeenCalled();
      expect(transactions.discardPending).not.toHaveBeenCalled();
    });

    it('does nothing when no pending transaction leaves the account at its local commitment', async () => {
      const { client, transactions } = midenClient({ pending: [leaving(OTHER_TX, word('cc'))] });
      const reads = chain(HEAD);

      await expect(
        executions(client).settleSuperseded(accountAtNonce(5, LOCAL), { nonce: 5n, commitment: HEAD }, reads),
      ).resolves.toBe(false);
      expect(reads.readCommitment).not.toHaveBeenCalled();
      expect(transactions.discardPending).not.toHaveBeenCalled();
    });
  });

  it('discards nothing for a proposal it recorded nothing for', async () => {
    const { client, transactions } = midenClient({ pending: [transaction(ORDER_TX)] });

    await expect(executions(client).discard(PROPOSAL_ID)).resolves.toBe(false);

    expect(transactions.discardPending).not.toHaveBeenCalled();
  });
  it('queues the pending-transaction changes of an account across instances on the same Miden client', async () => {
    const { client } = midenClient();
    const calls: string[] = [];
    let release: () => void = () => undefined;

    const first = executions(client).queue(async () => {
      await new Promise<void>((resolve) => (release = resolve));
      calls.push('first');
    });
    const second = new PendingGuardianExecutions(client, ACCOUNT_ID.toLowerCase()).queue(async () => {
      calls.push('second');
    });
    const otherAccount = new PendingGuardianExecutions(client, '0xother').queue(async () => {
      calls.push('other account');
    });
    await otherAccount;
    release();
    await Promise.all([first, second]);

    expect(calls).toEqual(['other account', 'first', 'second']);
  });

  describe('requested attempts', () => {
    const ATTEMPT_KEY = `${KEY}/attempt`;
    const failedAt = (attempt: number | null) =>
      ({ proposalId: PROPOSAL_ID, state: 'failed', attempt }) as unknown as ProposalExecution;
    const recorded = () => midenClient({ pending: [transaction(ORDER_TX)], stored: ORDER_TX });

    it('keeps the attempt of a request while a transaction is recorded for the proposal', async () => {
      const { client, values } = recorded();

      await executions(client).keepAttempt(PROPOSAL_ID, 2);

      expect(values.get(ATTEMPT_KEY)).toEqual([...new TextEncoder().encode('2')]);
    });

    it.each([
      ['no attempt was reported', true, null],
      ['nothing is recorded for the proposal', false, 2],
    ] as const)('keeps no attempt when %s', async (_, isRecorded, attempt) => {
      const { client, values } = isRecorded ? recorded() : midenClient();

      await executions(client).keepAttempt(PROPOSAL_ID, attempt);

      expect(values.has(ATTEMPT_KEY)).toBe(false);
    });

    it.each([
      ['the requested attempt', 2, 2, true],
      ['a later attempt', 2, 3, true],
      ['an earlier attempt', 2, 1, false],
      ['an attempt GUARDIAN did not number', 2, null, false],
      ['any attempt when none was requested', null, 2, false],
    ] as const)('on a failure of %s, discards: %s', async (_, requested, failed, discards) => {
      const { client, transactions } = recorded();
      if (requested !== null) await executions(client).keepAttempt(PROPOSAL_ID, requested);

      await expect(executions(client).discardFailed(PROPOSAL_ID, failedAt(failed))).resolves.toBe(discards);

      expect(transactions.discardPending).toHaveBeenCalledTimes(discards ? 1 : 0);
    });

    it('discards nothing for an execution that did not fail', async () => {
      const { client, transactions } = recorded();
      await executions(client).keepAttempt(PROPOSAL_ID, 1);

      await expect(
        executions(client).discardFailed(PROPOSAL_ID, { ...failedAt(1), state: 'committed' } as ProposalExecution),
      ).resolves.toBe(false);

      expect(transactions.discardPending).not.toHaveBeenCalled();
    });

    it('takes the attempt before a request and forgets it with the recorded transaction', async () => {
      const { client, values } = recorded();
      await executions(client).keepAttempt(PROPOSAL_ID, 1);
      await expect(executions(client).takeAttempt(PROPOSAL_ID)).resolves.toBe(1);
      expect(values.has(ATTEMPT_KEY)).toBe(false);
      await expect(executions(client).takeAttempt(PROPOSAL_ID)).resolves.toBeNull();

      await executions(client).keepAttempt(PROPOSAL_ID, 1);
      await executions(client).discard(PROPOSAL_ID);
      expect(values.size).toBe(0);
    });

    it('takes no attempt without touching the store when none is kept', async () => {
      const { client, settings } = recorded();
      settings.remove.mockRejectedValue(new Error('settings are unavailable'));

      await expect(executions(client).takeAttempt(PROPOSAL_ID)).resolves.toBeNull();

      expect(settings.remove).not.toHaveBeenCalled();
    });

    it('throws when the attempt cannot be forgotten', async () => {
      const { client, settings } = recorded();
      await executions(client).keepAttempt(PROPOSAL_ID, 1);
      settings.remove.mockRejectedValueOnce(new Error('settings are unavailable'));

      await expect(executions(client).takeAttempt(PROPOSAL_ID)).rejects.toThrow('settings are unavailable');
    });
  });
});
