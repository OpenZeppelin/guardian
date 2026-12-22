# @openzeppelin/guardian-client

TypeScript HTTP client for Guardian server.

## Installation

```bash
npm install @openzeppelin/guardian-client
```

## Setup

```typescript
import { GuardianHttpClient } from '@openzeppelin/guardian-client';

const client = new GuardianHttpClient('http://localhost:3000');
```

## Usage

### Get Server Public Key (Unauthenticated)

```typescript
const { commitment, pubkey } = await client.getPubkey('ecdsa');
console.log('GUARDIAN ECDSA commitment:', commitment, 'pubkey:', pubkey);
```

The scheme defaults to `falcon` when omitted, whichever schemes the server
admits for new accounts, so pass the scheme you need. `pubkey` is set only for
`ecdsa`.

### Set Signer for Authenticated Requests

All endpoints except `getPubkey()` require authentication. You must provide a signer that implements the `Signer` interface:

```typescript
import type { Signer, RequestAuthPayload } from '@openzeppelin/guardian-client';

const signer: Signer = {
  commitment: '0x...', // 64 hex chars
  publicKey: '0x...',  // Full public key hex
  // Sign account ID + timestamp + request payload digest
  signRequest: (accountId: string, timestamp: number, requestPayload: RequestAuthPayload) => {
    // requestPayload is canonicalized by the client before this call
    // implement your signing logic here
    return '0x...';
  },
  signCommitment: (commitmentHex: string) => '0x...', // Returns signature hex
};

client.setSigner(signer);
```

Each wallet-signed request also passes the signer a last argument, a
`SignContext` whose `guardianEndpoint` is this client's base URL (`client.endpoint`).
It is not signed; a signer that shows what it signs (a wallet) can name the
Guardian the request goes to, even when one signer serves several clients.

### Sessions

When the Guardian advertises `sessions` on `getStatus()`, a wallet can sign one
session grant and let a delegated signer (a P-256 key) sign the
session-eligible requests. `@openzeppelin/miden-multisig-client` builds and
signs the grant (`startGuardianSession`); this client only routes requests:

```typescript
client.setSession(session); // a SessionRequestSigner
await client.getState(accountId); // signed by the delegated signer

await client.revokeSession(); // session-key-signed logout; back to the wallet
await client.revokeAllSessions(); // wallet-signed: ends every session of the signer
```

The delegated signer signs reads (`getState`, `getCanonicalNonce`, `getStateTail`, `getDelta`,
`getDeltaSince`, `getDeltaHistory`), proposal reads and proposal create/sign
(`getDeltaProposals`, `getDeltaProposal`, `pushDeltaProposal`,
`signDeltaProposal`), execution requests and status reads
(`executeDeltaProposal`, `getDeltaProposalExecution`, `getCurrentExecution`)
and delta pushes (`pushDelta`). Every other route uses the wallet signer,
including `configure`, `abandonCandidate`, account lookup and
`revokeAllSessions`; the server rejects session credentials there with
`wallet_signature_required`, as an older Guardian does for `pushDelta`.

Session requests carry `x-auth-format: session-v2`. A `SessionRequestSigner`
receives the route's `SessionOperation` as the first argument of
`signRequest(operation, accountId, timestamp, payload)` and signs
`sessionRequestEnvelope(SessionTransport.Http, operation, requestWord)` (62
bytes, P-256 over SHA-256), where `requestWord` is the 32-byte
`AuthRequestMessage` word a wallet would sign. `createSession` throws
`UnsupportedAuthVersionError` when the Guardian does not report
`requestAuthVersion: 2`, and requests in the old format are answered with
`unsupported_auth_version`; neither ends the session or falls back to the
wallet.

A session is used only while the wallet that granted it
(`session.signerCommitment`) is the client's signer. It is dropped 30 seconds
before it expires (`expired`), or as soon as Guardian answers
`session_expired`, `session_revoked` or `authentication_failed` to a request
it signed (`expired`, `revoked`, `rejected`); requests then fall back to the
wallet and `session.onEnded(reason)` is called once, so the app can start a
new session. `authorization_failed` (the wallet does not cosign that account)
keeps the session. Logout and revoke-all drop the session only after Guardian
confirms, with the reason `logout`: the app ended it itself.

Revoke-all ends sessions already registered with Guardian. A page that got a
grant signed can still register it for up to about 10 minutes afterwards, and
a revoking device whose clock runs behind can miss sessions started just
before it. When a session key may be compromised, run `revokeAllSessions`
again 10 minutes later.

### Configure an Account

```typescript
await client.configure({
  account_id: '0x...',
  auth: {
    MidenFalconRpo: {
      cosigner_commitments: ['0x...', '0x...'],
    },
  },
  initial_state: { data: '<base64-encoded-account>', account_id: '0x...' },
});
```

An account whose cosigners do not all use one signature scheme (for example
an ECDSA wallet and a locally held Falcon key) declares each cosigner's scheme
and the GUARDIAN's scheme with the `Miden` variant. Keep the single-scheme
variants for every other account: Guardian versions before this variant reject it.

```typescript
const auth: AuthConfig = {
  Miden: {
    cosigners: [
      { commitment: walletCommitment, scheme: 'ecdsa' },
      { commitment: falconCommitment, scheme: 'falcon' },
    ],
    guardian_scheme: 'ecdsa',
  },
};
```

### Get Account State

```typescript
const state = await client.getState(accountId);
console.log('Commitment:', state.commitment);
console.log('State data:', state.state_json.data);
```

### Get Canonical Nonce

Nonce and commitment of the latest canonical state, without the state blob
(`GET /state/nonce`). The full `getState` fetch can be skipped when Guardian's
nonce is below the local account's nonce, or equal to it with the same
commitment. An equal nonce at a different commitment means the local account
has diverged from Guardian, so fetch the state in that case too. The multisig
SDK's `syncState()` runs this pre-check for you.

```typescript
const head = await client.getCanonicalNonce(accountId);
const inSync =
  head.nonce < localNonce ||
  (head.nonce === localNonce && head.commitment === localCommitment);
if (!inSync) {
  const state = await client.getState(accountId);
}
```

### Get the Queue Tail

With `GUARDIAN_MAX_PENDING_CANDIDATES_PER_ACCOUNT` above 1 on the server, a new
delta or proposal must build on the tail of the account's candidate queue
(issue #517), which `getState` does not serve. `getStateTail` returns it, shaped
as `getState` returns a state, with the queued candidates that lead there,
oldest first (`GET /state/tail`). With nothing queued it is the canonical
state and `queue` is empty. The tail is not on chain until the queued
candidates land: check that the chain sits at the canonical state or a queued
`newCommitment` before building on it, and expect to resync if one never
lands. `acceptsSubmissions` is false while the queue would refuse anything
built on the tail with `conflict_pending_delta` (a full queue, which at the
default depth of 1 is any queue; a tail that changes the signers or the
guardian key; a candidate a server before 0.19.0 queued under another label):
wait for the queue to drain instead. Do not import the tail into a
miden-client store, which cannot roll it back if a queued candidate never
lands; see
[Queue tail for cosigners](../../docs/MIDEN_COMPATIBILITY.md#queue-tail-for-cosigners-0190)
for how to check it. Each read replays the queue on the server, so read it
before building and poll `getCanonicalNonce`. A server before 0.19.0 answers
404.

```typescript
const { state, queue, acceptsSubmissions } = await client.getStateTail(accountId);
if (!acceptsSubmissions) {
  // anything built on the tail would be refused: wait for the queue to drain
}
// build the next transaction on `state`, then propose it on that base:
await client.pushDeltaProposal({
  accountId,
  nonce: tailAccountNonce + 1, // the nonce of the account in `state.stateJson`, plus one
  deltaPayload: { txSummary, signatures: [], metadata, baseCommitment: state.commitment },
});
```

`deltaPayload.baseCommitment` names the state a proposal's summary was built
on. When it is present, GUARDIAN 0.19.0 and later record the proposal only if
that state is the queue tail (the canonical state when nothing is queued),
refusing a base another queued candidate claimed with `conflict_pending_delta`
and any other with `commitment_mismatch`; earlier servers store it and ignore
it. Without it, the proposal is judged by its nonce alone.

### Abandon a Stuck Candidate

If an approved transaction died client-side after guardian approval, its
candidate keeps the account locked: new proposals and deltas answer
`409 conflict_pending_delta` while the account's candidate queue (one
candidate by default) is full, when they build on the state that candidate
already claimed, or when their nonce does not exceed the newest queued
candidate's, and any candidate queued behind it can never land. Record an
abandon intent and poll for the resolution:

```typescript
// `proposalId` names the transaction: its summary's commitment (the
// proposal id of a multisig proposal).
const accepted = await client.abandonCandidate(accountId, nonce, proposalId);
console.log(accepted.state); // 'pending'

// The guardian's worker confirms over a short quarantine that the tx did
// not land, then releases the account.
const status = await client.abandonStatus(accountId, nonce, accepted.commitment);
// 'waiting' | 'landed' | 'abandoned' | 'retained' | 'unexpected'
```

Pass the `commitment` the abandon returned: a Guardian execution can archive
the abandoned delta and take its nonce, so the nonce alone does not identify
it. Once that other delta is canonical the status is `'abandoned'`, since the
abandoned transaction can no longer land.

`proposalId` is the transaction summary's commitment, the id the server gave
the proposal when it was pushed (the `commitment` of the
`pushDeltaProposal` response). Naming it needs a Guardian server from the
same release: an older server does not know `proposal_id` and refuses the
signed request as unauthenticated, before recording anything.

`'retained'` means the guardian stopped actively verifying the candidate
and released the account slot, but the on-chain outcome is still
**uncertain**: background reconciliation may promote the delta to
`canonical` until its retention TTL expires. It is "unlocked but
unresolved" — never read it as "the transaction did not land". Sync and
check the chain before replacing the slot, since a resubmission
supersedes the retained delta and forfeits automatic recovery.

| Status | Account locked? | Outcome known? | Client action |
|---|---|---|---|
| `candidate` | Yes | No | Wait, or request abandonment |
| `retained` | No | No | Sync/check chain before replacing |
| `discarded: client_abandoned` | No | Probably not landed; late reconciliation remains possible | Continue cautiously |
| `canonical` | No | Yes — landed | Sync account state |

### Look Up An Account By Key Commitment

When a wallet only holds a signing key, it cannot derive the account ID
directly. The Guardian server exposes `GET /state/lookup` so the wallet
can ask "which account(s) authorize this commitment?" and proceed with
the existing recovery flow.

The signer used here MUST implement `signLookupMessage`. Raw signers sign the
domain-separated `LookupAuthMessage::to_word(timestampMs, keyCommitment)`
digest; EIP-712 signers sign that hash as `GuardianLookup(bytes32 lookupHash)`
and set `requestAuthFormat` to `eip712`. The canonical hash implementation lives in
`@openzeppelin/miden-multisig-client` (which has access to the Miden SDK's
RPO256); this package keeps the digest computation out of its zero-dependency
surface.

```typescript
const result = await client.lookupAccountByKeyCommitment(keyCommitmentHex);

if (result.accounts.length === 0) {
  console.log('No account authorizes this commitment with this operator.');
} else {
  for (const { accountId } of result.accounts) {
    console.log('Recovered account:', accountId);
    // Continue with the existing /state flow:
    const state = await client.getState(accountId);
    // ... register a new key via the existing delta/proposal flow.
  }
}
```

For a higher-level helper that composes lookup + state fetch, see
`recoverByKey` in `@openzeppelin/miden-multisig-client`.

#### Auth shape

The lookup endpoint accepts the same `x-pubkey` / `x-signature` /
`x-timestamp` headers as per-account requests for wire-format consistency,
but identity is derived from the signature itself: Falcon signatures embed
the public key, ECDSA signatures recover it via the recovery byte. The
server then requires the derived key to commit to the queried
`key_commitment`. This means the lookup endpoint works with wallet signers
that only expose a 32-byte commitment as `publicKey` (e.g., the Miden
browser wallet) — the signature is what proves possession.

### Work with Delta Proposals

```typescript
// Get all proposals for an account
const proposals = await client.getDeltaProposals(accountId);

// Get one proposal by commitment
const proposal = await client.getDeltaProposal(accountId, '0x...');

// Push a new proposal
const response = await client.pushDeltaProposal({
  account_id: accountId,
  nonce: 1,
  delta_payload: {
    tx_summary: { data: '<base64-tx-summary>' },
    signatures: [],
  },
});

// Sign a proposal
const delta = await client.signDeltaProposal({
  account_id: accountId,
  commitment: response.commitment,
  signature: { scheme: 'falcon', signature: '0x...' },
});

// Execute a proposal
const result = await client.pushDelta({
  account_id: accountId,
  nonce: 1,
  prev_commitment: '0x...',
  delta_payload: { data: '<base64-tx-summary>' },
  status: { status: 'pending', timestamp: '...', proposer_id: '0x...', cosigner_sigs: [] },
});
```

`nonce` is the account nonce the transaction leaves the account at: the
current account nonce plus one (`1` above, for an account at nonce 0). A
proposal carries the nonce its delta will be pushed with. Guardian 0.19.0
and later refuse any other label with `invalid_delta`.

### Execute a Proposal Through Guardian

A proposal pushed with a `transactionRequest` (a Guardian-executable proposal) can be proved,
submitted and committed by Guardian once it has enough signatures. Fetched proposals keep the
stored request in `deltaPayload.transactionRequest`.

```typescript
import { isTerminalExecutionState } from '@openzeppelin/guardian-client';

let execution = await client.executeDeltaProposal(accountId, proposalId);
while (!isTerminalExecutionState(execution.state)) {
  await new Promise((resolve) => setTimeout(resolve, 2000));
  execution = await client.getDeltaProposalExecution(accountId, proposalId);
}

// The account's in-flight execution, or null
const current = await client.getCurrentExecution(accountId);
```

`execution.attempt` numbers the attempt an execution describes, from 1 per proposal: a request
after a failed attempt starts the next one, and a repeat joins the running one. It is `null` from a
Guardian that does not report attempts. Compare it with the attempt a request was answered with
before acting on a `failed` execution, which may be an earlier attempt's.

Guardian refuses a guardian switch with `proposal_executes_locally` (`meta.reason`
`switch_guardian`): the client that executes a switch registers the account at the new Guardian.

A refusal throws a `GuardianHttpError` whose `rawCode` is the wire code (for example
`GUARDIAN_EXECUTION_CONFLICT`, with `meta.blockingProposalId`). `getStatus()` reports in
`execution` whether the server offers Guardian execution at all; a Guardian that predates
Guardian execution sends none, and `execution` is then absent: it does not offer it. The multisig SDK adds a
`waitForGuardianExecution` helper with backoff, retries and a deadline; see
[`docs/MULTISIG_SDK.md`](../../docs/MULTISIG_SDK.md#guardian-execution).

### Get Deltas

```typescript
// Get specific delta by nonce
const delta = await client.getDelta(accountId, 5);

// Get merged delta since a nonce
const merged = await client.getDeltaSince(accountId, 3);
```

### Delta History

Paginated canonical delta history with server-decoded note summaries
(authenticated with the same signed headers as the other per-account reads).
Only canonical (confirmed) deltas appear, newest-first by nonce; only
transactions pushed through Guardian are visible to it. Served even while
the account is paused.

```typescript
let cursor: string | undefined;
do {
  const page = await client.getDeltaHistory(accountId, { limit: 50, cursor });
  for (const entry of page.entries) {
    // entry.status is 'canonical'; notes carry tag, noteType, assets,
    // sender/recipient where the note script exposes them.
    console.log(entry.nonce, entry.timestamp, entry.outputNotes);
  }
  cursor = page.nextCursor; // undefined when the feed is exhausted
} while (cursor !== undefined);
```

`limit` accepts 1–500 (default 50); invalid limits and tampered or
cross-account cursors are rejected with `invalid_limit` / `invalid_cursor`.

## Error Handling

The client throws `GuardianHttpError` for non-2xx responses:

```typescript
import { GuardianHttpError } from '@openzeppelin/guardian-client';

try {
  await client.getState(accountId);
} catch (error) {
  if (error instanceof GuardianHttpError) {
    console.error(`HTTP ${error.status}: ${error.statusText}`);
    console.error('Body:', error.body);
  }
}
```

Branch on `error.code`, the server's stable machine-readable code, never on
the message text. `error.meta` carries structured side-data for some codes.
For example, a Guardian configured with `GUARDIAN_ALLOWED_ACCOUNT_SCHEMES`
rejects a new account whose signature scheme it does not accept:

```typescript
try {
  await client.configure(request);
} catch (error) {
  if (error instanceof GuardianHttpError && error.code === 'signature_scheme_not_allowed') {
    // HTTP 403, not retryable. Create the account with an accepted scheme.
    console.error(
      `scheme ${error.meta?.scheme} rejected; this Guardian accepts ${error.meta?.allowedSchemes?.join(', ')}`
    );
  }
}
```

### Policy module refusals

A request a policy module refuses is a `GuardianHttpError` whose
`moduleRefusal()` returns `{ kind: 'denied', module, reasonCode, layer,
clientMessage }` (final; a generic denial has only `reasonCode:
'policy_denied'`) or `{ kind: 'unavailable', module }` (retryable; `module` is
`null` for an instance with generic denials), and `null`
for any other error. `getPolicies(accountId)` lists the rules the Guardian
discloses, and `checkDeltaProposal(request)` runs the policy modules on a
proposal without storing it. A Guardian execution a module refuses ends
`failed` with `error.code` `GUARDIAN_EXECUTION_MODULE_DENIED`, whose parsed `error`
carries `module`, `reasonCode`, `layer` and `clientMessage` as fields (the server
sends them in `meta`, as for a denial), or `GUARDIAN_EXECUTION_MODULE_UNAVAILABLE`
(`error.module`, `null` for an instance with generic denials), and its proposal is
kept.

### Rate limits and retries

The server rate-limits both its HTTP and gRPC surfaces. The sustained
per-minute limit is keyed per IP alone, so HTTP and gRPC calls from one
client draw on the same allowance; the burst limit is keyed per IP and
endpoint. An over-budget request fails with HTTP 429, code
`rate_limit_exceeded`, and a backoff hint. `GuardianHttpError` classifies
it: `isRetryable()` reads the error envelope (falling back to the status
class), and `retryAfterSecs()` returns the server's hint, preferring the
`Retry-After` header over the envelope value.

Rate-limit rejections happen before the server touches any state, so
retrying them is always safe. The client does not retry rate limits
automatically (automatic backoff is tracked in
[#360](https://github.com/OpenZeppelin/guardian/issues/360)); a bounded
loop over the exposed hint is a few lines:

```typescript
async function getStateWithRetry(accountId: string, maxAttempts = 3) {
  for (let attempt = 0; ; attempt++) {
    try {
      return await client.getState(accountId);
    } catch (error) {
      if (
        !(error instanceof GuardianHttpError) ||
        !error.isRetryable() ||
        attempt >= maxAttempts
      ) {
        throw error;
      }
      await new Promise((r) => setTimeout(r, (error.retryAfterSecs() ?? 1) * 1000));
    }
  }
}
```

### Replay-protection retries

Signed requests carry a strictly increasing per-instance timestamp
(`max(Date.now(), previous + 1)`). When a correctly signed request still
loses the server's per-signer replay check (stable code
`authentication_replay`, typically two in-flight requests landing out of
order), the client retries automatically, up to 2 times with a 50ms
backoff, minting a fresh timestamp and signature over the identical
payload each attempt. Terminal authentication failures
(`authentication_failed`: clock outside the skew window, invalid or
unauthorized signature) are never retried; branch on `error.code`, never
on message text.

The client retries only `authentication_replay`; it never retries
`authentication_failed`. During a mixed server/client rollout, a replay CAS
reported under the older authentication code—or received by a client without
replay-specific retry handling—can therefore surface as a terminal 401 until
both sides use the same error contract.

The upgraded server also returns the standard `{ code, message, meta }` error
envelope for failed HTTP `/configure` requests instead of a
`ConfigureResponse` with `success: false`. Direct HTTP integrations that inspect
the old error body must migrate with the server rollout.

## Testing

```bash
npm test           # Run tests once
npm run test:watch # Run tests in watch mode
```
