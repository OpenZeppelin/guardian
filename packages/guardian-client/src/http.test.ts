import { readFileSync } from 'node:fs';
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { GuardianHttpClient, GuardianHttpError, type ModuleRefusal } from './http.js';
import { RequestAuthPayload } from './auth-request.js';
import {
  SessionOperation,
  SessionTimestamps,
  UnsupportedAuthVersionError,
  WriteSequencer,
} from './session-request.js';
import type { Signer, ConfigureResponse, StateObject, DeltaObject, DeltaProposalResponse, SessionRequestSigner } from './types.js';

// Mock fetch globally
const mockFetch = vi.fn();
vi.stubGlobal('fetch', mockFetch);

// Mock signer for authenticated requests
const mockSigner: Signer = {
  commitment: '0x' + '1'.repeat(64),
  publicKey: '0x' + '2'.repeat(64),
  scheme: 'falcon',
  signAccountIdWithTimestamp: vi.fn().mockResolvedValue('0x' + 'a'.repeat(128)),
  signRequest: vi.fn().mockReturnValue('0x' + 'a'.repeat(128)),
  signCommitment: vi.fn().mockReturnValue('0x' + 'b'.repeat(128)),
};

describe('GuardianHttpClient', () => {
  let client: GuardianHttpClient;

  beforeEach(() => {
    client = new GuardianHttpClient('http://localhost:3000');
    mockFetch.mockReset();
  });

  afterEach(() => {
    vi.clearAllMocks();
  });

  describe('constructor', () => {
    it('should create client with baseUrl', () => {
      const c = new GuardianHttpClient('http://example.com:8080');
      expect(c).toBeInstanceOf(GuardianHttpClient);
    });
  });

  describe('endpoint', () => {
    it('is the base URL the client was created with', () => {
      expect(new GuardianHttpClient('https://guardian.example').endpoint).toBe('https://guardian.example');
    });
  });

  describe('signer context', () => {
    it('tells the signer which GUARDIAN each wallet-signed request goes to', async () => {
      const signer: Signer = {
        ...mockSigner,
        signRequest: vi.fn().mockResolvedValue('0x' + 'a'.repeat(128)),
        signLookupMessage: vi.fn().mockResolvedValue('0x' + 'a'.repeat(128)),
        signSessionRevokeAll: vi.fn().mockResolvedValue('0x' + 'a'.repeat(128)),
      };
      const other = new GuardianHttpClient('https://other.example');
      client.setSigner(signer);
      other.setSigner(signer);
      const state = {
        account_id: '0x' + 'a'.repeat(30),
        commitment: '0x' + 'b'.repeat(64),
        state_json: { data: 'state' },
        created_at: '2024-01-01T00:00:00Z',
        updated_at: '2024-01-01T00:00:00Z',
      };
      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => state });
      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => state });
      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({ accounts: [] }) });
      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({ revoked: 0 }) });

      await client.getState('0x' + 'a'.repeat(30));
      await other.getState('0x' + 'a'.repeat(30));
      await other.lookupAccountByKeyCommitment('0x' + 'd'.repeat(64));
      await other.revokeAllSessions();

      const context = (calls: unknown[][]) => calls.map((call) => call[call.length - 1]);
      expect(context(vi.mocked(signer.signRequest!).mock.calls)).toEqual([
        { guardianEndpoint: 'http://localhost:3000' },
        { guardianEndpoint: 'https://other.example' },
      ]);
      expect(context(vi.mocked(signer.signLookupMessage!).mock.calls)).toEqual([{ guardianEndpoint: 'https://other.example' }]);
      expect(context(vi.mocked(signer.signSessionRevokeAll!).mock.calls)).toEqual([{ guardianEndpoint: 'https://other.example' }]);
    });

    it('tells a signer without signRequest which GUARDIAN the request goes to', async () => {
      const signer: Signer = { ...mockSigner, signRequest: undefined };
      client.setSigner(signer);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          commitment: '0x' + 'b'.repeat(64),
          state_json: { data: 'state' },
          created_at: '2024-01-01T00:00:00Z',
          updated_at: '2024-01-01T00:00:00Z',
        }),
      });
      await client.getState('0x' + 'a'.repeat(30));
      expect(signer.signAccountIdWithTimestamp).toHaveBeenCalledWith('0x' + 'a'.repeat(30), expect.any(Number), {
        guardianEndpoint: 'http://localhost:3000',
      });
    });
  });

  describe('getPubkey', () => {
    it('should return server public key', async () => {
      const expectedPubkey = '0x' + 'abc123'.repeat(10);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ commitment: expectedPubkey }),
      });

      const pubkey = await client.getPubkey();

      expect(pubkey).toEqual({ commitment: expectedPubkey, pubkey: undefined });
      expect(mockFetch).toHaveBeenCalledWith(
        'http://localhost:3000/pubkey',
        expect.objectContaining({
          method: 'GET',
          headers: expect.objectContaining({
            'Content-Type': 'application/json',
          }),
        })
      );
    });

    it('should throw GuardianHttpError on non-ok response', async () => {
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 500,
        statusText: 'Internal Server Error',
        text: async () => 'Server error message',
      });

      const error = await client.getPubkey().catch((e) => e);
      expect(error).toBeInstanceOf(GuardianHttpError);
      expect(error.status).toBe(500);
      expect(error.statusText).toBe('Internal Server Error');
      // Non-JSON body: no typed envelope fields.
      expect(error.code).toBeNull();
      expect(error.releasedAt).toBeNull();
    });

    it('exposes code and released_at from a GUARDIAN_ACCOUNT_RELEASED envelope', async () => {
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 409,
        statusText: 'Conflict',
        text: async () =>
          JSON.stringify({
            code: 'GUARDIAN_ACCOUNT_RELEASED',
            message: 'This account has moved to a different guardian. Reconnect it to continue.',
            meta: { retryable: false, released_at: '2026-07-06T10:00:00Z' },
          }),
      });

      const error = await client.getPubkey().catch((e) => e);
      expect(error).toBeInstanceOf(GuardianHttpError);
      expect(error.status).toBe(409);
      expect(error.code).toBe('account_released');
      expect(error.rawCode).toBe('GUARDIAN_ACCOUNT_RELEASED');
      expect(error.releasedAt).toBe('2026-07-06T10:00:00Z');
    });

    it('exposes code without releasedAt for other envelope errors', async () => {
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 404,
        statusText: 'Not Found',
        text: async () =>
          JSON.stringify({
            code: 'account_not_found',
            message: "We couldn't find that. It may have been completed or removed.",
            meta: { retryable: false },
          }),
      });

      const error = await client.getPubkey().catch((e) => e);
      expect(error.code).toBe('account_not_found');
      expect(error.releasedAt).toBeNull();
    });
  });

  describe('getStatus', () => {
    it('maps the server status response to camelCase', async () => {
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          status: 'ok',
          version: '0.1.0',
          git_commit: 'abc123def456',
          environment: 'devnet',
          started_at: '2026-06-17T10:00:00Z',
          uptime_seconds: 3600,
          execution: { enabled: true },
        }),
      });

      const status = await client.getStatus();

      expect(status).toEqual({
        status: 'ok',
        version: '0.1.0',
        gitCommit: 'abc123def456',
        environment: 'devnet',
        startedAt: '2026-06-17T10:00:00Z',
        uptimeSeconds: 3600,
        execution: { enabled: true },
      });
      expect(mockFetch).toHaveBeenCalledWith(
        'http://localhost:3000/status',
        expect.objectContaining({
          method: 'GET',
          headers: expect.objectContaining({
            'Content-Type': 'application/json',
          }),
        })
      );
    });

    it('reports why the server does not offer execution', async () => {
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          status: 'ok',
          version: '0.1.0',
          git_commit: 'abc123def456',
          environment: 'devnet',
          started_at: '2026-06-17T10:00:00Z',
          uptime_seconds: 3600,
          execution: { enabled: false, reason: 'prover_not_configured' },
        }),
      });

      const status = await client.getStatus();

      expect(status.execution).toEqual({ enabled: false, reason: 'prover_not_configured' });
    });

    it('reads a status without an execution capability as not offering execution', async () => {
      const base = {
        status: 'ok',
        version: '0.18.2',
        git_commit: 'abc123def456',
        environment: 'devnet',
        started_at: '2026-06-17T10:00:00Z',
        uptime_seconds: 3600,
        sessions: { max_ttl_seconds: 28800 },
      };
      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => base });
      const status = await client.getStatus();
      expect(status).not.toHaveProperty('execution');
      expect(status.sessions).toEqual({ maxTtlSeconds: 28800 });

      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({ ...base, execution: null }) });
      await expect(client.getStatus()).resolves.not.toHaveProperty('execution');
    });

    it('refuses a status whose execution capability names an unknown reason', async () => {
      const base = {
        status: 'ok',
        version: '0.1.0',
        git_commit: 'abc123def456',
        environment: 'devnet',
        started_at: '2026-06-17T10:00:00Z',
        uptime_seconds: 3600,
      };
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ ...base, execution: { enabled: false, reason: 'gone_fishing' } }),
      });
      await expect(client.getStatus()).rejects.toThrow(/unknown execution unavailable reason/);
    });

    it('should throw GuardianHttpError on non-ok response', async () => {
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 503,
        statusText: 'Service Unavailable',
        text: async () => 'down',
      });

      const error = await client.getStatus().catch((e) => e);
      expect(error).toBeInstanceOf(GuardianHttpError);
      expect(error.status).toBe(503);
    });
  });

  describe('configure', () => {
    it('should configure account with authentication', async () => {
      client.setSigner(mockSigner);

      // Server returns snake_case
      const serverResponse = {
        success: true,
        message: 'Account configured',
        ack_pubkey: '0x' + 'c'.repeat(64),
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => serverResponse,
      });

      // Client API uses camelCase
      const request = {
        accountId: '0x' + 'd'.repeat(30),
        auth: {
          MidenFalconRpo: {
            cosigner_commitments: ['0x' + 'e'.repeat(64)],
          },
        },
        initialState: { data: 'base64data', accountId: '0x' + 'd'.repeat(30) },
      };

      const response = await client.configure(request);

      // Client returns camelCase
      const expectedResponse: ConfigureResponse = {
        success: true,
        message: 'Account configured',
        ackPubkey: '0x' + 'c'.repeat(64),
      };
      expect(response).toEqual(expectedResponse);

      // Wire format is snake_case
      expect(mockFetch).toHaveBeenCalledWith(
        'http://localhost:3000/configure',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({
            account_id: '0x' + 'd'.repeat(30),
            auth: { MidenFalconRpo: { cosigner_commitments: ['0x' + 'e'.repeat(64)] } },
            initial_state: { data: 'base64data', account_id: '0x' + 'd'.repeat(30) },
          }),
          headers: expect.objectContaining({
            'x-pubkey': mockSigner.publicKey,
            'x-signature': expect.any(String),
          }),
        })
      );
    });

    it('sends a per-signer-scheme Miden auth as the server reads it (issue #563)', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ success: true, message: 'Account configured', ack_pubkey: '0x' + 'c'.repeat(66) }),
      });
      const auth = {
        Miden: {
          cosigners: [
            { commitment: '0x' + 'e'.repeat(64), scheme: 'falcon' as const },
            { commitment: '0x' + 'f'.repeat(64), scheme: 'ecdsa' as const },
          ],
          guardian_scheme: 'ecdsa' as const,
        },
      };
      await client.configure({
        accountId: '0x' + 'd'.repeat(30),
        auth,
        initialState: { data: 'base64data', accountId: '0x' + 'd'.repeat(30) },
      });
      const body = JSON.parse(mockFetch.mock.calls[0][1].body as string);
      expect(body.auth).toEqual({
        Miden: {
          cosigners: [
            { commitment: '0x' + 'e'.repeat(64), scheme: 'falcon' },
            { commitment: '0x' + 'f'.repeat(64), scheme: 'ecdsa' },
          ],
          guardian_scheme: 'ecdsa',
        },
      });
    });

    it('should throw error when no signer configured', async () => {
      const request = {
        accountId: '0x' + 'd'.repeat(30),
        auth: { MidenFalconRpo: { cosigner_commitments: [] } },
        initialState: { data: 'base64data', accountId: '0x' + 'd'.repeat(30) },
      };

      await expect(client.configure(request)).rejects.toThrow('No signer configured');
    });

    it('retries a configure replay rejection with fresh authentication', async () => {
      client.setSigner(mockSigner);
      const signRequest = mockSigner.signRequest;
      if (!signRequest) {
        throw new Error('test signer must implement signRequest');
      }
      const signRequestMock = vi.mocked(signRequest);
      signRequestMock.mockImplementation(
        (_accountId, timestamp) => `0x${timestamp.toString(16).padStart(128, '0')}`
      );
      mockFetch
        .mockResolvedValueOnce({
          ok: false,
          headers: new Headers(),
          status: 401,
          statusText: 'Unauthorized',
          text: async () =>
            JSON.stringify({
              code: 'authentication_replay',
              message: 'Guardian received this request out of order. Please try again.',
              meta: { retryable: true },
            }),
        })
        .mockResolvedValueOnce({
          ok: true,
          json: async () => ({ success: true, message: 'Account configured' }),
        });

      await client.configure({
        accountId: '0x' + 'd'.repeat(30),
        auth: {
          MidenFalconRpo: {
            cosigner_commitments: ['0x' + 'e'.repeat(64)],
          },
        },
        initialState: { data: 'base64data', accountId: '0x' + 'd'.repeat(30) },
      });

      expect(mockFetch).toHaveBeenCalledTimes(2);
      const timestamps = mockFetch.mock.calls.map((call) =>
        Number((call[1].headers as Record<string, string>)['x-timestamp'])
      );
      expect(timestamps[1]).toBeGreaterThan(timestamps[0]);
      expect(signRequestMock).toHaveBeenCalledTimes(2);
    });
  });

  describe('getCanonicalNonce', () => {
    it('should fetch the canonical nonce with authentication over the query', async () => {
      client.setSigner(mockSigner);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          nonce: 7,
          commitment: '0x' + 'b'.repeat(64),
        }),
      });

      const accountId = '0x' + 'a'.repeat(30);
      const head = await client.getCanonicalNonce(accountId);

      expect(head).toEqual({
        accountId,
        nonce: 7,
        commitment: '0x' + 'b'.repeat(64),
      });
      expect(mockFetch).toHaveBeenCalledWith(
        expect.stringContaining('/state/nonce?account_id='),
        expect.objectContaining({
          method: 'GET',
          headers: expect.objectContaining({
            'x-pubkey': mockSigner.publicKey,
            'x-signature': expect.any(String),
            'x-timestamp': expect.any(String),
          }),
        })
      );
    });

    it('should surface a structured server error', async () => {
      client.setSigner(mockSigner);

      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 404,
        statusText: 'Not Found',
        text: async () =>
          JSON.stringify({
            code: 'account_not_found',
            message: 'Account not found',
            meta: { retryable: false },
          }),
      });

      const error = await client.getCanonicalNonce('0x' + 'a'.repeat(30)).catch((e) => e);
      expect(error).toBeInstanceOf(GuardianHttpError);
      expect(error.status).toBe(404);
      expect(error.code).toBe('account_not_found');
    });

    it('should reject a nonce the client cannot represent', async () => {
      client.setSigner(mockSigner);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          nonce: 2 ** 53,
          commitment: '0x' + 'b'.repeat(64),
        }),
      });

      await expect(client.getCanonicalNonce('0x' + 'a'.repeat(30))).rejects.toThrow(
        'Invalid canonical nonce'
      );
    });
  });

  describe('getStateTail', () => {
    const accountId = '0x' + 'a'.repeat(30);
    const serverState = {
      account_id: accountId,
      commitment: '0x' + 'c'.repeat(64),
      state_json: { data: 'tail' },
      created_at: '2024-01-01T00:00:00Z',
      updated_at: '2024-01-02T00:00:00Z',
      auth_scheme: 'falcon',
    };

    it('reads the tail and its queue, signed over the account query', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          state: serverState,
          queue: [
            {
              nonce: 5,
              prev_commitment: '0x' + 'b'.repeat(64),
              new_commitment: '0x' + 'c'.repeat(64),
            },
          ],
          accepts_submissions: false,
        }),
      });

      const tail = await client.getStateTail(accountId);

      expect(tail).toEqual({
        state: {
          accountId,
          commitment: '0x' + 'c'.repeat(64),
          stateJson: { data: 'tail' },
          createdAt: '2024-01-01T00:00:00Z',
          updatedAt: '2024-01-02T00:00:00Z',
          authScheme: 'falcon',
        },
        queue: [
          {
            nonce: 5,
            prevCommitment: '0x' + 'b'.repeat(64),
            newCommitment: '0x' + 'c'.repeat(64),
          },
        ],
        acceptsSubmissions: false,
      });
      expect(mockFetch).toHaveBeenCalledWith(
        `http://localhost:3000/state/tail?account_id=${accountId}`,
        expect.objectContaining({ method: 'GET' })
      );
      expect(mockSigner.signRequest).toHaveBeenCalledWith(
        accountId,
        expect.any(Number),
        expect.objectContaining({ canonicalJson: JSON.stringify({ account_id: accountId }), tag: '' }),
        { guardianEndpoint: 'http://localhost:3000' },
      );
    });

    it('reads an empty queue as the canonical state', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ state: serverState, queue: [], accepts_submissions: true }),
      });

      const tail = await client.getStateTail(accountId);

      expect(tail.queue).toEqual([]);
      expect(tail.state.commitment).toBe('0x' + 'c'.repeat(64));
      expect(tail.acceptsSubmissions).toBe(true);
    });

    it('rejects a tail that does not say whether it accepts submissions', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ state: serverState, queue: [] }),
      });

      await expect(client.getStateTail(accountId)).rejects.toThrow(
        'Invalid accepts_submissions from server'
      );
    });

    it('surfaces an older server without the route as a 404', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 404,
        statusText: 'Not Found',
        text: async () => '',
      });

      const error = await client.getStateTail(accountId).catch((e) => e);
      expect(error).toBeInstanceOf(GuardianHttpError);
      expect(error.status).toBe(404);
    });

    it('surfaces a queue with no tail to serve as a pending conflict', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 409,
        statusText: 'Conflict',
        text: async () =>
          JSON.stringify({
            code: 'conflict_pending_delta',
            message: 'A delta is already pending for this account',
            meta: { retryable: true },
          }),
      });

      const error = await client.getStateTail(accountId).catch((e) => e);
      expect(error).toBeInstanceOf(GuardianHttpError);
      expect(error.code).toBe('conflict_pending_delta');
    });

    it('rejects a queued nonce the client cannot represent', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          state: serverState,
          queue: [{ nonce: 2 ** 53, prev_commitment: '0x1', new_commitment: '0x2' }],
          accepts_submissions: false,
        }),
      });

      await expect(client.getStateTail(accountId)).rejects.toThrow(
        'Invalid queued candidate nonce'
      );
    });
  });

  describe('getState', () => {
    it('uses the existing signed headers with an EIP-712 format selector', async () => {
      const signer: Signer = {
        ...mockSigner,
        scheme: 'ecdsa',
        requestAuthFormat: 'eip712',
      };
      client.setSigner(signer);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          commitment: '0x' + 'b'.repeat(64),
          state_json: { data: 'state' },
          created_at: '2024-01-01T00:00:00Z',
          updated_at: '2024-01-01T00:00:00Z',
        }),
      });

      await client.getState('0x' + 'a'.repeat(30));
      const headers = mockFetch.mock.calls[0][1].headers as Record<string, string>;
      expect(headers['x-pubkey']).toBe(signer.publicKey);
      expect(headers['x-signature']).toMatch(/^0x/);
      expect(headers['x-timestamp']).toMatch(/^\d+$/);
      expect(headers['x-auth-format']).toBe('eip712');
    });

    it('should get account state with authentication', async () => {
      client.setSigner(mockSigner);

      // Server returns snake_case
      const serverState = {
        account_id: '0x' + 'a'.repeat(30),
        commitment: '0x' + 'b'.repeat(64),
        state_json: { data: 'base64state' },
        created_at: '2024-01-01T00:00:00Z',
        updated_at: '2024-01-02T00:00:00Z',
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => serverState,
      });

      const accountId = '0x' + 'a'.repeat(30);
      const state = await client.getState(accountId);

      // Client returns camelCase
      const expectedState: StateObject = {
        accountId: '0x' + 'a'.repeat(30),
        commitment: '0x' + 'b'.repeat(64),
        stateJson: { data: 'base64state' },
        createdAt: '2024-01-01T00:00:00Z',
        updatedAt: '2024-01-02T00:00:00Z',
      };

      expect(state).toEqual(expectedState);
      expect(mockFetch).toHaveBeenCalledWith(
        expect.stringContaining('/state?'),
        expect.objectContaining({
          method: 'GET',
          headers: expect.objectContaining({
            'x-pubkey': mockSigner.publicKey,
          }),
        })
      );
    });
  });

  describe('getDeltaProposals', () => {
    it('should get delta proposals for account', async () => {
      client.setSigner(mockSigner);

      // Server returns snake_case
      const serverProposals = [
        {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'base64summary' },
            signatures: [],
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [],
          },
        },
      ];

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ proposals: serverProposals }),
      });

      const accountId = '0x' + 'a'.repeat(30);
      const result = await client.getDeltaProposals(accountId);

      // Client returns camelCase
      const expectedProposals: DeltaObject[] = [
        {
          accountId: '0x' + 'a'.repeat(30),
          nonce: 1,
          prevCommitment: '0x' + 'b'.repeat(64),
          newCommitment: undefined,
          deltaPayload: {
            txSummary: { data: 'base64summary' },
            signatures: [],
            metadata: undefined,
          },
          ackSig: undefined,
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposerId: '0x' + 'c'.repeat(64),
            cosignerSigs: [],
          },
        },
      ];

      expect(result).toEqual(expectedProposals);
      expect(mockFetch).toHaveBeenCalledWith(
        expect.stringContaining('/delta/proposal?'),
        expect.objectContaining({ method: 'GET' })
      );
    });
  });

  describe('getDeltaProposal', () => {
    it('keeps the stored transaction request of a Guardian-executable proposal', async () => {
      client.setSigner(mockSigner);
      const envelope = { format_version: 1, protocol_line: '0.17', checksum: '0x' + 'd'.repeat(64), bytes: 'AQID' };
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: { tx_summary: { data: 'base64summary' }, signatures: [], transaction_request: envelope },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [],
          },
        }),
      });

      const proposal = await client.getDeltaProposal('0x' + 'a'.repeat(30), '0x' + 'e'.repeat(64));

      expect(proposal.deltaPayload.transactionRequest).toEqual(envelope);
    });

    it('should get a single delta proposal by commitment', async () => {
      client.setSigner(mockSigner);

      const serverProposal = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'base64summary' },
          signatures: [],
          metadata: { proposal_type: 'change_threshold' as const, target_threshold: 2, signer_commitments: [] },
        },
        status: {
          status: 'pending' as const,
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => serverProposal,
      });

      const accountId = '0x' + 'a'.repeat(30);
      const commitment = '0x' + 'd'.repeat(64);
      const proposal = await client.getDeltaProposal(accountId, commitment);

      expect(proposal.accountId).toBe(accountId);
      expect(proposal.nonce).toBe(1);
      expect(mockFetch).toHaveBeenCalledWith(
        expect.stringContaining('/delta/proposal/single?'),
        expect.objectContaining({ method: 'GET' }),
      );
    });
  });

  describe('policy discovery', () => {
    const accountId = '0x' + 'a'.repeat(30);

    it('lists the disclosed policies over a signed query', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: accountId,
          policies: [
            {
              module_id: 'caps',
              hooks: ['before_transaction_approved'],
              description: 'At most 5 per transaction',
              params: { max_per_transaction: { '0xaa': '5' } },
              account_layer: { max_per_transaction: { '0xaa': '2' } },
            },
            { module_id: 'screening', hooks: ['before_proposal_created'], description: 'Screened' },
          ],
        }),
      });

      const policies = await client.getPolicies(accountId);

      expect(policies).toEqual([
        {
          moduleId: 'caps',
          hooks: ['before_transaction_approved'],
          description: 'At most 5 per transaction',
          params: { max_per_transaction: { '0xaa': '5' } },
          accountLayer: { max_per_transaction: { '0xaa': '2' } },
        },
        { moduleId: 'screening', hooks: ['before_proposal_created'], description: 'Screened' },
      ]);
      expect(mockFetch).toHaveBeenCalledWith(
        expect.stringContaining('/policies?account_id='),
        expect.objectContaining({
          method: 'GET',
          headers: expect.objectContaining({ 'x-signature': expect.any(String) }),
        })
      );
    });

    it('checks a proposal without creating it', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ allowed: true, complete: false }),
      });

      const result = await client.checkDeltaProposal({
        accountId,
        nonce: 1,
        deltaPayload: { txSummary: { data: 'base64summary' }, signatures: [] },
      });

      expect(result).toEqual({ allowed: true, complete: false });
      expect(mockFetch).toHaveBeenCalledWith(
        expect.stringContaining('/delta/proposal/check'),
        expect.objectContaining({ method: 'POST' })
      );
    });

    it('signs the check tagged as CheckDeltaProposal, and creation untagged', async () => {
      client.setSigner(mockSigner);
      const signRequest = vi.mocked(mockSigner.signRequest!);
      signRequest.mockClear();
      mockFetch
        .mockResolvedValueOnce({ ok: true, json: async () => ({ allowed: true, complete: true }) })
        .mockResolvedValueOnce({ ok: true, json: async () => ({}) });
      const request = {
        accountId,
        nonce: 1,
        deltaPayload: { txSummary: { data: 'base64summary' }, signatures: [] },
      };

      await client.checkDeltaProposal(request);
      await client.pushDeltaProposal(request).catch(() => undefined);

      const body = {
        account_id: accountId,
        nonce: 1,
        delta_payload: { tx_summary: { data: 'base64summary' }, signatures: [] },
      };
      const [check, create] = signRequest.mock.calls.map((call) => call[2].toBytes());
      expect(check).toEqual(RequestAuthPayload.forOperation('CheckDeltaProposal', body).toBytes());
      expect(create).toEqual(RequestAuthPayload.fromRequest(body).toBytes());
    });

    it('surfaces a policy refusal from the check as the creation error', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 403,
        statusText: 'Forbidden',
        text: async () =>
          JSON.stringify({
            code: 'GUARDIAN_MODULE_DENIED',
            message: "This Guardian's policy doesn't allow this request.",
            meta: { retryable: false, reason_code: 'policy_denied' },
          }),
      });

      await expect(
        client.checkDeltaProposal({
          accountId,
          nonce: 1,
          deltaPayload: { txSummary: { data: 'base64summary' }, signatures: [] },
        })
      ).rejects.toMatchObject({ code: 'module_denied', status: 403 });
    });
  });

  describe('pushDeltaProposal', () => {
    it('rejects a proposal a policy module refuses with the typed refusal', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 403,
        statusText: 'Forbidden',
        text: async () =>
          JSON.stringify({
            code: 'GUARDIAN_MODULE_DENIED',
            message: "This Guardian's policy doesn't allow this request.",
            meta: {
              retryable: false,
              module: 'caps',
              reason_code: 'amount_cap_exceeded',
              layer: 'global',
            },
          }),
      });

      const error = await client
        .pushDeltaProposal({
          accountId: '0x' + 'a'.repeat(30),
          nonce: 1,
          deltaPayload: { txSummary: { data: 'base64summary' }, signatures: [] },
        })
        .catch((e) => e as GuardianHttpError);
      expect(error).toBeInstanceOf(GuardianHttpError);
      const refused = error as GuardianHttpError;
      expect(refused.moduleRefusal()).toEqual({
        kind: 'denied',
        module: 'caps',
        reasonCode: 'amount_cap_exceeded',
        layer: 'global',
        clientMessage: null,
      });
      expect(refused.isRetryable()).toBe(false);
    });

    it('lets an EIP-712 signer create an unsigned proposal', async () => {
      const signer: Signer = {
        ...mockSigner,
        scheme: 'ecdsa',
        requestAuthFormat: 'eip712',
      };
      client.setSigner(signer);
      const accountId = '0x' + 'a'.repeat(30);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          delta: {
            account_id: accountId,
            nonce: 1,
            prev_commitment: '0x' + 'b'.repeat(64),
            delta_payload: {
              tx_summary: { data: 'base64summary' },
              signatures: [],
            },
            status: {
              status: 'pending',
              timestamp: '2024-01-01T00:00:00Z',
              proposer_id: signer.commitment,
              cosigner_sigs: [],
            },
          },
          commitment: '0x' + 'd'.repeat(64),
        }),
      });

      const result = await client.pushDeltaProposal({
        accountId,
        nonce: 1,
        deltaPayload: { txSummary: { data: 'base64summary' }, signatures: [] },
      });

      expect(result.delta.status).toMatchObject({ proposerId: signer.commitment, cosignerSigs: [] });
      const request = mockFetch.mock.calls[0][1];
      expect(request.headers['x-auth-format']).toBe('eip712');
      expect(request.headers['x-pubkey']).toBe(signer.publicKey);
      expect(request.headers['x-signature']).toMatch(/^0x/);
      expect(JSON.parse(request.body).delta_payload.signatures).toEqual([]);
      expect(signer.signRequest).toHaveBeenCalledOnce();
    });

    it('should push a new delta proposal', async () => {
      client.setSigner(mockSigner);

      // Server returns snake_case
      const serverResponse = {
        delta: {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: {
            tx_summary: { data: 'base64summary' },
            signatures: [],
          },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [],
          },
        },
        commitment: '0x' + 'd'.repeat(64),
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => serverResponse,
      });

      // Client API uses camelCase
      const request = {
        accountId: '0x' + 'a'.repeat(30),
        nonce: 1,
        deltaPayload: {
          txSummary: { data: 'base64summary' },
          signatures: [],
        },
      };

      const result = await client.pushDeltaProposal(request);

      // Client returns camelCase
      const expectedResponse: DeltaProposalResponse = {
        delta: {
          accountId: '0x' + 'a'.repeat(30),
          nonce: 1,
          prevCommitment: '0x' + 'b'.repeat(64),
          newCommitment: undefined,
          deltaPayload: {
            txSummary: { data: 'base64summary' },
            signatures: [],
            metadata: undefined,
          },
          ackSig: undefined,
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposerId: '0x' + 'c'.repeat(64),
            cosignerSigs: [],
          },
        },
        commitment: '0x' + 'd'.repeat(64),
      };

      expect(result).toEqual(expectedResponse);

      // Wire format is snake_case
      expect(mockFetch).toHaveBeenCalledWith(
        'http://localhost:3000/delta/proposal',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({
            account_id: '0x' + 'a'.repeat(30),
            nonce: 1,
            delta_payload: {
              tx_summary: { data: 'base64summary' },
              signatures: [],
            },
          }),
        })
      );
    });
  });

  describe('Guardian execution', () => {
    const account = '0x' + 'a'.repeat(30);
    const serverExecution = {
      account_id: account,
      proposal_id: '0xproposal',
      state: 'pending',
      newly_accepted: true,
      proposal_exists: true,
      ignored_signatures: 1,
      updated_at: '2026-09-30T12:00:00Z',
      attempt: 1,
    };

    it('requests execution with a snake_case body and maps the envelope', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => serverExecution });

      const execution = await client.executeDeltaProposal(account, '0xproposal');

      expect(execution).toEqual({
        accountId: account,
        proposalId: '0xproposal',
        state: 'pending',
        error: null,
        deltaNonce: null,
        newlyAccepted: true,
        proposalExists: true,
        ignoredSignatures: 1,
        updatedAt: '2026-09-30T12:00:00Z',
        attempt: 1,
      });
      expect(mockFetch).toHaveBeenCalledWith(
        'http://localhost:3000/delta/proposal/execution',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({
            account_id: account,
            proposal_id: '0xproposal',
          }),
        })
      );
    });

    it('signs the execution request tagged as ExecuteDeltaProposal, and its status read untagged', async () => {
      client.setSigner(mockSigner);
      const signRequest = vi.mocked(mockSigner.signRequest!);
      signRequest.mockClear();
      mockFetch
        .mockResolvedValueOnce({ ok: true, json: async () => serverExecution })
        .mockResolvedValueOnce({ ok: true, json: async () => serverExecution });

      await client.executeDeltaProposal(account, '0xproposal');
      await client.getDeltaProposalExecution(account, '0xproposal');

      const body = { account_id: account, proposal_id: '0xproposal' };
      const [execute, read] = signRequest.mock.calls.map((call) => call[2].toBytes());
      expect(execute).toEqual(RequestAuthPayload.forOperation('ExecuteDeltaProposal', body).toBytes());
      expect(read).toEqual(RequestAuthPayload.fromRequest(body).toBytes());
      expect(execute).not.toEqual(read);
    });

    it('reads an execution and the in-flight one by query', async () => {
      client.setSigner(mockSigner);
      mockFetch
        .mockResolvedValueOnce({ ok: true, json: async () => ({ ...serverExecution, state: 'submitted', delta_nonce: 3 }) })
        .mockResolvedValueOnce({ ok: true, json: async () => ({ execution: null }) });

      const status = await client.getDeltaProposalExecution(account, '0xproposal');
      expect(status.state).toBe('submitted');
      expect(status.deltaNonce).toBe(3);
      expect(await client.getCurrentExecution(account)).toBeNull();

      expect(mockFetch.mock.calls[0][0]).toBe(
        `http://localhost:3000/delta/proposal/execution?account_id=${account}&proposal_id=0xproposal`
      );
      expect(mockFetch.mock.calls[1][0]).toBe(
        `http://localhost:3000/delta/execution/current?account_id=${account}`
      );
    });

    it('surfaces a synchronous refusal as a typed code', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 409,
        statusText: 'Conflict',
        text: async () =>
          JSON.stringify({
            code: 'GUARDIAN_PROPOSAL_NOT_READY',
            message: 'This transaction still needs more signatures.',
            meta: { retryable: false },
          }),
      });

      const error = await client.executeDeltaProposal(account, '0xproposal').catch((e) => e);
      expect(error).toBeInstanceOf(GuardianHttpError);
      expect(error.code).toBe('proposal_not_ready');
      expect(error.rawCode).toBe('GUARDIAN_PROPOSAL_NOT_READY');
    });
  });

  describe('abandonCandidate', () => {
    it('should record an abandon intent and map the response to camelCase', async () => {
      client.setSigner(mockSigner);

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          account_id: '0x' + 'a'.repeat(30),
          nonce: 7,
          state: 'pending',
          abandon_requested_at: '2026-07-14T12:00:00Z',
          commitment: '0x' + 'c'.repeat(64),
        }),
      });

      const result = await client.abandonCandidate('0x' + 'a'.repeat(30), 7, '0x' + 'b'.repeat(64));

      expect(result).toEqual({
        accountId: '0x' + 'a'.repeat(30),
        nonce: 7,
        state: 'pending',
        abandonRequestedAt: '2026-07-14T12:00:00Z',
        commitment: '0x' + 'c'.repeat(64),
      });

      // Wire format is snake_case
      expect(mockFetch).toHaveBeenCalledWith(
        'http://localhost:3000/delta/candidate/abandon',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({
            account_id: '0x' + 'a'.repeat(30),
            nonce: 7,
            proposal_id: '0x' + 'b'.repeat(64),
          }),
        })
      );
    });

    it('surfaces 409 GUARDIAN_CANDIDATE_LANDED with a parseable error envelope', async () => {
      client.setSigner(mockSigner);

      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 409,
        statusText: 'Conflict',
        text: async () =>
          JSON.stringify({
            code: 'GUARDIAN_CANDIDATE_LANDED',
            message: "This transaction already went through, so it can't be abandoned.",
            meta: { retryable: false },
          }),
      });

      const error = await client
        .abandonCandidate('0x' + 'a'.repeat(30), 7, '0x' + 'b'.repeat(64))
        .catch((e) => e);
      expect(error).toBeInstanceOf(GuardianHttpError);
      expect(error.status).toBe(409);
      expect(error.code).toBe('candidate_landed');
      expect(error.rawCode).toBe('GUARDIAN_CANDIDATE_LANDED');
    });

    it('surfaces 404 delta_not_found when no candidate exists at the nonce', async () => {
      client.setSigner(mockSigner);

      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 404,
        statusText: 'Not Found',
        text: async () =>
          JSON.stringify({
            code: 'delta_not_found',
            message: "We couldn't find that. It may have been completed or removed.",
            meta: { retryable: false },
          }),
      });

      const error = await client
        .abandonCandidate('0x' + 'a'.repeat(30), 7, '0x' + 'b'.repeat(64))
        .catch((e) => e);
      expect(error).toBeInstanceOf(GuardianHttpError);
      expect(error.status).toBe(404);
      expect(error.code).toBe('delta_not_found');
    });
  });

  describe('abandonStatus', () => {
    const abandoned = '0x' + 'c'.repeat(64);
    const serverDelta = (status: object) => ({
      account_id: '0x' + 'a'.repeat(30),
      nonce: 7,
      prev_commitment: '0x' + 'b'.repeat(64),
      new_commitment: abandoned,
      delta_payload: { tx_summary: { data: 'base64summary' }, signatures: [] },
      status,
    });

    it('classifies a still-pending candidate as waiting', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () =>
          serverDelta({ status: 'candidate', timestamp: '2026-07-14T12:00:00Z' }),
      });
      expect(await client.abandonStatus('0x' + 'a'.repeat(30), 7, abandoned)).toBe('waiting');
    });

    it('classifies a canonicalized delta as landed', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () =>
          serverDelta({ status: 'canonical', timestamp: '2026-07-14T12:00:00Z' }),
      });
      expect(await client.abandonStatus('0x' + 'a'.repeat(30), 7, abandoned)).toBe('landed');
    });

    it('compares commitments ignoring hex case', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          ...serverDelta({ status: 'canonical', timestamp: '2026-07-14T12:00:00Z' }),
          new_commitment: abandoned.toUpperCase().replace('0X', '0x'),
        }),
      });
      expect(await client.abandonStatus('0x' + 'a'.repeat(30), 7, abandoned)).toBe('landed');
    });

    it('classifies a retained delta as retained, not abandoned (issue #345)', async () => {
      // The Guardian gave up verifying and released the account, but the
      // on-chain outcome is still uncertain: 'retained' means "unlocked
      // but unresolved" — reporting it as 'abandoned' would wrongly
      // imply the transaction definitively did not land.
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () =>
          serverDelta({
            status: 'retained',
            timestamp: '2026-07-14T12:00:00Z',
            reason: 'retry_exhausted',
          }),
      });
      expect(await client.abandonStatus('0x' + 'a'.repeat(30), 7, abandoned)).toBe('retained');
    });

    it('classifies a client-abandoned discard as abandoned', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () =>
          serverDelta({
            status: 'discarded',
            timestamp: '2026-07-14T12:00:00Z',
            reason: 'client_abandoned',
          }),
      });
      expect(await client.abandonStatus('0x' + 'a'.repeat(30), 7, abandoned)).toBe('abandoned');
    });

    it('classifies a reasonless discard and a missing delta as unexpected', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () =>
          serverDelta({ status: 'discarded', timestamp: '2026-07-14T12:00:00Z' }),
      });
      expect(await client.abandonStatus('0x' + 'a'.repeat(30), 7, abandoned)).toBe('unexpected');

      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 404,
        statusText: 'Not Found',
        text: async () =>
          JSON.stringify({
            code: 'delta_not_found',
            message: "We couldn't find that. It may have been completed or removed.",
            meta: { retryable: false },
          }),
      });
      expect(await client.abandonStatus('0x' + 'a'.repeat(30), 7, abandoned)).toBe('unexpected');
    });

    it('classifies another delta at the nonce by its status, never as landed', async () => {
      // A Guardian execution archives the abandoned delta and takes its
      // nonce: its canonical delta means the abandoned transaction can no
      // longer land.
      const successor = '0x' + 'd'.repeat(64);
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          ...serverDelta({ status: 'canonical', timestamp: '2026-07-14T12:00:00Z' }),
          new_commitment: successor,
        }),
      });
      expect(await client.abandonStatus('0x' + 'a'.repeat(30), 7, abandoned)).toBe('abandoned');

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          ...serverDelta({ status: 'candidate', timestamp: '2026-07-14T12:00:00Z' }),
          new_commitment: successor,
        }),
      });
      expect(await client.abandonStatus('0x' + 'a'.repeat(30), 7, abandoned)).toBe('waiting');

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          ...serverDelta({
            status: 'retained',
            timestamp: '2026-07-14T12:00:00Z',
            reason: 'retry_exhausted',
          }),
          new_commitment: successor,
        }),
      });
      expect(await client.abandonStatus('0x' + 'a'.repeat(30), 7, abandoned)).toBe('unexpected');
    });
  });

  describe('signDeltaProposal', () => {
    it('should sign a delta proposal', async () => {
      client.setSigner(mockSigner);

      // Server returns snake_case
      const serverDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'base64summary' },
          signatures: [{ signer_id: '0x' + 'c'.repeat(64), signature: { scheme: 'falcon', signature: '0x' + 'd'.repeat(128) } }],
        },
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposer_id: '0x' + 'c'.repeat(64),
          cosigner_sigs: [
            {
              signer_id: '0x' + 'c'.repeat(64),
              signature: { scheme: 'falcon', signature: '0x' + 'd'.repeat(128) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => serverDelta,
      });

      // Client API uses camelCase
      const request = {
        accountId: '0x' + 'a'.repeat(30),
        commitment: '0x' + 'e'.repeat(64),
        signature: { scheme: 'falcon' as const, signature: '0x' + 'd'.repeat(128) },
      };

      const result = await client.signDeltaProposal(request);

      // Client returns camelCase
      const expectedDelta: DeltaObject = {
        accountId: '0x' + 'a'.repeat(30),
        nonce: 1,
        prevCommitment: '0x' + 'b'.repeat(64),
        newCommitment: undefined,
        deltaPayload: {
          txSummary: { data: 'base64summary' },
          signatures: [{ signerId: '0x' + 'c'.repeat(64), signature: { scheme: 'falcon', signature: '0x' + 'd'.repeat(128) } }],
          metadata: undefined,
        },
        ackSig: undefined,
        status: {
          status: 'pending',
          timestamp: '2024-01-01T00:00:00Z',
          proposerId: '0x' + 'c'.repeat(64),
          cosignerSigs: [
            {
              signerId: '0x' + 'c'.repeat(64),
              signature: { scheme: 'falcon', signature: '0x' + 'd'.repeat(128) },
              timestamp: '2024-01-01T00:00:00Z',
            },
          ],
        },
      };

      expect(result).toEqual(expectedDelta);

      // Wire format is snake_case
      expect(mockFetch).toHaveBeenCalledWith(
        'http://localhost:3000/delta/proposal',
        expect.objectContaining({
          method: 'PUT',
          body: JSON.stringify({
            account_id: '0x' + 'a'.repeat(30),
            commitment: '0x' + 'e'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'd'.repeat(128) },
          }),
        })
      );
    });
  });

  describe('pushDelta', () => {
    it('should push a delta for execution and return ack signature', async () => {
      client.setSigner(mockSigner);

      // Server returns snake_case - execution delta response has raw delta_payload
      const serverResponse = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 1,
        prev_commitment: '0x' + 'b'.repeat(64),
        new_commitment: '0x' + 'd'.repeat(64),
        delta_payload: { data: 'base64summary' },
        ack_sig: '0x' + 'f'.repeat(128),
        status: {
          status: 'candidate',
          timestamp: '2024-01-01T00:00:00Z',
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => serverResponse,
      });

      // Client API uses camelCase
      const executionDelta = {
        accountId: '0x' + 'a'.repeat(30),
        nonce: 1,
        prevCommitment: '0x' + 'b'.repeat(64),
        deltaPayload: { data: 'base64summary' },
        status: {
          status: 'pending' as const,
          timestamp: '2024-01-01T00:00:00Z',
          proposerId: '0x' + 'c'.repeat(64),
          cosignerSigs: [],
        },
      };

      const result = await client.pushDelta(executionDelta);

      // PushDeltaResponse only includes essential fields for execution
      expect(result.accountId).toBe('0x' + 'a'.repeat(30));
      expect(result.nonce).toBe(1);
      expect(result.newCommitment).toBe('0x' + 'd'.repeat(64));
      expect(result.ackSig).toBe('0x' + 'f'.repeat(128));

      expect(mockFetch).toHaveBeenCalledWith(
        'http://localhost:3000/delta',
        expect.objectContaining({
          method: 'POST',
        })
      );
    });
  });

  describe('getDelta', () => {
    it('should get a specific delta by nonce', async () => {
      client.setSigner(mockSigner);

      // Server returns snake_case
      const serverDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 5,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'base64summary' },
          signatures: [],
        },
        status: {
          status: 'canonical',
          timestamp: '2024-01-01T00:00:00Z',
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => serverDelta,
      });

      const result = await client.getDelta('0x' + 'a'.repeat(30), 5);

      // Client returns camelCase
      expect(result.accountId).toBe('0x' + 'a'.repeat(30));
      expect(result.nonce).toBe(5);
      expect(result.prevCommitment).toBe('0x' + 'b'.repeat(64));
      expect(result.status.status).toBe('canonical');

      expect(mockFetch).toHaveBeenCalledWith(
        expect.stringContaining('/delta?'),
        expect.objectContaining({ method: 'GET' })
      );
    });
  });

  describe('getDeltaSince', () => {
    it('should get merged delta since a nonce', async () => {
      client.setSigner(mockSigner);

      // Server returns snake_case
      const serverDelta = {
        account_id: '0x' + 'a'.repeat(30),
        nonce: 10,
        prev_commitment: '0x' + 'b'.repeat(64),
        delta_payload: {
          tx_summary: { data: 'base64mergeddata' },
          signatures: [],
        },
        status: {
          status: 'canonical',
          timestamp: '2024-01-01T00:00:00Z',
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => serverDelta,
      });

      const result = await client.getDeltaSince('0x' + 'a'.repeat(30), 5);

      // Client returns camelCase
      expect(result.accountId).toBe('0x' + 'a'.repeat(30));
      expect(result.nonce).toBe(10);
      expect(result.deltaPayload.txSummary.data).toBe('base64mergeddata');

      expect(mockFetch).toHaveBeenCalledWith(
        expect.stringContaining('/delta/since?'),
        expect.objectContaining({ method: 'GET' })
      );
    });
  });

  // --- getDeltaHistory (issue #413) -----

  describe('getDeltaHistory', () => {
    const accountId = '0x' + 'a'.repeat(30);

    const serverPage = {
      items: [
        {
          nonce: 5,
          status: 'canonical',
          timestamp: '2026-08-01T12:00:05Z',
          new_commitment: '0x' + 'c'.repeat(64),
          input_notes: [],
          output_notes: [
            {
              note_id: '0x' + 'd'.repeat(64),
              tag: 'p2id',
              note_type: 'public',
              assets: [
                { asset_id: '0x' + 'e'.repeat(30), kind: 'fungible', amount: '100' },
              ],
              sender: accountId,
              recipient: '0x' + 'f'.repeat(30),
            },
          ],
        },
        {
          nonce: 4,
          status: 'canonical',
          timestamp: '2026-08-01T12:00:04Z',
          new_commitment: null,
          input_notes: [],
          output_notes: [],
          decode_warnings: [{ section: 'tx_summary', reason: 'malformed_tx_summary' }],
        },
      ],
      next_cursor: 'opaque-cursor',
    };

    it('returns a camelCase page and maps notes and warnings', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => serverPage,
      });

      const result = await client.getDeltaHistory(accountId, { limit: 2 });

      expect(result.nextCursor).toBe('opaque-cursor');
      expect(result.entries).toHaveLength(2);
      expect(result.entries[0].nonce).toBe(5);
      expect(result.entries[0].newCommitment).toBe('0x' + 'c'.repeat(64));
      expect(result.entries[0].decodeWarnings).toEqual([]);
      expect(result.entries[0].status).toBe('canonical');
      expect(result.entries[0].outputNotes[0]).toEqual({
        noteId: '0x' + 'd'.repeat(64),
        tag: 'p2id',
        noteType: 'public',
        assets: [{ assetId: '0x' + 'e'.repeat(30), kind: 'fungible', amount: '100' }],
        sender: accountId,
        recipient: '0x' + 'f'.repeat(30),
      });
      expect(result.entries[1].newCommitment).toBeUndefined();
      expect(result.entries[1].decodeWarnings).toEqual([
        { section: 'tx_summary', reason: 'malformed_tx_summary' },
      ]);

      expect(mockFetch).toHaveBeenCalledWith(
        `http://localhost:3000/delta/history?account_id=${accountId}&limit=2`,
        expect.objectContaining({
          method: 'GET',
          headers: expect.objectContaining({
            'x-pubkey': mockSigner.publicKey,
          }),
        })
      );
    });

    it('signs the same key set it sends: omitted options stay omitted', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ items: [], next_cursor: null }),
      });

      const result = await client.getDeltaHistory(accountId);

      expect(result.entries).toEqual([]);
      expect(result.nextCursor).toBeUndefined();
      expect(mockFetch).toHaveBeenCalledWith(
        `http://localhost:3000/delta/history?account_id=${accountId}`,
        expect.anything()
      );
      // The signed payload must byte-match the server's canonical JSON
      // of its query struct: only account_id when limit/cursor are
      // omitted, and limit as a string when present.
      const signRequest = mockSigner.signRequest as ReturnType<typeof vi.fn>;
      const lastCall = signRequest.mock.calls.at(-1);
      if (lastCall === undefined) {
        throw new Error('Expected signRequest to be called');
      }
      const authPayload = lastCall[2];
      expect(authPayload.toCanonicalJson()).toBe(JSON.stringify({ account_id: accountId }));
    });

    it('passes the cursor through query and signed payload', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ items: [], next_cursor: null }),
      });

      await client.getDeltaHistory(accountId, { limit: 10, cursor: 'abc123' });

      expect(mockFetch).toHaveBeenCalledWith(
        `http://localhost:3000/delta/history?account_id=${accountId}&limit=10&cursor=abc123`,
        expect.anything()
      );
      const signRequest = mockSigner.signRequest as ReturnType<typeof vi.fn>;
      const lastCall = signRequest.mock.calls.at(-1);
      if (lastCall === undefined) {
        throw new Error('Expected signRequest to be called');
      }
      const authPayload = lastCall[2];
      expect(authPayload.toCanonicalJson()).toBe(
        JSON.stringify({ account_id: accountId, cursor: 'abc123', limit: '10' })
      );
    });
  });

  // --- lookupAccountByKeyCommitment -----

  describe('lookupAccountByKeyCommitment', () => {
    const keyCommitmentHex = '0x' + 'aa'.repeat(32);

    function makeLookupSigner() {
      return {
        commitment: keyCommitmentHex,
        publicKey: '0x' + 'bb'.repeat(897),
        scheme: 'falcon' as const,
        signAccountIdWithTimestamp: vi.fn(),
        signRequest: vi.fn(),
        signCommitment: vi.fn(),
        signLookupMessage: vi.fn().mockResolvedValue('0x' + 'cc'.repeat(762)),
      };
    }

    it('returns the parsed accounts list on a happy path', async () => {
      const signer = makeLookupSigner();
      client.setSigner(signer);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          accounts: [{ account_id: '0x7bfb0f38b0fafa103f86a805594170' }],
        }),
      });

      const result = await client.lookupAccountByKeyCommitment(keyCommitmentHex);

      expect(result.accounts).toHaveLength(1);
      expect(result.accounts[0].accountId).toBe('0x7bfb0f38b0fafa103f86a805594170');
      expect(signer.signLookupMessage).toHaveBeenCalledTimes(1);
      expect(signer.signLookupMessage).toHaveBeenCalledWith(
        keyCommitmentHex,
        expect.any(Number),
        { guardianEndpoint: 'http://localhost:3000' }
      );
    });

    it('treats an empty list as a successful response, not an error', async () => {
      const signer = makeLookupSigner();
      client.setSigner(signer);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ accounts: [] }),
      });

      const result = await client.lookupAccountByKeyCommitment(keyCommitmentHex);
      expect(result.accounts).toEqual([]);
    });

    it('returns multi-match results in order', async () => {
      const signer = makeLookupSigner();
      client.setSigner(signer);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({
          accounts: [
            { account_id: '0xaaa1' },
            { account_id: '0xbbb2' },
          ],
        }),
      });

      const result = await client.lookupAccountByKeyCommitment(keyCommitmentHex);
      expect(result.accounts.map((a) => a.accountId)).toEqual(['0xaaa1', '0xbbb2']);
    });

    it('attaches x-pubkey, x-signature, x-timestamp headers and uses /state/lookup with the query string', async () => {
      const signer = makeLookupSigner();
      client.setSigner(signer);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({ accounts: [] }),
      });

      await client.lookupAccountByKeyCommitment(keyCommitmentHex);

      expect(mockFetch).toHaveBeenCalledTimes(1);
      const [url, init] = mockFetch.mock.calls[0];
      expect(url).toBe(
        `http://localhost:3000/state/lookup?key_commitment=${encodeURIComponent(keyCommitmentHex)}`
      );
      expect(init.method).toBe('GET');
      expect(init.headers['x-pubkey']).toBe(signer.publicKey);
      expect(init.headers['x-signature']).toMatch(/^0x/);
      expect(init.headers['x-timestamp']).toMatch(/^\d+$/);
    });

    it('sends the EIP-712 format header for typed lookup signers', async () => {
      const signer = { ...makeLookupSigner(), requestAuthFormat: 'eip712' as const };
      client.setSigner(signer);
      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({ accounts: [] }) });

      await client.lookupAccountByKeyCommitment(keyCommitmentHex);

      expect(mockFetch.mock.calls[0][1].headers['x-auth-format']).toBe('eip712');
    });

    it('throws a clear error when no signer is configured', async () => {
      // No setSigner() call.
      await expect(
        client.lookupAccountByKeyCommitment(keyCommitmentHex)
      ).rejects.toThrow(/No signer configured/);
      expect(mockFetch).not.toHaveBeenCalled();
    });

    it('throws a clear error when the signer does not implement signLookupMessage', async () => {
      // Default mockSigner from the outer describe does NOT implement
      // signLookupMessage — the HTTP client must reject up front rather than
      // sending a request the server will reject.
      client.setSigner(mockSigner);
      await expect(
        client.lookupAccountByKeyCommitment(keyCommitmentHex)
      ).rejects.toThrow(/signLookupMessage/);
      expect(mockFetch).not.toHaveBeenCalled();
    });

    it('propagates HTTP errors from the server through GuardianHttpError', async () => {
      const signer = makeLookupSigner();
      client.setSigner(signer);
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 401,
        statusText: 'Unauthorized',
        text: async () => '{"code":"authentication_failed","error":"..."}',
      });

      const err = await client
        .lookupAccountByKeyCommitment(keyCommitmentHex)
        .catch((e) => e);
      expect(err).toBeInstanceOf(GuardianHttpError);
      expect(err.status).toBe(401);
    });

    it('rejects malformed server responses (missing accounts array)', async () => {
      const signer = makeLookupSigner();
      client.setSigner(signer);
      mockFetch.mockResolvedValueOnce({
        ok: true,
        json: async () => ({}),
      });

      await expect(
        client.lookupAccountByKeyCommitment(keyCommitmentHex)
      ).rejects.toThrow(/Malformed/);
    });
  });
});

describe('GuardianHttpError', () => {
  it('should create error with status, statusText, and body', () => {
    const error = new GuardianHttpError(404, 'Not Found', 'Resource not found');

    expect(error).toBeInstanceOf(Error);
    expect(error).toBeInstanceOf(GuardianHttpError);
    expect(error.status).toBe(404);
    expect(error.statusText).toBe('Not Found');
    expect(error.body).toBe('Resource not found');
    expect(error.message).toContain('404');
    expect(error.message).toContain('Not Found');
    expect(error.name).toBe('GuardianHttpError');
  });

  it('parses a { code, message, meta } body into structured accessors (feature 009)', () => {
    const body = JSON.stringify({
      code: 'rate_limit_exceeded',
      message: 'Too many requests — please try again shortly.',
      meta: { retryable: true, retry_after_secs: 30 },
    });
    const error = new GuardianHttpError(429, 'Too Many Requests', body);
    expect(error.code).toBe('rate_limit_exceeded');
    expect(error.userMessage).toBe('Too many requests — please try again shortly.');
    expect(error.meta?.retryable).toBe(true);
    expect(error.meta?.retryAfterSecs).toBe(30); // snake_case → camelCase
  });

  describe('policy module refusals', () => {
    const refused = (status: number, code: string, meta: Record<string, unknown>) =>
      new GuardianHttpError(status, 'Refused', JSON.stringify({ code, message: 'refused', meta }));

    it('parses a full denial into meta and moduleRefusal()', () => {
      const error = refused(403, 'GUARDIAN_MODULE_DENIED', {
        retryable: false,
        module: 'caps',
        reason_code: 'amount_cap_exceeded',
        layer: 'account',
        client_message: 'over the daily cap',
      });
      expect(error.code).toBe('module_denied');
      expect(error.meta).toMatchObject({
        module: 'caps',
        reasonCode: 'amount_cap_exceeded',
        layer: 'account',
        clientMessage: 'over the daily cap',
      });
      expect(error.moduleRefusal()).toEqual({
        kind: 'denied',
        module: 'caps',
        reasonCode: 'amount_cap_exceeded',
        layer: 'account',
        clientMessage: 'over the daily cap',
      });
      expect(error.isRetryable()).toBe(false);
    });

    it('reports a generic denial with only its reason code', () => {
      const error = refused(403, 'GUARDIAN_MODULE_DENIED', { retryable: false, reason_code: 'policy_denied' });
      expect(error.moduleRefusal()).toEqual({
        kind: 'denied',
        module: null,
        reasonCode: 'policy_denied',
        layer: null,
        clientMessage: null,
      });
    });

    it('reports an unavailable module as retryable', () => {
      const error = refused(503, 'GUARDIAN_MODULE_UNAVAILABLE', { retryable: true, module: 'caps' });
      expect(error.moduleRefusal()).toEqual({ kind: 'unavailable', module: 'caps' });
      expect(error.isRetryable()).toBe(true);
    });

    it('reports no refusal for other codes or a refusal missing its required field', () => {
      expect(refused(403, 'GUARDIAN_MODULE_DENIED', { retryable: false, module: 'caps' }).moduleRefusal()).toBeNull();
      expect(refused(503, 'GUARDIAN_MODULE_UNAVAILABLE', { retryable: true }).moduleRefusal()).toEqual({
        kind: 'unavailable',
        module: null,
      });
      expect(refused(409, 'GUARDIAN_EXECUTION_CONFLICT', { retryable: false, module: 'caps' }).moduleRefusal()).toBeNull();
      expect(new GuardianHttpError(502, 'Bad Gateway', 'upstream exploded').moduleRefusal()).toBeNull();
    });
  });

  it('leaves accessors undefined for a non-JSON / non-conforming body', () => {
    const plain = new GuardianHttpError(502, 'Bad Gateway', 'upstream exploded');
    expect(plain.code).toBeNull();
    expect(plain.releasedAt).toBeNull();
    expect(plain.userMessage).toBeUndefined();
    expect(plain.meta).toBeUndefined();
  });

  describe('retry classification (shared fixture)', () => {
    interface FixtureCase {
      name: string;
      body: Record<string, unknown> | null;
      http: { status: number; retryAfterHeader?: string };
      expected: { retryable: boolean; retryAfterSecs: number | null };
    }

    const fixture = JSON.parse(
      readFileSync(
        new URL('../../../fixtures/guardian-client/rate-limit-policy.json', import.meta.url),
        'utf-8'
      )
    ) as { cases: FixtureCase[] };

    it.each(fixture.cases.map((c) => [c.name, c] as const))('%s', (_name, c) => {
      const body = c.body === null ? 'plain failure' : JSON.stringify(c.body);
      const error = new GuardianHttpError(
        c.http.status,
        'error',
        body,
        c.http.retryAfterHeader ?? null
      );

      expect(error.isRetryable()).toBe(c.expected.retryable);
      expect(error.retryAfterSecs()).toBe(c.expected.retryAfterSecs ?? undefined);
    });
  });

  describe('module refusals (shared fixture)', () => {
    interface FixtureCase {
      name: string;
      body: Record<string, unknown>;
      http: { status: number };
      expected: { retryable: boolean; refusal: ModuleRefusal | null };
    }

    const fixture = JSON.parse(
      readFileSync(
        new URL('../../../fixtures/guardian-client/module-refusals.json', import.meta.url),
        'utf-8'
      )
    ) as { cases: FixtureCase[] };

    it.each(fixture.cases.map((c) => [c.name, c] as const))('%s', (_name, c) => {
      const error = new GuardianHttpError(c.http.status, 'error', JSON.stringify(c.body), null);

      expect(error.moduleRefusal()).toEqual(c.expected.refusal);
      expect(error.isRetryable()).toBe(c.expected.retryable);
    });
  });

  describe('error envelope contract (account-paused path)', () => {
    let client: GuardianHttpClient;
    beforeEach(() => {
      client = new GuardianHttpClient('http://localhost:3000');
      mockFetch.mockReset();
    });

    it('surfaces 403 signature_scheme_not_allowed with meta.scheme and meta.allowedSchemes', async () => {
      client.setSigner(mockSigner);

      const envelope = {
        code: 'signature_scheme_not_allowed',
        message: "This Guardian doesn't accept new accounts with that signature scheme.",
        meta: { retryable: false, scheme: 'falcon', allowed_schemes: ['ecdsa'] },
      };
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 403,
        statusText: 'Forbidden',
        text: async () => JSON.stringify(envelope),
      });

      const error = await client
        .pushDeltaProposal({
          accountId: '0x' + 'a'.repeat(30),
          nonce: 1,
          deltaPayload: { txSummary: { data: '' }, signatures: [] },
        })
        .catch((e) => e as GuardianHttpError);

      expect(error).toBeInstanceOf(GuardianHttpError);
      const e = error as GuardianHttpError;
      expect(e.status).toBe(403);
      expect(e.code).toBe('signature_scheme_not_allowed');
      expect(e.meta?.retryable).toBe(false);
      expect(e.meta?.scheme).toBe('falcon');
      expect(e.meta?.allowedSchemes).toEqual(['ecdsa']);
    });

    it('surfaces the blocking proposal of an execution conflict as meta.blockingProposalId', async () => {
      client.setSigner(mockSigner);
      const blocking = '0x' + 'b'.repeat(64);
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 409,
        statusText: 'Conflict',
        text: async () =>
          JSON.stringify({
            code: 'GUARDIAN_EXECUTION_CONFLICT',
            message: 'Another proposal is executing on this account.',
            meta: { retryable: false, blocking_proposal_id: blocking },
          }),
      });

      const error = await client
        .executeDeltaProposal('0x' + 'a'.repeat(30), '0x' + 'c'.repeat(64))
        .catch((e) => e as GuardianHttpError);

      expect(error).toBeInstanceOf(GuardianHttpError);
      const e = error as GuardianHttpError;
      expect(e.code).toBe('execution_conflict');
      expect(e.isRetryable()).toBe(false);
      expect(e.meta?.blockingProposalId).toBe(blocking);
    });

    it('surfaces a refused switch_guardian execution as proposal_executes_locally with meta.proposalType', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 409,
        statusText: 'Conflict',
        text: async () =>
          JSON.stringify({
            code: 'GUARDIAN_PROPOSAL_EXECUTES_LOCALLY',
            message: 'A guardian switch is executed by the wallet that finishes the handoff.',
            meta: { retryable: false, proposal_type: 'switch_guardian', reason: 'switch_guardian' },
          }),
      });

      const error = await client
        .executeDeltaProposal('0x' + 'a'.repeat(30), '0x' + 'c'.repeat(64))
        .catch((e) => e as GuardianHttpError);

      expect(error).toBeInstanceOf(GuardianHttpError);
      const e = error as GuardianHttpError;
      expect(e.status).toBe(409);
      expect(e.code).toBe('proposal_executes_locally');
      expect(e.rawCode).toBe('GUARDIAN_PROPOSAL_EXECUTES_LOCALLY');
      expect(e.isRetryable()).toBe(false);
      expect(e.meta?.proposalType).toBe('switch_guardian');
      expect(e.meta?.reason).toBe('switch_guardian');
    });

    it('drops a meta.reason outside the known vocabulary', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 409,
        statusText: 'Conflict',
        text: async () =>
          JSON.stringify({
            code: 'GUARDIAN_PROPOSAL_EXECUTES_LOCALLY',
            message: 'Execute it from your wallet instead.',
            meta: { retryable: false, proposal_type: 'p2id', reason: 'private_note' },
          }),
      });

      const e = (await client
        .executeDeltaProposal('0x' + 'a'.repeat(30), '0x' + 'c'.repeat(64))
        .catch((error) => error)) as GuardianHttpError;

      expect(e.meta?.reason).toBeUndefined();
    });

    it('omits meta.allowedSchemes rather than exposing a partial list when an element is malformed', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 403,
        statusText: 'Forbidden',
        text: async () =>
          JSON.stringify({
            code: 'signature_scheme_not_allowed',
            message: 'x',
            meta: { retryable: false, scheme: 'falcon', allowed_schemes: ['ecdsa', 7] },
          }),
      });
      const e = (await client
        .pushDeltaProposal({
          accountId: '0x' + 'a'.repeat(30),
          nonce: 1,
          deltaPayload: { txSummary: { data: '' }, signatures: [] },
        })
        .catch((err) => err)) as GuardianHttpError;
      expect(e.code).toBe('signature_scheme_not_allowed');
      expect(e.meta?.scheme).toBe('falcon');
      expect(e.meta?.allowedSchemes).toBeUndefined();
    });

    it('surfaces 409 GUARDIAN_ACCOUNT_PAUSED with a parseable error envelope on pushDeltaProposal', async () => {
      client.setSigner(mockSigner);

      // The server's GuardianError::AccountPaused → IntoResponse contract,
      // reshaped to { code, message, meta } (feature 009). Locks client/server
      // in lockstep: a regression to the legacy { success, error, paused_* } or
      // "(400, {delta: {account_id: 'error text'}})" shape would break this.
      const envelope = {
        code: 'GUARDIAN_ACCOUNT_PAUSED',
        message: "This account is paused and can't approve transactions right now.",
        meta: {
          retryable: false,
          paused_at: '2026-05-20T10:00:00Z',
          paused_reason: 'compliance review',
        },
      };

      mockFetch.mockResolvedValueOnce({
        ok: false,
        headers: new Headers(),
        status: 409,
        statusText: 'Conflict',
        text: async () => JSON.stringify(envelope),
      });

      const request = {
        accountId: '0x' + 'a'.repeat(30),
        nonce: 1,
        deltaPayload: { txSummary: { data: '' }, signatures: [] },
      };

      const error = await client
        .pushDeltaProposal(request)
        .catch((e) => e as GuardianHttpError);

      expect(error).toBeInstanceOf(GuardianHttpError);
      const e = error as GuardianHttpError;
      expect(e.status).toBe(409);

      // Structured accessors parsed from { code, message, meta } (feature 009).
      expect(e.code).toBe('account_paused');
      expect(e.rawCode).toBe('GUARDIAN_ACCOUNT_PAUSED');
      expect(typeof e.userMessage).toBe('string');
      expect(e.userMessage).not.toContain('compliance review'); // sanitized
      expect(e.meta?.retryable).toBe(false);
      expect(e.meta?.pausedAt).toBe('2026-05-20T10:00:00Z');
      expect(e.meta?.pausedReason).toBe('compliance review');

      const parsed = JSON.parse(e.body);
      // Legacy fields gone; not a domain object.
      expect(parsed.success).toBeUndefined();
      expect(parsed.error).toBeUndefined();
      expect(parsed.delta).toBeUndefined();
    });

    it('does not retry a terminal 401 authentication_failed rejection', async () => {
      client.setSigner(mockSigner);
      const envelope = {
        code: 'authentication_failed',
        message: 'Guardian could not authenticate this request.',
        meta: { retryable: false },
      };
      mockFetch.mockResolvedValue({
        ok: false,
        headers: new Headers(),
        status: 401,
        statusText: 'Unauthorized',
        text: async () => JSON.stringify(envelope),
      });

      const error = await client
        .pushDeltaProposal({
          accountId: '0x' + 'a'.repeat(30),
          nonce: 1,
          deltaPayload: { txSummary: { data: '' }, signatures: [] },
        })
        .catch((e) => e as GuardianHttpError);

      expect(error).toBeInstanceOf(GuardianHttpError);
      const e = error as GuardianHttpError;
      expect(e.status).toBe(401);
      expect(e.code).toBe('authentication_failed');
      expect(typeof e.userMessage).toBe('string');
      expect(mockFetch).toHaveBeenCalledTimes(1);
      const parsed = JSON.parse(e.body);
      expect(parsed.success).toBeUndefined();
      expect(parsed.delta).toBeUndefined();
    });

    it('retries an authentication_replay rejection with a fresh timestamp and signature', async () => {
      client.setSigner(mockSigner);
      const signRequest = mockSigner.signRequest;
      if (!signRequest) {
        throw new Error('test signer must implement signRequest');
      }
      const signRequestMock = vi.mocked(signRequest);
      signRequestMock.mockClear();
      const signatureForTimestamp = (_accountId: string, timestamp: number) =>
        `0x${timestamp.toString(16).padStart(128, '0')}`;
      signRequestMock
        .mockImplementationOnce(signatureForTimestamp)
        .mockImplementationOnce(signatureForTimestamp);
      const replayResponse = {
        ok: false,
        headers: new Headers(),
        status: 401,
        statusText: 'Unauthorized',
        text: async () =>
          JSON.stringify({
            code: 'authentication_replay',
            message: 'Guardian received this request out of order. Please try again.',
            meta: { retryable: true },
          }),
      };
      const serverResponse = {
        delta: {
          account_id: '0x' + 'a'.repeat(30),
          nonce: 1,
          prev_commitment: '0x' + 'b'.repeat(64),
          delta_payload: { tx_summary: { data: '' }, signatures: [] },
          status: {
            status: 'pending',
            timestamp: '2024-01-01T00:00:00Z',
            proposer_id: '0x' + 'c'.repeat(64),
            cosigner_sigs: [],
          },
        },
        commitment: '0x' + 'd'.repeat(64),
      };
      mockFetch
        .mockResolvedValueOnce(replayResponse)
        .mockResolvedValueOnce({ ok: true, json: async () => serverResponse });

      const result = await client.pushDeltaProposal({
        accountId: '0x' + 'a'.repeat(30),
        nonce: 1,
        deltaPayload: { txSummary: { data: '' }, signatures: [] },
      });

      expect(result.commitment).toBe('0x' + 'd'.repeat(64));
      expect(mockFetch).toHaveBeenCalledTimes(2);
      const timestamps = mockFetch.mock.calls.map((call) =>
        Number((call[1].headers as Record<string, string>)['x-timestamp'])
      );
      const signatures = mockFetch.mock.calls.map(
        (call) => (call[1].headers as Record<string, string>)['x-signature']
      );
      expect(timestamps[1]).toBeGreaterThan(timestamps[0]);
      expect(signatures[1]).not.toBe(signatures[0]);
      expect(signRequestMock).toHaveBeenCalledTimes(2);
    });

    it('gives up after exhausting the bounded replay retry budget', async () => {
      client.setSigner(mockSigner);
      mockFetch.mockResolvedValue({
        ok: false,
        headers: new Headers(),
        status: 401,
        statusText: 'Unauthorized',
        text: async () =>
          JSON.stringify({
            code: 'authentication_replay',
            message: 'Guardian received this request out of order. Please try again.',
            meta: { retryable: true },
          }),
      });

      const error = await client
        .pushDeltaProposal({
          accountId: '0x' + 'a'.repeat(30),
          nonce: 1,
          deltaPayload: { txSummary: { data: '' }, signatures: [] },
        })
        .catch((e) => e as GuardianHttpError);

      expect(error).toBeInstanceOf(GuardianHttpError);
      const e = error as GuardianHttpError;
      expect(e.code).toBe('authentication_replay');
      expect(e.meta?.retryable).toBe(true);
      expect(mockFetch).toHaveBeenCalledTimes(3);
    });
  });
});

describe('GuardianHttpClient sessions', () => {
  const sessionPublicKey = '0x02' + 'c'.repeat(64);
  const stateBody = {
    account_id: '0xabc',
    commitment: '0x' + '0'.repeat(64),
    state_json: { data: 'AAAA' },
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
    auth_scheme: 'falcon',
  };
  let client: GuardianHttpClient;
  let session: SessionRequestSigner;

  function sessionExpiringIn(seconds: number): SessionRequestSigner {
    const timestamps = new SessionTimestamps();
    return {
      publicKey: sessionPublicKey,
      nextTimestamp: vi.fn((accountId: string, afterReplay: boolean) =>
        timestamps.next(accountId, afterReplay)
      ),
      writeSequencer: new WriteSequencer(),
      signerCommitment: mockSigner.commitment,
      expiresAt: Math.floor(Date.now() / 1000) + seconds,
      signRequest: vi.fn().mockReturnValue('0x' + 'd'.repeat(128)),
      signLogout: vi.fn().mockReturnValue('0x' + 'e'.repeat(128)),
      onEnded: vi.fn(),
    };
  }

  function lastHeaders(): Record<string, string> {
    return mockFetch.mock.calls.at(-1)![1].headers as Record<string, string>;
  }

  function rejectWith(code: string, status = 401): void {
    mockFetch.mockResolvedValueOnce({
      ok: false,
      headers: new Headers(),
      status,
      statusText: 'Unauthorized',
      text: async () => JSON.stringify({ code, message: code, meta: { retryable: false } }),
    });
  }

  beforeEach(() => {
    client = new GuardianHttpClient('http://localhost:3000');
    client.setSigner(mockSigner);
    session = sessionExpiringIn(3600);
    mockFetch.mockReset();
  });

  afterEach(() => {
    vi.clearAllMocks();
  });

  it('signs every session-eligible route with the session key', async () => {
    client.setSession(session);
    const accountId = '0xabc';
    const calls: Array<[string, () => Promise<unknown>]> = [
      ['getState', () => client.getState(accountId)],
      ['getCanonicalNonce', () => client.getCanonicalNonce(accountId)],
      ['getStateTail', () => client.getStateTail(accountId)],
      ['getDelta', () => client.getDelta(accountId, 1)],
      ['getDeltaSince', () => client.getDeltaSince(accountId, 1)],
      ['getDeltaHistory', () => client.getDeltaHistory(accountId)],
      ['getDeltaProposals', () => client.getDeltaProposals(accountId)],
      ['getDeltaProposal', () => client.getDeltaProposal(accountId, '0x' + 'e'.repeat(64))],
      ['getDeltaProposalExecution', () => client.getDeltaProposalExecution(accountId, '0xproposal')],
      ['getCurrentExecution', () => client.getCurrentExecution(accountId)],
      [
        'pushDeltaProposal',
        () =>
          client.pushDeltaProposal({
            accountId,
            nonce: 1,
            deltaPayload: { txSummary: { data: 'AAAA' }, signatures: [] },
          }),
      ],
      [
        'signDeltaProposal',
        () =>
          client.signDeltaProposal({
            accountId,
            commitment: '0x' + 'e'.repeat(64),
            signature: { scheme: 'falcon', signature: '0x' + 'd'.repeat(128) },
          }),
      ],
    ];

    for (const [name, call] of calls) {
      // Only the request headers matter; the empty body may fail to parse.
      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({}) });
      await call().catch(() => undefined);
      expect(lastHeaders()['x-auth-format'], name).toBe('session-v2');
      expect(lastHeaders()['x-pubkey'], name).toBe(sessionPublicKey);
    }
    expect(session.signRequest).toHaveBeenCalledTimes(calls.length);
    expect(session.nextTimestamp).toHaveBeenCalledTimes(calls.length);
    expect(vi.mocked(session.nextTimestamp).mock.calls.every(([id]) => id === accountId)).toBe(true);
    expect(vi.mocked(session.signRequest).mock.calls.map(([operation]) => operation)).toEqual([
      SessionOperation.GetState,
      SessionOperation.GetCanonicalNonce,
      SessionOperation.GetStateTail,
      SessionOperation.GetDelta,
      SessionOperation.GetDeltaSince,
      SessionOperation.GetDeltaHistory,
      SessionOperation.GetDeltaProposals,
      SessionOperation.GetDeltaProposal,
      SessionOperation.GetDeltaProposalExecution,
      SessionOperation.GetCurrentExecution,
      SessionOperation.PushDeltaProposal,
      SessionOperation.SignDeltaProposal,
    ]);
    expect(mockSigner.signRequest).not.toHaveBeenCalled();
  });

  it('does not use a session without a wallet signer', () => {
    const unsigned = new GuardianHttpClient('http://localhost:3000');
    unsigned.setSession(session);
    expect(unsigned.getSession()).toBeNull();
  });

  it('re-signs a replay-rejected request with the session', async () => {
    client.setSession(session);
    mockFetch.mockResolvedValueOnce({
      ok: false,
      headers: new Headers(),
      status: 401,
      statusText: 'Unauthorized',
      text: async () =>
        JSON.stringify({
          code: 'authentication_replay',
          message: 'replay',
          meta: { retryable: true },
        }),
    });
    mockFetch.mockResolvedValueOnce({ ok: true, json: async () => stateBody });

    await client.getState('0xabc');

    expect(mockFetch).toHaveBeenCalledTimes(2);
    const [first, second] = mockFetch.mock.calls.map(([, init]) => init.headers);
    expect(second['x-auth-format']).toBe('session-v2');
    expect(second['x-timestamp']).not.toBe(first['x-timestamp']);
    expect(session.signRequest).toHaveBeenCalledTimes(2);
    expect(client.getSession()).toBe(session);
  });

  it('re-signs a push with the wallet when Guardian takes it only from the wallet', async () => {
    client.setSession(session);
    rejectWith('wallet_signature_required', 403);
    mockFetch.mockResolvedValueOnce({
      ok: true,
      json: async () => ({
        account_id: '0xabc',
        nonce: 1,
        new_commitment: '0x' + 'd'.repeat(64),
        ack_sig: '0x' + 'f'.repeat(128),
      }),
    });

    const result = await client.pushDelta({
      accountId: '0xabc',
      nonce: 1,
      prevCommitment: '0x' + 'b'.repeat(64),
      deltaPayload: { data: 'AAAA' },
      status: { status: 'pending', timestamp: '2026-01-01T00:00:00Z', proposerId: '0x01', cosignerSigs: [] },
    });

    expect(result.ackSig).toBe('0x' + 'f'.repeat(128));
    const [first, second] = mockFetch.mock.calls.map(([, init]) => init.headers);
    expect(first['x-auth-format']).toBe('session-v2');
    expect(second['x-pubkey']).toBe(mockSigner.publicKey);
    expect(client.getSession()).toBe(session);
    expect(session.onEnded).not.toHaveBeenCalled();
  });

  it('does not use a session granted by another wallet', async () => {
    client.setSession({ ...session, signerCommitment: '0x' + '9'.repeat(64) });
    expect(client.getSession()).toBeNull();
    mockFetch.mockResolvedValueOnce({ ok: true, json: async () => stateBody });

    await client.getState('0xabc');

    expect(lastHeaders()['x-pubkey']).toBe(mockSigner.publicKey);
    expect(session.signRequest).not.toHaveBeenCalled();
    expect(session.onEnded).not.toHaveBeenCalled();
  });

  it('signs per-account requests with the session key', async () => {
    client.setSession(session);
    mockFetch.mockResolvedValueOnce({ ok: true, json: async () => stateBody });

    await client.getState('0xabc');

    expect(lastHeaders()).toMatchObject({
      'x-pubkey': sessionPublicKey,
      'x-signature': '0x' + 'd'.repeat(128),
      'x-auth-format': 'session-v2',
    });
    expect(session.signRequest).toHaveBeenCalledOnce();
    expect(mockSigner.signRequest).not.toHaveBeenCalled();
  });

  it('keeps configure on the wallet while a session is set', async () => {
    client.setSession(session);
    mockFetch.mockResolvedValueOnce({
      ok: true,
      json: async () => ({ success: true, message: 'ok', ack_pubkey: '0x01' }),
    });

    await client.configure({
      accountId: '0xabc',
      auth: { MidenFalconRpo: { cosigner_commitments: [] } },
      initialState: { data: 'AAAA', accountId: '0xabc' },
    });

    expect(lastHeaders()['x-pubkey']).toBe(mockSigner.publicKey);
    expect(lastHeaders()['x-auth-format']).toBeUndefined();
    expect(session.signRequest).not.toHaveBeenCalled();
  });

  it('signs the execution request and its status reads with the session', async () => {
    client.setSession(session);
    const execution = {
      account_id: '0xabc',
      proposal_id: '0xproposal',
      state: 'pending',
      newly_accepted: true,
      proposal_exists: true,
      ignored_signatures: 0,
      updated_at: '2026-09-30T12:00:00Z',
    };
    mockFetch
      .mockResolvedValueOnce({ ok: true, json: async () => execution })
      .mockResolvedValueOnce({ ok: true, json: async () => execution })
      .mockResolvedValueOnce({ ok: true, json: async () => ({ execution }) });

    await client.executeDeltaProposal('0xabc', '0xproposal');
    expect(lastHeaders()['x-auth-format']).toBe('session-v2');
    expect(vi.mocked(session.signRequest).mock.calls[0][0]).toBe(
      SessionOperation.ExecuteDeltaProposal
    );
    expect(vi.mocked(session.signRequest).mock.calls[0][3].toBytes()).toEqual(
      RequestAuthPayload.forOperation('ExecuteDeltaProposal', {
        account_id: '0xabc',
        proposal_id: '0xproposal',
      }).toBytes(),
    );

    await client.getDeltaProposalExecution('0xabc', '0xproposal');
    expect(lastHeaders()['x-auth-format']).toBe('session-v2');
    await client.getCurrentExecution('0xabc');
    expect(lastHeaders()['x-auth-format']).toBe('session-v2');

    expect(mockSigner.signRequest).not.toHaveBeenCalled();
    expect(session.signRequest).toHaveBeenCalledTimes(3);
  });

  it('signs pushDelta with the session and keeps abandonCandidate on the wallet', async () => {
    client.setSession(session);
    mockFetch.mockResolvedValueOnce({
      ok: true,
      json: async () => ({
        account_id: '0xabc',
        nonce: 1,
        new_commitment: '0x' + 'd'.repeat(64),
        ack_sig: '0x01',
        ack_pubkey: '0x02',
        ack_scheme: 'falcon',
      }),
    });

    await client.pushDelta({
      accountId: '0xabc',
      nonce: 1,
      prevCommitment: '0x' + 'b'.repeat(64),
      deltaPayload: { data: 'base64summary' },
      status: {
        status: 'pending' as const,
        timestamp: '2024-01-01T00:00:00Z',
        proposerId: '0x' + 'c'.repeat(64),
        cosignerSigs: [],
      },
    });
    expect(lastHeaders()).toMatchObject({
      'x-pubkey': sessionPublicKey,
      'x-auth-format': 'session-v2',
    });
    expect(session.signRequest).toHaveBeenCalledOnce();

    mockFetch.mockResolvedValueOnce({
      ok: true,
      json: async () => ({
        account_id: '0xabc',
        nonce: 1,
        state: 'abandon_requested',
        abandon_requested_at: '2024-01-01T00:00:00Z',
        commitment: '0x' + 'd'.repeat(64),
      }),
    });
    await client.abandonCandidate('0xabc', 1, '0x' + 'b'.repeat(64));
    expect(lastHeaders()['x-pubkey']).toBe(mockSigner.publicKey);
    expect(lastHeaders()['x-auth-format']).toBeUndefined();
    expect(session.signRequest).toHaveBeenCalledOnce();
  });

  it('revokes every session with a wallet signature and stops using the session', async () => {
    const wallet: Signer = {
      ...mockSigner,
      signSessionRevokeAll: vi.fn().mockReturnValue('0x' + '7'.repeat(128)),
    };
    client.setSigner(wallet);
    client.setSession(session);
    mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({ revoked: 2 }) });

    await expect(client.revokeAllSessions()).resolves.toBe(2);

    const [url, init] = mockFetch.mock.calls[0];
    expect(url).toBe('http://localhost:3000/session/revoke-all');
    expect(init.method).toBe('POST');
    expect(JSON.parse(init.body)).toEqual({ signer_commitment: mockSigner.commitment });
    expect(init.headers).toMatchObject({
      'x-pubkey': mockSigner.publicKey,
      'x-signature': '0x' + '7'.repeat(128),
    });
    expect(init.headers['x-auth-format']).toBeUndefined();
    const timestamp = Number(init.headers['x-timestamp']);
    expect(wallet.signSessionRevokeAll).toHaveBeenCalledWith(mockSigner.commitment, timestamp, {
      guardianEndpoint: 'http://localhost:3000',
    });
    expect(client.getSession()).toBeNull();
    expect(session.onEnded).toHaveBeenCalledExactlyOnceWith('logout');
    expect(session.signRequest).not.toHaveBeenCalled();
  });

  it('keeps a session started while revoke-all is in flight', async () => {
    client.setSigner({
      ...mockSigner,
      signSessionRevokeAll: vi.fn().mockReturnValue('0x' + '7'.repeat(128)),
    });
    client.setSession(session);
    let respond!: (value: unknown) => void;
    mockFetch.mockReturnValueOnce(new Promise((resolve) => (respond = resolve)));
    const pending = client.revokeAllSessions();
    await vi.waitFor(() => expect(mockFetch).toHaveBeenCalledOnce());

    const started = sessionExpiringIn(3600);
    client.setSession(started);
    respond({ ok: true, json: async () => ({ revoked: 1 }) });
    await expect(pending).resolves.toBe(1);

    expect(client.getSession()).toBe(started);
    expect(started.onEnded).not.toHaveBeenCalled();
    expect(session.onEnded).toHaveBeenCalledExactlyOnceWith('logout');
  });

  it('keeps the session when revoke-all fails', async () => {
    client.setSigner({
      ...mockSigner,
      signSessionRevokeAll: vi.fn().mockReturnValue('0x' + '7'.repeat(128)),
    });
    client.setSession(session);
    mockFetch.mockRejectedValueOnce(new TypeError('network down'));

    await expect(client.revokeAllSessions()).rejects.toThrow();

    expect(client.getSession()).toBe(session);
    expect(session.onEnded).not.toHaveBeenCalled();
  });

  it('drops a session the server ended and lets the wallet sign the next request', async () => {
    const reasons = {
      session_revoked: 'revoked',
      session_expired: 'expired',
      authentication_failed: 'rejected',
    } as const;
    for (const [code, reason] of Object.entries(reasons)) {
      const current = sessionExpiringIn(3600);
      client.setSession(current);
      rejectWith(code);

      await expect(client.getState('0xabc')).rejects.toMatchObject({ code });
      expect(client.getSession()).toBeNull();
      expect(current.onEnded).toHaveBeenCalledExactlyOnceWith(reason);

      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => stateBody });
      await client.getState('0xabc');
      expect(lastHeaders()['x-pubkey']).toBe(mockSigner.publicKey);
    }
  });

  it('keeps the session on errors that do not end it', async () => {
    client.setSession(session);
    // `authorization_failed`: the signer does not cosign this account, but the
    // session still works for its other accounts.
    for (const code of ['wallet_signature_required', 'authorization_failed']) {
      rejectWith(code, 403);

      await expect(client.getState('0xabc')).rejects.toMatchObject({ code });

      expect(client.getSession()).toBe(session);
    }
    expect(session.onEnded).not.toHaveBeenCalled();
  });

  it('keeps the session when the device clock is outside the timestamp window', async () => {
    client.setSession(session);
    rejectWith('timestamp_out_of_window');

    await expect(client.getState('0xabc')).rejects.toMatchObject({
      code: 'timestamp_out_of_window',
    });
    expect(client.getSession()).toBe(session);
    expect(session.onEnded).not.toHaveBeenCalled();
    expect(mockFetch).toHaveBeenCalledTimes(1);
  });

  it('a late rejection of an old session ends it but leaves the new one in use', async () => {
    client.setSession(session);
    let respond!: (value: unknown) => void;
    mockFetch.mockReturnValueOnce(new Promise((resolve) => (respond = resolve)));
    const pending = client.getState('0xabc');
    await vi.waitFor(() => expect(mockFetch).toHaveBeenCalledOnce());

    const next = sessionExpiringIn(3600);
    client.setSession(next);
    respond({
      ok: false,
      headers: new Headers(),
      status: 401,
      statusText: 'Unauthorized',
      text: async () =>
        JSON.stringify({ code: 'session_revoked', message: 'ended', meta: { retryable: false } }),
    });
    await expect(pending).rejects.toMatchObject({ code: 'session_revoked' });

    expect(client.getSession()).toBe(next);
    expect(session.onEnded).toHaveBeenCalledExactlyOnceWith('revoked');
    expect(next.onEnded).not.toHaveBeenCalled();
  });

  it('tells a session it ended only once', async () => {
    client.setSession(session);
    rejectWith('session_revoked');
    rejectWith('session_revoked');

    const results = await Promise.allSettled([client.getState('0xabc'), client.getState('0xabc')]);

    expect(results.map((r) => r.status)).toEqual(['rejected', 'rejected']);
    expect(session.onEnded).toHaveBeenCalledExactlyOnceWith('revoked');
  });

  it('falls back to the wallet when the session is about to expire', async () => {
    const expiring = sessionExpiringIn(10);
    client.setSession(expiring);
    expect(client.getSession()).toBeNull();
    expect(expiring.onEnded).toHaveBeenCalledExactlyOnceWith('expired');
    mockFetch.mockResolvedValueOnce({ ok: true, json: async () => stateBody });

    await client.getState('0xabc');

    expect(lastHeaders()['x-pubkey']).toBe(mockSigner.publicKey);
    expect(lastHeaders()['x-auth-format']).toBeUndefined();
  });

  it('sends a session write to an account only after the previous one finished', async () => {
    client.setSession(session);
    let releaseFirst!: () => void;
    const delta = {
      account_id: '0xabc',
      nonce: 1,
      status: { status: 'pending', timestamp: '2026-01-01T00:00:00Z', proposer_id: '0x1', cosigner_sigs: [] },
      delta_payload: {},
      prev_commitment: '0x00',
    };
    mockFetch
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            releaseFirst = () => resolve({ ok: true, json: async () => ({ delta, commitment: '0x1' }) });
          })
      )
      .mockResolvedValueOnce({ ok: true, json: async () => ({ delta, commitment: '0x2' }) });
    const proposal = { accountId: '0xabc', nonce: 1, deltaPayload: { txSummary: { data: 'AAAA' }, signatures: [] } };

    const first = client.pushDeltaProposal(proposal).catch(() => undefined);
    const second = client.pushDeltaProposal(proposal).catch(() => undefined);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(mockFetch).toHaveBeenCalledTimes(1);

    releaseFirst();
    await Promise.all([first, second]);
    expect(mockFetch).toHaveBeenCalledTimes(2);
    const [firstTimestamp, secondTimestamp] = mockFetch.mock.calls.map(
      ([, init]) => Number(init.headers['x-timestamp'])
    );
    expect(secondTimestamp).toBeGreaterThan(firstTimestamp);
  });

  it('moves a write queued on a replaced session into the new session\'s turn', async () => {
    const replacement = { ...sessionExpiringIn(3600), publicKey: '0x03' + 'f'.repeat(64) };
    client.setSession(session);
    const delta = {
      account_id: '0xabc',
      nonce: 1,
      status: { status: 'pending', timestamp: '2026-01-01T00:00:00Z', proposer_id: '0x1', cosigner_sigs: [] },
      delta_payload: {},
      prev_commitment: '0x00',
    };
    const done = { ok: true, json: async () => ({ delta, commitment: '0x1' }) };
    const releases: Array<() => void> = [];
    mockFetch.mockImplementation(
      () => new Promise((resolve) => releases.push(() => resolve(done)))
    );
    const proposal = { accountId: '0xabc', nonce: 1, deltaPayload: { txSummary: { data: 'AAAA' }, signatures: [] } };
    const settle = () => new Promise((resolve) => setTimeout(resolve, 20));

    const first = client.pushDeltaProposal(proposal).catch(() => undefined);
    const queued = client.pushDeltaProposal(proposal).catch(() => undefined);
    await settle();
    client.setSession(replacement);
    const onReplacement = client.pushDeltaProposal(proposal).catch(() => undefined);
    await settle();
    expect(mockFetch).toHaveBeenCalledTimes(2);

    releases[0]();
    await settle();
    expect(mockFetch).toHaveBeenCalledTimes(2);

    releases[1]();
    await settle();
    expect(mockFetch).toHaveBeenCalledTimes(3);
    releases[2]();
    await Promise.all([first, queued, onReplacement]);
    expect(mockFetch.mock.calls.map(([, init]) => init.headers['x-pubkey'])).toEqual([
      sessionPublicKey,
      replacement.publicKey,
      replacement.publicKey,
    ]);
    expect(session.signRequest).toHaveBeenCalledTimes(1);
    mockFetch.mockReset();
  });

  it('does not order session reads', async () => {
    client.setSession(session);
    mockFetch.mockImplementation(() => new Promise(() => undefined));
    void client.getState('0xabc');
    void client.getState('0xabc');
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(mockFetch).toHaveBeenCalledTimes(2);
    mockFetch.mockReset();
  });

  it('refuses a Guardian that does not report session request version 2', async () => {
    for (const body of [
      { signer_commitment: '0x11', expires_at: '2026-10-06T18:00:00+00:00' },
      {
        signer_commitment: '0x11',
        expires_at: '2026-10-06T18:00:00+00:00',
        request_auth_version: 3,
      },
    ]) {
      mockFetch.mockResolvedValueOnce({ ok: true, json: async () => body });
      await expect(
        client.createSession({
          scheme: 'falcon',
          signature: '0x00',
          grant: {
            signerCommitment: '0x11',
            sessionPublicKey: sessionPublicKey,
            origin: '',
            issuedAt: 0,
            expiresAt: 1,
            guardianCommitment: '0x22',
            network: 'devnet',
          },
        })
      ).rejects.toBeInstanceOf(UnsupportedAuthVersionError);
    }
  });

  it('keeps the session and does not retry when Guardian refuses its request format', async () => {
    client.setSession(session);
    rejectWith('unsupported_auth_version', 400);

    const error = await client.getState('0xabc').catch((err: unknown) => err);

    expect(error).toBeInstanceOf(GuardianHttpError);
    expect((error as GuardianHttpError).code).toBe('unsupported_auth_version');
    expect(mockFetch).toHaveBeenCalledTimes(1);
    expect(client.getSession()).toBe(session);
    expect(session.onEnded).not.toHaveBeenCalled();
  });

  it('posts a session grant in the server shape', async () => {
    mockFetch.mockResolvedValueOnce({
      ok: true,
      json: async () => ({
        signer_commitment: '0x11',
        expires_at: '2026-10-06T18:00:00+00:00',
        request_auth_version: 2,
      }),
    });

    const created = await client.createSession({
      scheme: 'ecdsa',
      authFormat: 'eip712',
      publicKey: '0x03' + 'f'.repeat(64),
      signature: '0x' + '9'.repeat(130),
      grant: {
        signerCommitment: '0x11',
        sessionPublicKey,
        origin: 'https://app.example',
        issuedAt: 1791280800,
        expiresAt: 1791309600,
        guardianCommitment: '0x22',
        network: 'devnet',
      },
    });

    expect(created).toEqual({
      signerCommitment: '0x11',
      expiresAt: '2026-10-06T18:00:00+00:00',
      requestAuthVersion: 2,
    });
    const [url, init] = mockFetch.mock.calls[0];
    expect(url).toBe('http://localhost:3000/session');
    expect(init.method).toBe('POST');
    expect(JSON.parse(init.body)).toEqual({
      scheme: 'ecdsa',
      auth_format: 'eip712',
      public_key: '0x03' + 'f'.repeat(64),
      signature: '0x' + '9'.repeat(130),
      grant: {
        signer_commitment: '0x11',
        session_public_key: sessionPublicKey,
        origin: 'https://app.example',
        issued_at: 1791280800,
        expires_at: 1791309600,
        guardian_commitment: '0x22',
        network: 'devnet',
      },
    });
  });

  it('revokes with a session-key-signed logout and stops using the session', async () => {
    client.setSession(session);
    mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({ revoked: true }) });

    await expect(client.revokeSession()).resolves.toBe(true);

    const [url, init] = mockFetch.mock.calls[0];
    expect(url).toBe('http://localhost:3000/session/logout');
    expect(init.headers).toMatchObject({
      'x-pubkey': sessionPublicKey,
      'x-signature': '0x' + 'e'.repeat(128),
    });
    const timestamp = Number(init.headers['x-timestamp']);
    expect(session.signLogout).toHaveBeenCalledWith(timestamp);
    expect(client.getSession()).toBeNull();
    expect(session.onEnded).toHaveBeenCalledExactlyOnceWith('logout');
    await expect(client.revokeSession()).resolves.toBe(false);
  });

  it('keeps the session when logout fails', async () => {
    client.setSession(session);
    rejectWith('storage_error', 500);

    await expect(client.revokeSession()).rejects.toMatchObject({ code: 'storage_error' });

    expect(client.getSession()).toBe(session);
    expect(session.onEnded).not.toHaveBeenCalled();
  });

  it('logs out a given session without touching the current one', async () => {
    const old = sessionExpiringIn(3600);
    client.setSession(session);
    mockFetch.mockResolvedValueOnce({ ok: true, json: async () => ({ revoked: true }) });

    await expect(client.revokeSession(old)).resolves.toBe(true);

    expect(old.signLogout).toHaveBeenCalledOnce();
    expect(client.getSession()).toBe(session);
  });

  it('maps advertised session parameters from GET /status', async () => {
    mockFetch.mockResolvedValueOnce({
      ok: true,
      json: async () => ({
        status: 'ok',
        version: '0.18.0',
        git_commit: 'abc',
        environment: 'devnet',
        started_at: '2026-10-06T00:00:00Z',
        uptime_seconds: 1,
        execution: { enabled: true },
        sessions: { max_ttl_seconds: 28800 },
      }),
    });

    const status = await client.getStatus();

    expect(status.sessions).toEqual({ maxTtlSeconds: 28800 });
  });
});
