# Troubleshooting

Common Guardian failures and how to resolve them. Organised by symptom
first, then by error code.

For concepts (lifecycle, trust model, recovery flows) see
[`docs/CONCEPTS.md`](./CONCEPTS.md).
For local-dev setup see [`docs/LOCAL_DEV.md`](./LOCAL_DEV.md).

## By symptom

### Client and node disagree about the network version

A Guardian server or SDK rejects a node from a different Miden line (for
example a 0.17 build against a 0.16 node, or the reverse) at the RPC
boundary: the Miden client sends the genesis commitment with every request,
so a version mismatch surfaces as a gRPC rejection when connecting or
syncing, not as silent corruption. Point the client at a node running the
line this build pins. Node 0.18 is the exception: it serves 0.17, 0.18 and
0.19 clients, so the Guardian 0.19.0 and 0.20.0 server and Rust SDK (Miden
0.18), their TypeScript SDK (web SDK 0.17.8) and the Guardian 0.21.0 and later server
and SDKs (Miden 0.19) all point at a node on 0.18. The
[compatibility matrix](./MIDEN_COMPATIBILITY.md#support-matrix) lists that
line and the public networks running it; a local `miden-node` from that
line is the fallback when none does.

### "does not contain a canonical TX_FEE output note" on submission

The node rejected a transaction that pays no transaction fee. The current
guarded-multisig auth procedure always creates the fee note, so this means the
account was deployed by a build pinned to an earlier Miden 0.17 release
candidate, whose auth procedure never paid the fee. Funding that account does
not help, because its code cannot change: recreate it with the current build
(see [`MIDEN_COMPATIBILITY.md`](./MIDEN_COMPATIBILITY.md#guardian-018x-and-019x-on-miden-017)).

The execute path requests the GUARDIAN acknowledgement before it submits, so a
rejected submission leaves the delta pending on GUARDIAN as a candidate. The
next transaction for the account builds on the state that candidate already
claimed, so its acknowledgement is refused with `conflict_pending_delta`. A new
proposal is refused the same way up front: at the default queue depth of one
because the queue is full, and on a deeper queue
(`GUARDIAN_MAX_PENDING_CANDIDATES_PER_ACCOUNT` above 1) because its nonce does
not exceed the stuck candidate's, which a proposal built on the canonical state
(the one `/state` serves, labelled with the account's next nonce as both SDKs
do) never does; a TypeScript SDK proposal from 0.18.0 or earlier carries
a timestamp label and is refused with `invalid_delta` at any depth (see
[`CONFIGURATION.md`](./CONFIGURATION.md)). Release the candidate
before proposing again, with `abandon_candidate(nonce, proposal_id)` /
`abandonCandidate(nonce, proposalId)` (see [`MULTISIG_SDK.md`](./MULTISIG_SDK.md)), or wait
for the submission grace period to expire.

### "the amount of the asset in the vault is less than the amount to remove" when proposing or executing

The full message is `failed to remove the fungible asset from the vault since
the amount of the asset in the vault is less than the amount to remove`. On
Miden 0.17 the guarded-multisig auth procedure pays the transaction fee from
the account's own vault, so the account needs a balance in the chain's native
fee asset for every transaction, including the first one that deploys it. The
fee is paid before any signature is checked, so the failure already appears
when the proposal is created (the unsigned run that produces the transaction
summary), before anything is signed or submitted.

Fund the account with the fee asset, then retry. On devnet, which has no
faucet front end, call the node's `RegisterAccount` RPC for the undeployed
account (`scripts/devnet-register-account.sh <account-id>`), sync until the
note arrives, and consume it; see
[`MIDEN_COMPATIBILITY.md`](./MIDEN_COMPATIBILITY.md#open-upstream-items).

### "account data wasn't found" or "incomplete storage map" in a browser

A browser `MidenClient` created with the default `useWorker: true` executes and
applies transactions in a Web Worker that never sees the account state the
multisig SDK writes with `accounts.insert` when it loads or syncs an account
from GUARDIAN. The device's local copy of the account then breaks in one of two
ways:

- The device's first transaction after `MultisigClient.load` is submitted,
  then fails to apply with `failed to apply transaction result: storage error:
  account data wasn't found for account id 0x…`, whether it runs through
  `executeProposal` or through your own submit path.
- After a `syncState()` that imported another cosigner's change, the device's
  next transaction applies without an error, but every later read of the
  account fails with `failed to get account: storage error: database-related
  non-query error: incomplete storage map for slot
  miden::standards::auth::multisig::executed_transactions (expected root 0x…,
  got 0x…)`. Once the page reloads, no client can open that store any more:
  creating one fails with `Failed to initialize IdxdbStore`.

Either way the transaction reached the chain and GUARDIAN canonicalizes it, so
do not propose it again. Recover by creating the device's client with
`useWorker: false` and calling `MultisigClient.load` again:

- After the first error the store is intact, so reopen the same store.
- After the second, open a new store (a new `storeName`). Nothing in the old
  store can be read back through the SDK, including keys kept only in its
  keystore: `exportStore` fails on it with the same `incomplete storage map`
  error.

The upstream bug and its status are in
[`MIDEN_COMPATIBILITY.md`](./MIDEN_COMPATIBILITY.md#open-upstream-items).

### State created on Miden 0.16 fails to load after the 0.17 upgrade

The same shape as the 0.15 to 0.16 case below. A Rust SQLite store or a
browser IndexedDB store created under 0.16 does not open under 0.17, stored
accounts fail to deserialize with a version error, and the first 0.17 server
startup runs the irreversible Miden reset. Recreate client stores rather than
clearing them, and recreate accounts. Operator steps are in
[`PRODUCTION.md`](./PRODUCTION.md#upgrading-to-miden-017); what changed is in
[`MIDEN_COMPATIBILITY.md`](./MIDEN_COMPATIBILITY.md).

### State created on Miden 0.15 fails to load after the 0.16 upgrade

Deserialization errors such as `Unsupported version. Got '[0, 0, 3]'`, a
local client store that errors on open, or a demo that panics on stale
`~/.guardian` metadata all mean the same thing: state serialized under
Miden 0.15 is not readable under 0.16, and the 0.16 devnet is a fresh
chain, so 0.15-era accounts and notes no longer exist on-chain. There is
no migration: delete local miden-client stores (`store.sqlite3`),
`~/.guardian` metadata, and browser IndexedDB state, then recreate
accounts. The Guardian server does not keep 0.15 account records either: the
first 0.16 startup runs an irreversible reset that deletes Miden account
metadata, states, deltas, and proposals (EVM rows are preserved). So after the
upgrade any remaining failure of this kind is a *client-side* leftover, not
server state. Operator steps are in
[`PRODUCTION.md`](./PRODUCTION.md#upgrading-to-miden-016); what changed between
Miden lines is in
[`MIDEN_COMPATIBILITY.md`](./MIDEN_COMPATIBILITY.md).

### Server fails to start

Most startup failures are environment misconfiguration. Check in order:

1. **`GUARDIAN_NETWORK_TYPE` unset, non-Unicode, or unrecognized.** The server exits
   before binding any port with
   `Failed to configure server: Failed to resolve network type: GUARDIAN_NETWORK_TYPE is not set; accepted values: ...`
   (or `contains non-Unicode data` / `has unrecognized value "..."` for
   malformed values and typos like `tesnet`). There is no fallback network.
   Replace the variable with `MidenLocal`, `MidenDevnet`, `MidenTestnet`,
   `MidenCedar`, or `MidenMainnet` (short forms
   `local`/`devnet`/`testnet`/`cedar`/`mainnet` work,
   case-insensitive).
2. **Miden node unreachable or Miden RPC settings invalid.** The initial
   node connection retries transient failures for ≈35 seconds (5 attempts
   with backoff) before failing startup with
   `Failed to create network client: failed to connect to the Miden RPC endpoint` —
   a brief node blip at boot no longer kills the server, but a genuinely
   down or wrong endpoint still does, as do TLS/certificate
   misconfigurations, which fail immediately without retrying. An invalid
   `GUARDIAN_MIDEN_RPC_ENDPOINT` (not an origin-only `http(s)` URL in the
   form `scheme://host[:port]`) also fails immediately. Embedded credentials,
   paths, queries, and fragments are rejected because tonic does not send them
   as authentication. Note that
   `GUARDIAN_MIDEN_RPC_MAX_ATTEMPTS` never affects canonicalization: those
   reads make one attempt per pass and transient failures are recovered by
   the next scheduled pass. See [CONFIGURATION.md](./CONFIGURATION.md).
3. **`DATABASE_URL` missing under `--features postgres`.** The builder
   panics with `"DATABASE_URL environment variable is required"`. Either
   set it or rebuild without the `postgres` feature.
4. **Filesystem paths not writable.** Filesystem builds use
   `GUARDIAN_STORAGE_PATH`, `GUARDIAN_METADATA_PATH`, and
   `GUARDIAN_KEYSTORE_PATH` when set, defaulting to
   `/var/guardian/storage`, `/var/guardian/metadata`, and
   `/var/guardian/keystore` respectively. Startup fails if the process
   cannot create or write to those paths — common on dev machines where
   `/var/guardian` doesn't exist or isn't owned by the running user.
   Either set the env vars to a writable location or `mkdir -p`
   `/var/guardian/{storage,metadata,keystore}` with the right
   permissions.
5. **Postgres migrations fail.** The Postgres path runs migrations at
   startup. If the DB user lacks `CREATE` permissions, startup fails.
   Grant `CREATE` on the schema or run migrations as a privileged user.
   For a migration that times out, crash-loops the task, or breaks
   authentication mid-deploy, see [Postgres migrations block startup or fail
   mid-deploy](#postgres-migrations-block-startup-or-fail-mid-deploy).
6. **ACK secrets missing in prod.**
   `scripts/aws-deploy.sh deploy` refuses to apply if either ACK secret
   is missing. Run `DEPLOY_STAGE=prod ./scripts/aws-deploy.sh bootstrap-ack-keys`
   first (see [Secrets runbook](./runbooks/secrets.md#bootstrap-first-prod-deploy)).
7. **Operator allowlist source not set.** If you intend to use the
   dashboard, set `GUARDIAN_OPERATOR_PUBLIC_KEYS_SECRET_ID` (prod) or
   `GUARDIAN_OPERATOR_PUBLIC_KEYS_FILE` (local). Without either, the
   dashboard is unreachable.
8. **Database TLS misconfigured.** With a verifying `sslmode`, startup fails
   closed before migrations run. Map the error:
   - error naming `sslmode` (`allow`/`prefer` or an unknown value) → choose an
     explicit mode: `disable`, `require`, `verify-ca`, or `verify-full`.
   - error naming `sslrootcert` (missing/unreadable/empty file, or `system`) →
     mount a readable PEM CA bundle and point `sslrootcert=<path>` at it
     (`sslrootcert=system` is unsupported).
   - connection refused with a certificate-verification error → wrong CA for the
     server, an expired certificate, or (under `verify-full`) a hostname that
     doesn't match the certificate's SAN. For AWS RDS Proxy, ensure the bundle
     includes the Amazon Trust Services roots, not only the RDS CA roots.
   - works under `verify-ca` but fails under `verify-full` → hostname/SAN
     mismatch with the endpoint. See [Database TLS](./CONFIGURATION.md#database-tls).
9. **Replay-protection state file missing or inconsistent (filesystem builds).** Startup
   fails with `Replay-protection state file ... is missing` when
   `.metadata/auth_state.json` has been deleted from a store whose
   `accounts.json` was already migrated off legacy timestamps. Starting
   anyway would reset replay protection and re-accept previously seen
   request timestamps, so the server refuses instead. Restore
   `auth_state.json` from backup together with the rest of the metadata
   directory, including `.metadata/auth_state_legacy_floor_v1` when it
   exists. If a restore predates that marker, startup re-runs floor
   repair and synthesizes an account-level floor from the highest stored
   signer timestamp for every account, including ones created after the
   per-signer migration. A newly added signer whose first request
   timestamp is at or below that floor is rejected once; the next
   strictly later timestamp succeeds. If no backup exists, recreating
   `auth_state.json` with the literal content `{}` lets the server start.
   That is an explicit operator decision to accept a replay window as
   wide as the timestamp skew allowance. If startup instead reports
   replay state with no matching account metadata, restore
   `accounts.json` and `auth_state.json` from the same backup; Guardian
   will not rewrite or discard the unmatched floors.

### Postgres migrations block startup or fail mid-deploy

Migrations run at server startup, before the connection pools are built.
Each migration runs in a single transaction, so a failure never leaves a
half-applied schema: the task exits, the orchestrator restarts it, and it
retries from the same point.

**Check which migrations are applied.** Compare the database against the
migration directory (`crates/server/migrations/`, whose directory-name
timestamps are the versions):

```sql
SELECT version FROM __diesel_schema_migrations ORDER BY version DESC LIMIT 5;
```

**`Timed out after 60s waiting for the migration advisory lock`.** Only one
replica migrates at a time, serialised by a Postgres advisory lock. This
message means another replica held it for the whole wait, or a session died
mid-migration without releasing it. Find the holder:

```sql
SELECT a.pid, a.state, now() - a.xact_start AS age, left(a.query, 120) AS query
  FROM pg_locks l
  JOIN pg_stat_activity a USING (pid)
 WHERE l.locktype = 'advisory';
```

The lock is released when its session ends, so a restart of the stuck replica
clears it. Do not unlock it manually while another replica is still migrating.

**`Failed to run migrations: ... canceling statement due to lock timeout`.**
Migrations that rewrite a hot table take an explicit table lock with a 5s
`lock_timeout`, so they fail fast rather than queueing every later writer
behind them. A concurrent long-running transaction on the locked table is the
usual cause:

```sql
SELECT pid, now() - xact_start AS age, state, left(query, 120) AS query
  FROM pg_stat_activity
 WHERE xact_start IS NOT NULL
   AND now() - xact_start > interval '5 seconds'
 ORDER BY age DESC;
```

A restart normally succeeds. Repeated failures mean a persistent long
transaction, not a broken migration.

**Authenticated requests fail on some replicas during a deploy.** A migration
that changes a table the *previous* binary writes is not backward compatible,
and the deployment keeps old tasks serving until the new one is healthy
(`deployment_minimum_healthy_percent = 100`). Between the migration committing
and the old tasks draining, requests routed to an old task fail. This is
deliberate: failing closed beats writing state the new schema cannot represent.
It is expected for `2026-07-31-000001_account_auth_state` and
`2026-08-13-000001_auth_state_per_signer`. To eliminate the window rather than
ride it out, stop the old tasks before the new one migrates, which trades the
partial errors for brief full downtime.

### Guardian public key changes unexpectedly

**Treat this as a security event** until you can confirm intentional
rotation:

1. Stop trusting deltas signed under the new key.
2. Check the deployment audit trail: who ran
   `aws secretsmanager update-secret` on the ACK secret ARNs? CloudTrail
   `GetSecretValue` events identify the principals.
3. Check task restart timing: ACK keys are read once at startup, so a
   pubkey change implies either a rotation event or a task that came up
   in a different environment (e.g. `GUARDIAN_ENV` unset → ephemeral
   filesystem keys).
4. If unrotated, follow the
   [compromise response runbook](./runbooks/secrets.md#compromise-response).

Common benign causes:
- Local dev with `GUARDIAN_KEYSTORE_PATH` pointing at a tmpfs that was
  wiped between restarts.
- Running with `GUARDIAN_ENV` unset and no `AWS_REGION` — the server
  falls back to filesystem keystore and auto-generates a fresh key.

### Signed requests are rejected at the auth layer

This section covers the auth-middleware verdicts, `401` with
`code: authentication_failed` or `code: authentication_replay`. If your
request was *authenticated* but still rejected (e.g.
`403 authorization_failed`, `403 signer_not_authorized`, `403 wallet_signature_required`,
`400 commitment_mismatch`, `409 conflict_pending_*`), jump straight to
the [error code reference](#error-code-reference): the signature was
fine, the service layer rejected the operation.

The two 401 codes mean different things (issue #367 split them):

- **`authentication_replay`** (`meta.retryable: true`). The request was
  correctly signed, but its `x-timestamp` was not strictly greater than
  the last timestamp Guardian accepted *from the same signer* on that
  account. This is the replay-protection CAS, not a credential problem:
  it happens when two in-flight requests from one client land out of
  order, or when the same key is used from two processes at once. Both
  SDK clients retry it automatically (bounded, fresh timestamp and
  signature per attempt); a user-visible `authentication_replay` means
  the condition persisted through the retry budget; look for a second
  process (background poller, second tab, another host) signing with
  the same key. Replay state is scoped per `(account, signer)`, so
  other cosigners of a multisig never cause this for you. A
  `/configure` of a registered account uses its signed request up before
  the chain check and the policy modules run, so after a module refusal
  or `rpc_unavailable` resending the same signed request gets
  `authentication_replay`: sign it again.
  Session reads are not ordered: a session read gets
  `authentication_replay` only when the exact same signed request is sent
  twice, or a copy arrives after the read records covering its timestamp
  were purged. A read outside its 60 s window gets
  `timestamp_out_of_window` instead. Session writes keep the ordered check
  above.
- **Session reads fail with `storage_error` (500) while writes work.** Each
  session read is recorded in a time bucket the session sweep
  creates an hour ahead; a read whose bucket does not exist is refused rather
  than admitted unrecorded. Check the
  `<stack>-session-read-maintenance-stale` alarm and the server log for
  `Session read record maintenance failed` (target `session.sweep`): usually
  the database refused the partition DDL (permissions, lock timeout) or the
  sweep is not running. Restoring maintenance recovers reads within a minute.
- **`timestamp_out_of_window`** (`meta.retryable: false`). Clock skew:
  timestamps must be within ±5 minutes of server time, or ±60 s for
  session-signed reads
  ([`metadata/auth/credentials.rs`](../crates/server/src/metadata/auth/credentials.rs)).
  Sync the client clock (NTP) or check for container time drift. The SDKs
  keep their session on this code; it succeeds once the clock is right.
- **`authentication_failed`** (`meta.retryable: false`, terminal) for
  two reasons:
  1. **Invalid or unauthorized signature.** The signer's public-key
     commitment is not in the account's authorized set, or the signature
     does not verify.
  2. **Modified payload after signing.** The signature covers the
     request body hash. Mutating the body (proxy reformatting, JSON
     re-serialise) invalidates the signature. Sign-then-send; do not
     transform between.

Headers required on every authenticated request: `x-pubkey`,
`x-signature`, `x-timestamp`. If any are missing the response is also
`authentication_failed`. Never retry `authentication_failed`; it will
not succeed until the underlying cause (clock, key, payload) changes.

**Mixed server/client rollout:** SDK clients retry only
`authentication_replay`; they never retry `authentication_failed`. A replay CAS
reported under the older authentication code, or received by a client without
replay-specific retry handling, can therefore surface as a terminal 401 until
both sides use the same error contract.

The same server upgrade changes HTTP `/configure` failures from a
`ConfigureResponse` carrying `success: false` to the standard
`{ code, message, meta }` error envelope. Update direct HTTP integrations that
inspect the old body shape before rolling out the server; gRPC continues to use
the shared protobuf response.

### Pending proposals never resolve

A proposal stays `pending` until enough cosigners sign and someone
promotes it via `PushDelta`. If it sits too long:

- **Threshold not met.** Count signatures: the proposal needs `n` of `m`
  per the account configuration. Use `GetDeltaProposal` to see who has
  signed.
- **Pending limit reached.** `POST /delta/proposal` returns `409` with
  `code: pending_proposals_limit` once an account has
  `GUARDIAN_MAX_PENDING_PROPOSALS_PER_ACCOUNT` (default `20`) pending.
  Resolve or cancel some.
- **Canonicalization backlog.** Promoting a proposal to canonical depends
  on the candidate's matching Miden update being observed. Check the
  canonicalization worker logs and Miden RPC health.
- **Storage backend write failures.** A failing metadata backend will
  return `storage_error` on signing attempts. Check disk space (filesystem)
  or DB connectivity (Postgres).

### Candidates are being retained or discarded

Delta moves `candidate` → `retained` (default) or `candidate` →
`discarded` (retention disabled, or a client abandon). The cause is one
of:

1. The corresponding Miden proof was never submitted.
2. The proof was submitted but the on-chain commitment differs from the
   one Guardian acknowledged — usually because another device advanced
   the account state in parallel.
3. RPC endpoint targets the wrong network — Guardian polled the wrong
   ledger and never saw the update.
4. The canonicalization grace period (default 10 minutes) elapsed before
   the proof landed.

A `retained` delta is not final: the dedicated reconcile pass keeps
probing the chain (backing off as the row ages) and promotes it
automatically if the transaction ever shows up, for up to
`retained_ttl_seconds` (default 24 h). The `status_reason` on the
dashboard feed says which verdict parked it (`retry_exhausted` /
`diverged` / `orphaned`); a `diverged` row that later reconciles means
the divergence verdict was spurious (e.g. a lagging RPC node). An
`orphaned` row (issue #17) was queued behind a candidate that was
parked, discarded, or abandoned: it could never verify from the stored
state on its own, and is recovered by the reconcile pass together with
its predecessor if the chain turns out to have landed.

Recovery for the client: check the delta's status first — if it flipped
to `canonical`, the transaction landed and there is nothing to redo.
Otherwise `GET /delta/since` → replay canonical chain → rebuild the
transaction → resubmit. The resubmission supersedes the retained row,
which moves to the `superseded_deltas` archive: if the original
transaction lands after all, the reconcile pass still promotes it from
there (within the retention TTL), and the resubmission's candidate is
parked as diverged.

An error log `Failed to replay the candidate queue onto the canonical
state` (or `Candidate queue replay does not reproduce the stored tail
commitment`) names an account whose queued payloads no longer apply the
way they did when they were admitted. Only an upgrade that changed delta
application while candidates were queued does that, and only with
queueing enabled: at the default depth of `1` no admission replays a
queue. Until the worker drains the queue, every delta and proposal for
that account gets `409 conflict_pending_delta`. If the worker also logs
`Failed to canonicalize delta` for the account's oldest candidate on
every pass, that candidate no longer applies to the stored state either,
and the worker cannot resolve it on its own, at any depth.

Operator checks:
- Canonicalization worker is running (look for `jobs::canonicalization`
  log lines).
- Miden RPC endpoint reachable (`rpc_unavailable` in logs indicates it
  isn't).
- No `network_error` storms.
- `guardian_canonicalization_candidates_total{outcome=...}` breaks down
  what the worker decided per candidate (`retained` is the default
  give-up after the retry budget, `discarded` the same give-up when
  retention is disabled; `diverged` (the chain moved past the
  candidate's base) and `orphaned` (a queued successor whose predecessor
  left the queue without promoting) count the candidate whether it was
  kept as `retained` or, with retention disabled, deleted — the
  `event=candidate_retained` log tells the two apart; `stale_base` means a
  promotion was rolled back
  because the stored state moved mid-pass and will retry next tick;
  `reconciled` / `reconcile_deferred` / `reconcile_expired` are the
  reconcile pass resolving retained rows).
- `guardian_canonicalization_candidate_age_seconds` growing without
  bound means candidates are not converging — check Miden RPC health
  and the discard outcomes above.
- `guardian_canonicalization_fast_runs_total{outcome=...}` and
  `guardian_canonicalization_fast_run_duration_seconds` expose failures and
  latency of the promotion-only pass without changing the full-pass gauges,
  age histogram, or fetched-row counter.
- `guardian_canonicalization_reconcile_runs_total{outcome=...}` and
  `guardian_canonicalization_reconcile_run_duration_seconds` do the same
  for the recoverable-delta reconcile pass.
- `RUST_LOG=server::jobs::canonicalization=debug` emits one
  `Fast-promotion pass completed` summary per fast tick, including empty passes,
  with page, candidate, account-batch, deadline, and cursor-progress fields.
- Retention and reconciliation emit stable `event` / `reason` fields for
  log-based triage (with `account_id`, `nonce`, and `age_seconds` /
  `retention_reason` / `expires_at` where applicable):
  - `event=candidate_retained reason=retry_exhausted|diverged|orphaned`,
    with `account_released`: `true` when this was the account's last
    queued candidate, so the account takes new submissions again; `false`
    while candidates remain queued behind it (the same full pass parks
    them as orphans, and the last one reports the release) or when
    reading the queue or clearing the account's pending flag failed,
    which a later pass heals.
    `Client-abandoned candidate discarded` carries the same field.
  - `event=reconcile_deferred reason=chain_at_stored_base|chain_probe_unavailable|end_state_not_on_chain|base_no_longer_applies|recomputed_commitment_mismatch|no_matching_recoverable_delta`
  - `event=reconcile_skipped reason=obsolete_base`
  - `event=reconcile_promoted`
  - `event=reconcile_expired`
  - `event=reconcile_superseded`
  The `chain_at_stored_base` / `chain_probe_unavailable` deferrals are
  logged (debug/info) but deliberately not counted in
  `guardian_canonicalization_candidates_total` — a healthy steady state
  probes every due account and finds the chain unmoved, and counting
  that would dwarf every other outcome.
- The release sweep (issue #434, its own task with the `release_sweep`
  lease) emits its own stable events, with `account_id` and, where
  applicable, `stored_commitment` / `on_chain` /
  `new_guardian_commitment` / `candidate` / `proposal_id`:
  - `Release sweep rotation started` (with `fleet_size`, `spacing_ms`,
    `rotation_seconds`) and `Release sweep rotation completed` (with
    `accounts`, `unchecked_accounts`, `duration_seconds`)
  - `event=release_sweep_skipped reason=pending_candidate`
  - `event=release_sweep_deferred reason=chain_at_stored_base|not_on_chain|chain_probe_unavailable|history_read_unavailable|binding_read_unavailable|storage_opaque|chain_behind_stored|no_guardian_binding|guardian_still_bound|stored_base_moved|pending_candidate|read_behind_observation|history_behind_observation`
  - `event=release_sweep_confirming` (with `observations` / `confirmations` / `block_num`)
  - `event=release_sweep_own_key_mismatch` (warn, with `guardian_commitment` / `own_guardian_commitment`)
  - `event=release_sweep_unwritten_push_release` (with `delta_nonce`)
  - `event=release_sweep_released` (with `detected_by=proposal_match|recoverable_delta|chain_sweep|delta`, `source=rotation|block_watch` and, for block watch, `observed_block_num`)
  - `event=release_sweep_proposal_finalized`
  `storage_opaque` at info level is the one to watch: the chain state of
  a **private** account differs from the stored one (usually it moved
  past it; in optimistic mode it can also still be behind it), no
  pending proposal or unpromoted delta on this server reached the chain
  (neither at the head nor in the account's transaction history), and
  the guardian key cannot be read from chain. If that account is known to have switched
  guardians (an offline switch with no proposal here), it will not
  release by itself. `own_key_mismatch` (warn) means the account is
  bound to a guardian key this server does not hold and nothing on chain
  moved it there: this server's ack key changed since the account was
  onboarded. See the watch list below. `chain_behind_stored` means a
  node served a state older than the one this server stores (the stored
  state has not landed yet, or the node lags): ignored, never evidence.
  `guardian_still_bound` means the chain moved but the account is still
  bound here — the stored state lags the chain (see the `retained`
  section above). `history_read_unavailable` means the transaction
  history could not be searched: the visit falls back to the storage
  read, and a private account is retried on its next visit.
  On a block watch visit, `read_behind_observation` and
  `history_behind_observation` mean the node answered from before the
  observed block (it lags the block feed): the observation is retried,
  never settled on the stale read; `pending_candidate` (debug) means the
  observation waits while this server's own candidate is in flight.
  `not_on_chain` (debug) means the account has no state on chain yet.
  `stored_base_moved` means the stored state was replaced (a
  `/configure`, or a promoted delta) before the release was written,
  which voids the evidence; the next visit re-evaluates from the new
  base. `release_sweep_unwritten_push_release` means a promoted
  `switch_guardian` delta's own release write had failed; the sweep
  writes it with the same `detected_by=delta` audit row.
- Block watch (issue #585, run by the `release_sweep` lease holder) emits
  stable `event=block_watch_*` events:
  - `block_watch_attached` (info, with `transport`, `from_block`,
    `chain_tip`): a block source opened.
  - `block_watch_transport` (with `from`, `to`, `reason`, `code`,
    `retry_in_seconds`): the feed switched between the stream and
    polling. `reason=status_resource_exhausted` means the node cut the
    stream for lag or had no subscription slot (it then refuses this
    address for 10 minutes); `status_unimplemented` /
    `status_permission_denied` mean the node does not serve the stream
    to this caller; `stream_retry_due` is the scheduled retry.
  - `block_watch_reconnect` (warn, with `reason`, `code`, `backoff_ms`,
    `from_block`): a source ended and is reopened from the cursor.
    `reason=timeout` means the node took the subscription and did not
    answer it within `GUARDIAN_MIDEN_RPC_TIMEOUT_MS`.
  - `block_watch_stall` (warn, with `last_block`, `chain_tip`,
    `idle_seconds`): no block within `GUARDIAN_BLOCK_WATCH_STALL_SECONDS`
    while the chain moved on.
  - `block_watch_chain_reset` (warn, with `cursor`, `tip`,
    `reason=genesis_changed|genesis_unknown|node_behind_too_long|cursor_ahead_of_tip`,
    or `known_genesis` / `reported_genesis`): the node's chain is not the
    one the cursor counted (another genesis; no genesis reported, twice,
    where the cursor recorded one; the same genesis but the node far
    behind for over an hour, as a chain rebuilt from the same genesis
    would be; or, when the cursor recorded no genesis, a cursor the node
    refuses to stream from): the cursor moves to the new tip and one
    rotation is requested. `block_watch_node_behind` (warn, with
    `cursor`, `tip`, `behind_seconds`): same genesis, the node far behind
    the cursor (a lagging replica): block watch waits for it, up to an
    hour, instead of rewinding the cursor. A genesis reported where the
    cursor recorded none is adopted without a reset.
  - `block_watch_cursor_init` (info, with `start_block`) and
    `block_watch_cursor_jump` (warn, with `cursor`, `tip`, `gap`,
    `max_catchup_blocks` or `reason=block_unavailable`): the feed starts
    at the tip instead of replaying and requests one rotation. A block
    counts as unavailable only once the node, asked directly (the tip,
    then the block), has not served it for 30 s
    (`block_watch_block_not_served`, info, when that starts): behind a
    load balancer the tip and the block can come from two replicas, one
    lagging the other. Meanwhile the source is reopened with the usual
    backoff (`reason=unavailable_block` for a poll, `status_internal` for
    the stream);
    `block_watch_observations_lost` (filesystem backend) does the same
    after a restart. The request is recorded (Postgres:
    `block_watch_walks`) until a walk completes, so a successor holder,
    or a restart with the rotation turned off, still runs it:
    `block_watch_walk_owed` (info) when a holder takes one over,
    `block_watch_walk_request_failed` (warn) when the record could not be
    written (this replica still runs the walk).
  - `block_watch_undecodable_updates` (warn, with `block_num`,
    `undecodable`): the block carries account updates this server cannot
    read (a newer protocol); the rest of the block is processed and one
    rotation is requested to cover them. `block_watch_block_skipped`
    (warn, with `block_num`, `attempts`): a block failed to decode on
    every transport, repeatedly; it is skipped and one rotation covers
    it. Either means this server is older than the node's protocol.
  - `block_watch_block` (debug, with `block_num`, `updates`, `guarded`,
    `observed`, `lag_blocks`, `duration_ms`).
  - `block_watch_observation_recorded` (info, with `account_id`,
    `block_num`, `on_chain`, `stored`): a guarded account moved to a
    state this server does not hold; the release detectors visit it.
  - `block_watch_observation_visited` (debug, with `outcome`,
    `attempts`) and `block_watch_observation_dropped` (warn): an
    observation that ran out of `GUARDIAN_BLOCK_WATCH_MAX_ATTEMPTS`; one
    rotation is recorded to cover the account before it is dropped
    (`block_watch_observation_kept`, warn, when that record fails).
    `outcome=waiting` (its own candidate in flight, or a confirmation
    streak open) spends no attempt; `block_watch_observation_waiting`
    (warn) reports one once it has waited about a day of blocks (the
    `guardian_block_watch_observations_long_waiting` gauge counts it from
    then on), and it is visited hourly.
  - `release_sweep_walk_partial` (info, with `unchecked_accounts`): a
    walk block watch asked for could not check every account (a node
    outage, an account that never answers). It stays owed, and those
    accounts alone are visited again after
    `GUARDIAN_RELEASE_SWEEP_RECHECK_SECONDS`, doubling up to an hour,
    between the rotation's own visits, until each is checked
    (`release_sweep_walk_retried`, info: the walk is complete).
    `release_sweep_walk_unchecked` (warn, with `unchecked_accounts`,
    `rounds`) after five rounds that still left some. A walk that left
    more than 10,000 accounts unchecked is walked again whole instead.
  - `block_watch_block_failed` (warn) and `block_watch_start_failed`
    (warn): a storage or node read failed; the same block (or the start)
    is retried.
  - `block_watch_stale_lease` (warn) and `block_watch_consumer_failed`
    (error): the cursor write was refused because the lease moved, or
    the consumer stopped; the holder gives the lease up and the next one
    resumes from the cursor.
  - `block_watch_cursor_not_forward` (warn): the stored cursor was
    already past the block; it is never moved back.
- `guardian_block_watch_lag_blocks` (near 0 when healthy),
  `guardian_block_watch_last_block`,
  `guardian_block_watch_blocks_total{transport=stream|poll}`,
  `guardian_block_watch_transport{transport}` (1 for the active one),
  `guardian_block_watch_reconnects_total{reason}`,
  `guardian_block_watch_account_updates_total{outcome=not_guarded|skipped_pending_candidate|at_stored|own_history|unfinished_configuration|observed|undecodable}`,
  `guardian_block_watch_observations_pending`,
  `guardian_block_watch_observations_long_waiting`,
  `guardian_block_watch_observation_visits_total{outcome=checked|deferred|waiting|failed|dropped}`,
  `guardian_block_watch_walk_requests_total{reason}` (walks of the fleet
  block watch asked for, by why)
  and `guardian_block_watch_block_processing_seconds` describe the feed.
  `GET /dashboard/info` reports it under `backend.block_watch`.
- `guardian_release_sweep_rotations_total{outcome=...}` counts walks of
  the fleet (`completed`, or `partial` when at least one account could
  not be checked: it waits for the next rotation or, in a walk block
  watch asked for, is visited again on its own; those visits are not
  walks and are not counted here) and
  `guardian_release_sweep_rotation_duration_seconds` times them;
  `guardian_release_sweep_accounts_total{outcome=...}` counts
  per-account findings (`released`, `confirming`, `still_bound`,
  `own_key_mismatch`, `storage_opaque`, `no_binding`,
  `chain_behind_stored`, `probe_failed`). Accounts at their stored base
  — the healthy steady state — are counted only when that state's
  guardian key is not this server's (`chain_at_stored_base` is logged at
  debug only). A failed probe or storage read is counted as
  `probe_failed`; so is a failed transaction-history search for a
  private account, while for a public one the visit falls through to the
  storage read and counts its outcome. Every sweep node call shows up in
  `guardian_miden_rpc_requests_total` under `get_account_commitment`,
  `get_account_with_details`, `get_chain_tip` and `sync_transactions`,
  failed history searches included.
- `guardian_canonicalization_commitment_mismatches_total` counting up
  means a client omitted `new_commitment` or claimed one that differs
  from the recomputed value. The full pass can promote using the value it
  independently verifies; the fast pass defers the candidate to that full
  path. In either case, investigate the client.

### `commitment_mismatch` on `PushDelta`

The client tried to apply a delta on top of a state Guardian doesn't
believe is current. Always recoverable:

```bash
GET /delta/since?account_id=...&nonce=<last-known-nonce>
```

Replay the returned canonical deltas locally, then resubmit your new
delta. This is the same pattern as a Git fast-forward.

The same code on `PushDeltaProposal` means the state the proposal names as
its base (`base_commitment`) is one Guardian does not know: the proposer is
behind the canonical state, on a sibling of it, or ahead of it on a landing
Guardian has not recorded yet (it does within one reconcile interval).
Resync and propose again.

### `commitment_mismatch` on `ConfigureAccount`

Re-onboarding an existing account never puts an older state over a newer
one. Two cases refuse it, and in both nothing is written and the release,
if any, stands:

- The submitted state's nonce is below the stored state's, and the chain
  already reached the stored state (it is the chain head, or a committed
  transaction ended at it): the wallet's state is stale. A stored state
  that never landed (optimistic mode, ahead of the chain) can still be
  replaced by the older chain state.
- The stored state changed while the request ran: a delta was promoted in
  between, for example a `switch_guardian` delta landing while the wallet
  re-onboards.

`expected` is the commitment now stored: re-read the account's state
(from chain or `GET /state`) and retry with it. When the submitted state
is older and the chain cannot be read to decide, the request fails with
`rpc_unavailable` (retryable) rather than risk the overwrite.

### "Transaction executed successfully but failed to register on new GUARDIAN"

The `SwitchGuardian` transaction was submitted and the client already
points at the new Guardian, but registering there failed. With SDKs
0.18.3 and earlier against a Guardian 0.19.0 or later, the cause is
almost always `state_not_on_chain`: those SDKs register right after
submitting the switch, before the transaction lands, and do not retry.
The newer SDKs wait for the chain before registering, so they rarely hit
this.

The switch itself is not lost. Wait for the transaction to land, then
register again from the same client:

- Rust: `client.register_on_guardian().await?`
- TypeScript: `await multisig.registerOnGuardian()`

Both send the post-switch state the client already holds, and the account
cannot transact until it is registered on the new Guardian, so the chain
stays at that state in the meantime. If the retry still gets
`state_not_on_chain`, check that the transaction landed on chain. If it
gets `commitment_mismatch`, sync the account and register again (see
above). If it gets `rpc_unavailable`, the new Guardian could not read the
chain to check the state; register again once its Miden node is
reachable. The newer SDKs can also fail here with "has not reached the
chain" when the transaction takes longer than their wait; register again
the same way. Any other code is unrelated to the switch timing; look it
up in the [error code reference](#error-code-reference).

### Stale state served by Guardian

Symptoms: client reads look "behind reality" relative to Miden. Causes:

- Canonicalization worker stalled (RPC down, DB write failures).
- Operator is intentionally censoring (run the
  [provider rotation flow](./CONCEPTS.md#provider-rotation)).
- Backend lag — Postgres replication or filesystem fsync latency.

Always compare against Miden before signing high-value transactions; see
the [client verification checklist](./CONCEPTS.md#client-verification-checklist).

### Account is paused

State-transition, proposal, and EVM mutation calls against the account
(`PushDelta`, `PushDeltaProposal`, `SignDeltaProposal`, and the matching
EVM proposal/session operations) return `409 GUARDIAN_ACCOUNT_PAUSED`
(gRPC `FailedPrecondition`). Reads and `ConfigureAccount` still work.

- **Confirm:** check `GET /dashboard/accounts/{id}` — paused accounts
  report `paused_at` and `paused_reason`.
- **Resume:** an operator holding `accounts:pause` calls
  `POST /dashboard/accounts/{id}/unpause` with an optional `{"reason": "..."}`
  body. The pause/unpause cycle is idempotent and audit-logged. See
  [`DASHBOARD.md`](./DASHBOARD.md#account-pausing).
- **Don't bypass:** the pause is enforced server-side at the metadata
  layer, not in the client. There is no env var or feature flag to
  disable it.

### Guardian execution fails or never starts

A proposal handed to Guardian (`POST /delta/proposal/execution`) reports one of five states:
`pending`, `proving`, `submitted`, `committed`, `failed`. A `failed` execution carries a stable
`error.code`, and `error.meta` for the three codes that have one. Refusals that can be decided at
once come back synchronously and create nothing.

- **Every request refused with `GUARDIAN_PROVING_UNAVAILABLE`.** The server offers no
  execution. Its startup log says why: no `GUARDIAN_TX_PROVER_URL`, `GUARDIAN_PROVING_ENABLED=false`,
  or canonicalization off. `GET /status` reports the same reason under `execution.reason`
  without needing the logs. A warning that "a prover is configured but Guardian execution is not
  offered" means `GUARDIAN_PROVING_ENABLED=false` is switching it off.
- **`GUARDIAN_EXECUTION_PROVING_FAILED`, with a message starting "the prover refused the
  transaction".** The prover answered with a permanent error, such as an invalid argument, and the
  message carries its whole cause chain. Transport failures and transient gRPC codes
  (unavailable, deadline exceeded, connection errors, i/o timeouts, and an HTTP/2 GoAway that tonic
  reports as `Internal` "h2 protocol error") never produce this code: they
  are retried with backoff under the held reservation. A deadline that keeps firing usually means
  `GUARDIAN_TX_PROVER_TIMEOUT_SECS` (default 300) was lowered below a real proof; the client
  library's own 10 s default is far too short, which is why Guardian always sets its own. If the prover stays unreachable until the transaction's expiration, the
  attempt fails with `GUARDIAN_EXECUTION_EXPIRATION_REACHED` (`meta.bound: "transaction"`),
  and the message carries the last prover error's whole cause chain. `guardian_execution_prover_retries_total` counts
  the retries.
- **`GUARDIAN_EXECUTION_EXPIRATION_REACHED` (`meta.bound: "transaction"`) with a prover that
  answers, just slowly.** The transaction sets its own expiration window, and that window is the
  whole budget for proving plus sending. Built-in proposals script 256 blocks, but the expiration
  can only be lowered, and a fee faucet with a transfer policy lowers it for every transaction
  that pays a fee: its policy runs `miden::standards::expiration::apply_default`, which caps the
  expiration at the reference block plus 20 (`DEFAULT_EXPIRATION_BLOCK_DELTA`). Devnet's fee
  faucet does, so on devnet every fee-paying transaction expires 20 blocks after its reference
  block, about one minute at three-second blocks. Treat those 20 blocks as the real budget: a
  slow prover (Falcon proofs take around 47 s) or a few prover retries can exhaust it. Guardian
  checks the window once more just before the no-retry boundary and refuses the attempt there,
  with the proposal intact, unless at least 15 s remain for the send, counted at the chain's
  measured block time with 2 blocks held in reserve; the message gives the tip, the expiration
  and the time left. Once past that check the transaction is sent with whatever window is left,
  even below 15 s, and the send waits for the node for up to 60 s, never past the window.
  Point `GUARDIAN_TX_PROVER_URL` at a faster or less loaded prover, then request execution again;
  the new attempt executes at the new tip with a fresh window.
- **`GUARDIAN_EXECUTION_CHAIN_BEHIND`.** The node's tip is below the block the proposal's summary
  binds. Retrying once the node catches up works; the proposal is untouched.
- **`GUARDIAN_EXECUTION_NODE_UNAVAILABLE`.** Guardian could not read its configured node (the tip,
  a header, or the chain view). Check that the node at `GUARDIAN_MIDEN_RPC_ENDPOINT` answers; the proposal is
  untouched, so a retry works once the node answers.
- **`GUARDIAN_EXECUTION_CHAIN_INCONSISTENT`.** The node served chain data that does not verify
  against itself: an MMR path or delta, a header, or a `ProtocolConfig` that differs from the
  reference header. This is a node problem, not a proposal one (it used to surface as
  `BINDING_MISMATCH`). Point Guardian at a healthy node, then retry.
- **`GUARDIAN_EXECUTION_INSUFFICIENT_SIGNATURES` although the request was accepted.** Guardian
  accepts a request once the valid signatures meet the threshold of the procedure the proposal's
  type implies. The account itself requires the highest threshold among every procedure the
  transaction calls, falling back to the account default for a procedure without an override.
  A consume-notes proposal on an account with `receive_asset` lowered to 1, whose note also calls
  another account procedure, therefore needs the default threshold. Nothing was proved or sent
  and the proposal is untouched: collect the missing signatures and request execution again.
- **`GUARDIAN_EXECUTION_INSUFFICIENT_FEE`.** The account cannot pay the fee at the block Guardian
  executes against, or the fee there is over the max fee the signers signed. The fee is
  recomputed there, so an account funded to the cent when the proposal was created can fall
  short, and a fee that rose past the signed max fee needs a new proposal. On devnet there is no faucet UI:
  `scripts/devnet-register-account.sh` mints a funding note to the account, which then has to be
  consumed.
- **`GUARDIAN_EXECUTION_EXPIRATION_BEYOND_HORIZON` on a custom proposal.** The request scripts no
  transaction expiration, and nothing else in it lowers one (a fee faucet with a transfer policy
  would cap it at 20 blocks), so it expires at its approval window (28,800 blocks by default),
  past the server's `GUARDIAN_EXECUTION_EXPIRATION_HORIZON_BLOCKS` (default 512). The producer
  must apply `GUARDIAN_EXECUTABLE_TX_EXPIRATION_DELTA` (256) in its script with
  `exec.::miden::protocol::tx::update_expiration_block_delta`; built-in proposals already do.
- **`GUARDIAN_EXECUTION_BINDING_MISMATCH` right after a fee or protocol change.** The stored
  request no longer reproduces the summary the cosigners signed. When the log line "the
  reproduced transaction differs from the signed one" lists different output notes on each side
  with the account delta still matching, the fee note moved: the network's fee parameters changed
  between creation and execution. The proposal cannot be executed by anyone as signed; create it
  again.
- **`GUARDIAN_EXECUTION_REQUEST_CODEC` or `GUARDIAN_EXECUTION_BINDING_MISMATCH` after an SDK or
  server upgrade.** Stored requests carry no `miden-client` version, and prerelease clients have
  changed the serialization. A proposal created by an SDK on a different `miden-client` than the
  server may not decode, or may decode to a different transaction, which execution refuses
  before proving. Create the proposal with an SDK whose `miden-client` writes the layout the
  server reads, or execute the proposal from an SDK. In 0.19.0 and 0.20.0 the Rust SDK and the
  server are on Miden 0.18 and the TypeScript SDK on 0.17; the two layouts differ only for a
  public foreign account declaration, which a custom proposal can carry, so create such a
  proposal with the Rust SDK or execute it from an SDK (see
  [`MIDEN_COMPATIBILITY.md`](./MIDEN_COMPATIBILITY.md#rust-on-miden-018-typescript-on-miden-017-0190)).
  From 0.21.0 the server and both SDKs are on Miden 0.19, whose layout is the 0.18 one.
- **`GUARDIAN_EXECUTION_PROTOCOL_MISMATCH` after an SDK upgrade.** The SDK seals requests for
  a Miden line the server does not execute: 0.21.0 SDKs seal `0.19`, which a server up to
  0.20.0 refuses. The proposal stays pending. Upgrade the server, or execute the proposal
  from an SDK (see
  [`MIDEN_COMPATIBILITY.md`](./MIDEN_COMPATIBILITY.md#miden-019-on-both-sdks-0210)).
- **An execution ends `GUARDIAN_EXECUTION_CANDIDATE_DISCARDED` while a cosigner's delta was
  parked on the same state.** A parked delta (`retained`, or client-abandoned) does not block
  execution: admission moves it to the superseded-delta archive. If its transaction lands
  instead of Guardian's, the execution ends `GUARDIAN_EXECUTION_CANDIDATE_DISCARDED` and
  reconciliation restores the parked delta's step, so Guardian matches the chain. See
  [Candidates are being retained or discarded](#candidates-are-being-retained-or-discarded).
- **An execution stays `submitted`.** The send's outcome is unknown and reconciliation waits for
  the chain: it resolves `committed` through promotion, `EXPIRED` once the chain reaches the
  transaction's expiration block with the account unchanged, or `CANDIDATE_DISCARDED` when the account
  moved elsewhere and its transaction history shows the transaction never landed. An account that
  moved on after the transaction landed (a guardian switch, for example) still commits, and a
  history that cannot be searched yet keeps the execution `submitted`. It never settles by elapsed
  time. `guardian_execution_observation_outage_seconds`
  above zero means the chain cannot be read.
- **An execution stays `submitted` after a restart.** If the Guardian process died after the
  boundary commit (the state reads `submitted` from then on) but before the send had a definite
  outcome, the transaction may never have reached the node. Reconciliation only observes the chain
  and never resends, so the account stays reserved: new execution requests get
  `GUARDIAN_EXECUTION_CONFLICT` and client deltas are refused. Once the chain passes the
  transaction's recorded expiration block with the account unchanged (at most 256 blocks after
  the reference block for built-in proposals, and 20 for a fee-paying transaction on devnet,
  whose fee faucet caps it), it settles as `GUARDIAN_EXECUTION_EXPIRED` and the
  proposal is deleted; the cosigners must propose and sign again. This is an accepted risk, not a
  fault to repair by hand. The signal is `guardian_execution_oldest_reservation_age_seconds`
  climbing; it drops back once the execution settles. The AWS reservation-age alarm
  (`alarm_execution_reservation_age_threshold_seconds`, default 1800 s) sits above even the
  256-block window built-in proposals script, so it fires only when a reservation outlives the
  transaction's expiration, which is worth investigating.
- **Batched submission looks wrong (`GUARDIAN_EXECUTION_MAX_TXS_PER_BATCH` above 1).** A batch
  changes how transactions reach the node, never an execution's state or failure code, so
  diagnose an execution as above. Each batch sent logs "Guardian execution batch submitted" with
  its `batch_id`, `accounts`, `transactions`, `outcome` and `build_ms`/`prove_ms`/`send_ms`.
  "the node refused the batch, so none of its transactions is in flight; sending each alone" names
  the node's `reason`; each transaction's own send then decides its outcome, which the execution's
  logs show as without batching. "the mempool is at capacity" means the node's mempool is full, or
  the node runs a `max_txs_per_batch` below this server's `GUARDIAN_EXECUTION_MAX_TXS_PER_BATCH`
  (the server allows at most 4, the node's default), which costs one wasted batch send per group,
  so lower it. "Guardian did not send these transactions as a batch; sending each alone" names why
  no batch was sent: the chain view, assembly or proving failed, the build ran past the time that
  leaves its transactions the batch send and their own send after a refusal, or another batch was
  being proved for all of its build time (a batch waits for the prover within that time). A planned stop sends collecting and building batches' transactions alone and logs
  "the process is stopping" at info; it is not counted.
  `guardian_execution_batches_total` counts each group by outcome. A transaction that consumes an
  unauthenticated note, expires within 8 blocks of the tip, or reaches the batcher with less than
  the window plus 35 s of send time left, is sent alone and logs nothing special; on devnet's
  20-block expiration a slow proof often leaves less, so few transactions batch there. With batching
  on, a lone transaction is sent one `GUARDIAN_EXECUTION_BATCH_WINDOW_MS` later than without it,
  which shows in the `send` phase of `guardian_execution_phase_duration_seconds`.

### A policy module refuses or blocks requests

Only on servers started with a module catalog (`GUARDIAN_MODULES_CONFIG`).
Clients see `403 GUARDIAN_MODULE_DENIED` (a module decided to refuse) or
`503 GUARDIAN_MODULE_UNAVAILABLE` (a fail-closed module could not decide) on
proposal creation, delta push, account registration and the dry-run check; a
Guardian execution ends `failed` with `GUARDIAN_EXECUTION_MODULE_DENIED` or
`GUARDIAN_EXECUTION_MODULE_UNAVAILABLE` and keeps its proposal.

1. **Find the decision.** Every denial is logged at `info` as
   `Policy module denied the request` with `request_id`, `module`,
   `account_id`, `hook`, `submitter`, `reason_code`, `layer` (`global` or
   `account`), the module's `message` (never sent to clients),
   `catalog_hash`, `params_version`, `account_params_version` and
   `client_reason`. A denial with
   `meta.reason_code = "policy_denied"` and no `module` comes from an instance
   with `client_reason = "generic"`; only this log line names it. The
   `request_id` is also in the module's request, so the module's own logs can
   be joined on it. A request over `GUARDIAN_MODULE_REQUEST_MAX_BYTES` never
   reaches the module and has no such line: it is refused as
   `request_too_large` (or `policy_denied` with no `module` for a generic
   instance) and logged at `warn` as `Policy module request could not be
   judged; refusing whatever on_error says`, with `module` and `account_id`.
2. **A failure, not a decision.** `Policy module failed; refusing` (or
   `continuing (fail-open)` for `on_error = "allow"`) is logged at `warn` with
   `module`, `account_id` and the failure: the module's error, `timed out`,
   an unknown or unset effect, or an open circuit. A deny whose reason code
   breaks the rule is still a deny: it reaches clients as `policy_denied` and
   logs `Policy module denied with a reason code that breaks the reason code
   rule`. A request the
   Guardian could not build, one over `GUARDIAN_MODULE_REQUEST_MAX_BYTES`, or
   one the module rejected as one it cannot judge (`INVALID_ARGUMENT`), is
   logged as `Policy module request could not be judged; refusing whatever
   on_error says`, counted in `guardian_module_request_refused_total{module,
   reason}` (`unavailable`, `too_large` or `rejected`), and refused even by a
   fail-open instance. A fail-open
   failure is also recorded on the signed delta (`modules.failed_open` on
   `GET /dashboard/accounts/{account_id}/deltas/{nonce}`)
   and counted in `guardian_module_fail_open_total`.
3. **Module health.** `guardian_module_up` is 0 after a failed `Describe`
   health probe (`Policy module health probe failed` at `warn`), and
   `guardian_module_circuit_open` is 1 while this replica skips the module
   after `GUARDIAN_MODULE_BREAKER_FAILURES` consecutive failures (failed
   calls and unanswered probes both count), once a health probe has failed
   too: failed calls alone, which can depend on the request, never open it. The
   next successful probe lets a call through again. `Policy module cannot be used by this Guardian; its
   circuit is open until a probe passes` at `warn` means the module answered `Describe` with a protocol version,
   capability or hook set the Guardian cannot use, usually after the module
   was redeployed: its circuit opens at once and stays open until the module
   is fixed or the instance is reconfigured. A module that is up but slow
   shows in `guardian_module_evaluate_duration_seconds` and as `timed out`
   failures: compare with the instance's `timeout_ms` and
   `GUARDIAN_MODULE_EVALUATION_BUDGET_MS`.
4. **Params.** `GET /dashboard/modules` shows each instance's params in force
   and `params_drift`, and `GET /dashboard/accounts/{account_id}/modules` the
   account's layer or assignment; the history route shows
   who changed them and why. A change through the operator API applies on the
   next request.

To let requests through while a module is broken, disable the instance (if its
catalog entry has `operator_can_disable = true`) or switch it to fail open;
see the [policy modules runbook](./runbooks/policy-modules.md).

### Rate limits triggered

Over HTTP: `429` with `code: rate_limit_exceeded` and a `Retry-After`
header. Over gRPC: `RESOURCE_EXHAUSTED` with a `retry-after` metadata key
(seconds) and the same `rate_limit_exceeded` envelope in the status
details. The sustained limit is keyed per IP alone, so heavy gRPC
traffic (the Rust SDK and benchmark harness default) can exhaust the
sustained allowance for HTTP calls from the same client, and vice versa.
The burst limit is keyed per IP and endpoint, and HTTP paths never
collide with gRPC method names, so burst buckets are not shared.
The rejection counter `guardian_rate_limit_rejections_total` carries a
`transport` label to tell the two surfaces apart. These rejections happen
before any handler runs, so retrying after the hint is always safe.

Two policy module limits are per account and signer instead, with their own
`scope` in the envelope: `proposal_check` for dry-run checks, and
`proposal_denials` once the policy modules have denied
`GUARDIAN_MODULE_CHECK_RATE_PER_MIN` of that signer's proposals within a
minute (creations still in flight hold a place too), after which proposal
creation is refused until the window frees up. Fix the proposal the modules
refuse before retrying after the hint; resending it unchanged is refused
again.

ALB gRPC health checks (`/guardian.Guardian/GetPubkey`) are metered like
any other traffic, keyed per ALB-node address. Their volume is far below
any sane budget, but a global limit below `GUARDIAN_MAX_REPLICAS`
partitions each replica's budget to zero and would fail health checks and
cycle tasks; the prod builder refuses to start in that configuration, dev
builds only warn.

If clients report throttling at request rates well below the configured
budget, check the `Request rate limited` lines' `client_ip` field. They
are logged at `debug` (rejections are expected traffic, and their volume
tracks the flood being shed), so enable them with
`RUST_LOG=info,server::middleware::rate_limit=debug`.
The proxy's address (or `unknown`) on every line means your ingress is
not forwarding the client address, so all clients share one budget:
common with unconfigured reverse proxies (nginx `grpc_pass` needs
explicit `grpc_set_header` for forwarding headers), Kubernetes
`externalTrafficPolicy: Cluster`, or L4 balancers without client-IP
preservation. See
[PRODUCTION.md](./PRODUCTION.md#running-behind-your-own-ingress-non-aws).

Server knobs (set on the task, not per-account):

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_RATE_LIMIT_ENABLED` | `true` | Set `false` only in test environments. |
| `GUARDIAN_RATE_BURST_PER_SEC` | `10`; `200` when `GUARDIAN_ENV=prod` | Requests per one-second window. |
| `GUARDIAN_RATE_PER_MIN` | `60`; `5000` when `GUARDIAN_ENV=prod` | Sustained rate. |
| `GUARDIAN_MAX_REQUEST_BYTES` | `1048576` (1 MB) | Reject larger bodies. |

If you legitimately need higher throughput, raise these via the deploy
script or Terraform variables rather than disabling rate limiting.

### Dashboard not reachable

- **Allowlist empty.** Without at least one operator entry, every
  challenge fails. Add an operator (see
  [`docs/DASHBOARD.md`](./DASHBOARD.md#enrolling-an-operator)).
- **Stale browser session.** Operator sessions are per-task. After a
  multi-task deploy, you may be routed to a task that did not issue your
  cookie. Re-authenticate.
- **`GUARDIAN_OPERATOR_PUBLIC_KEYS_*` env not set.** No source means no
  allowlist means the dashboard refuses every login. Check task env.
- **Allowlist edited in place.** The file is re-read on every
  authenticated request. A load failure is retried three times over
  100ms, which covers a writer replacing the file, but an editor that
  leaves it truncated or invalid for longer fails every dashboard
  request with `configuration_error` until it is valid again. Write a
  sibling and rename it into place.

### Browser dashboard returns CORS errors

By default
([`middleware/cors.rs`](../crates/server/src/middleware/cors.rs)) the
server is permissive: when `GUARDIAN_CORS_ALLOWED_ORIGINS` is unset or
empty, every origin is allowed and credentials are **not** advertised
(useful for local dev). Setting the variable switches to a strict
credentialed allowlist:

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_CORS_ALLOWED_ORIGINS` | unset (allow-any, no credentials) | Comma-separated explicit origins (e.g. `https://accounts.openzeppelin.com,https://admin.openzeppelin.com`). Wildcard `*` is rejected because credentialed CORS requires explicit origins. |

If the browser console shows a CORS preflight failure after deploy,
either (a) the origin isn't in the allowlist, or (b) the value still
contains `*` and the server failed startup — check task logs for the
`{ALLOWED_ORIGINS_ENV} must use explicit origins` error.

## Error code reference

All Guardian error responses carry a stable `code` string. Wire strings
come from
[`crates/server/src/error.rs:206-247`](../crates/server/src/error.rs#L206).

### Authentication and authorization

| Code | HTTP | First check |
|---|---|---|
| `authentication_failed` | 401 | Invalid/unauthorized signature, modified payload, missing headers. Terminal; never retried. |
| `timestamp_out_of_window` | 401 | The request timestamp is outside its window (5 minutes; 60 s for session reads): the client clock is off. Not retried; SDKs keep the session. |
| `authentication_replay` | 401 | Correctly signed but the timestamp lost the per-signer replay CAS. `retryable: true`; SDK clients retry it automatically with a fresh timestamp and signature. See [the auth-layer section](#signed-requests-are-rejected-at-the-auth-layer). |
| `authorization_failed` | 403 | Account credentials don't authorize the operation. |
| `signer_not_authorized` | 403 | Signer isn't on the proposal's allowed signer set. |
| `wallet_signature_required` | 403 | A wallet-only route (candidate abandon, configure, lookup, revoke-all, or a delta push onto an account without the multisig auth) was called with session (delegated-signer) credentials. Sign it with the wallet. Both SDKs do so for a delta push: an older server, or an account without the multisig auth, gets the push signed again by the wallet. |
| `session_expired` | 401 | The delegated signer's session reached its expiry. Start a new session. |
| `session_revoked` | 401 | The delegated signer's session was ended by logout or a wallet revoke-all. Start a new session (with a new key). |
| `unsupported_auth_version` | 400 | A session request in a format this Guardian no longer accepts (`x-auth-format: session`, the version 1 format). Upgrade the SDK to one that signs `session-v2`; the session itself is still valid. |
| `signature_scheme_not_allowed` | 403 | `/configure` for a **new** account, or a reconfiguration adding a scheme the account does not use yet, used a signature scheme the operator excluded with `GUARDIAN_ALLOWED_ACCOUNT_SCHEMES`. Every scheme the account uses counts: each cosigner's and the GUARDIAN's, so a mixed Falcon + ECDSA account needs both allowed. `meta.scheme` is the rejected scheme, `meta.allowed_schemes` the accepted set; create the account with an allowed scheme (usually `ecdsa`). Re-configuring an account under the schemes it already uses is never rejected this way, except the retry of a first `/configure` that failed before storing the account's state, which counts as new; a Falcon account re-onboarding after a metadata restore or via `SwitchGuardian` counts as new and needs `falcon` allowed for the migration. `retryable: false`. |
| `GUARDIAN_INSUFFICIENT_OPERATOR_PERMISSION` | 403 | Operator dashboard call requires a permission the operator doesn't have. Response body carries `missing_permissions: string[]` (lex-sorted, deduplicated) and `retryable: false`. See [`DASHBOARD.md`](./DASHBOARD.md#permission-vocabulary). |

### Resource lookup

| Code | HTTP | First check |
|---|---|---|
| `account_not_found` | 404 | Account ID typo or `/configure` never called. |
| `state_not_found` | 404 | Account configured but no state pushed. |
| `delta_not_found` | 404 | Wrong account/nonce; check `GetDeltaSince`. |
| `proposal_not_found` | 404 | Proposal expired or already executed. |
| `account_data_unavailable` | 503 | Backend transient failure; retry. |

### Conflict and concurrency

| Code | HTTP | First check |
|---|---|---|
| `account_already_exists` | 409 | `/configure` called twice for the same account. |
| `conflict_pending_delta` | 409 | The account's candidate queue is full (one candidate by default, `GUARDIAN_MAX_PENDING_CANDIDATES_PER_ACCOUNT`), the delta builds on a state another in-flight candidate already claimed, the delta's nonce does not exceed the newest queued candidate's, the proposal's nonce does not exceed the newest queued candidate's, the proposal's `base_commitment` names a state another queued candidate already claimed, the newest queued candidate changes the account's signer set or guardian key, a candidate was admitted (or left the queue) while a proposal was being recorded, which moved the tail the proposal was pinned to, or a queued candidate's predecessor left the queue and the worker has not swept it yet (`GET /state/tail` gets this too: there is no tail to serve). A parked (`retained` or client-abandoned) delta does not refuse a Guardian execution request. Wait for the queue to drain and resync; with queueing enabled, a client can read the queue tail (`GET /state/tail`) and, while its `accepts_submissions` is true, chain the next delta or proposal on it with the next nonce. |
| `conflict_pending_proposal` | 409 | Pending proposals exist; resolve before pushing a direct delta. |
| `pending_proposals_limit` | 409 | Account hit `GUARDIAN_MAX_PENDING_PROPOSALS_PER_ACCOUNT` (default 20). |
| `proposal_already_signed` | 409 | This signer already signed this proposal. |
| `GUARDIAN_ACCOUNT_PAUSED` | 409 (gRPC `FailedPrecondition`) | Account is paused by an operator. Response body includes the operator-supplied `paused_reason`. Unpause via `POST /dashboard/accounts/{id}/unpause` (requires `accounts:pause`). See [`DASHBOARD.md`](./DASHBOARD.md#account-pausing). |
| `GUARDIAN_ACCOUNT_RELEASED` | 409 (gRPC `FailedPrecondition`) | The account switched to a different guardian and this server released it — either a canonicalized `switch_guardian` delta moved the guardian key away from this server, or the release sweep (from a block watch observation or its walk of the fleet; the audit row's `source`) proved the switch from chain: either a pending proposal or an unpromoted switch delta on this server whose post-state the chain reached, at the head or in the account's transaction history (`detected_by: proposal_match` / `recoverable_delta`, any account) or, for a public account, a foreign guardian key read from the account's published on-chain storage (`detected_by: chain_sweep`). A canonicalized switch delta whose own release write failed is released by the sweep with the same `detected_by: delta` row. The `accounts.release` audit row says which. Response body includes `released_at`. Reads keep working; mutations stay refused until the wallet re-onboards via `/configure`. |

### Guardian execution

Synchronous refusals of `POST /delta/proposal/execution` and the proposal-creation caps:

| Code | HTTP | First check |
|---|---|---|
| `GUARDIAN_PROVING_UNAVAILABLE` | 409 (gRPC `FailedPrecondition`) | The server offers no execution; see its startup log. |
| `GUARDIAN_PROPOSAL_NOT_READY` | 409 (gRPC `FailedPrecondition`) | Fewer valid cosigner signatures than the effective threshold. |
| `GUARDIAN_PROPOSAL_MISSING_TRANSACTION_REQUEST` | 409 (gRPC `FailedPrecondition`) | The proposal was created by a self-executed client; create it again from a Guardian-executable one. |
| `GUARDIAN_PROPOSAL_EXECUTES_LOCALLY` | 409 (gRPC `FailedPrecondition`) | `meta.reason` is `switch_guardian`: GUARDIAN never executes a guardian switch, because only the client can finish the handoff (register the account at the new GUARDIAN and switch its endpoint); a GUARDIAN-executed switch would leave the account stuck. `meta.proposal_type` names the proposal's type. Nothing was reserved and the proposal stays pending: execute it locally from the wallet. |
| `GUARDIAN_EXECUTION_CONFLICT` | 409 (gRPC `Aborted`) | Another execution holds the account; `meta.blocking_proposal_id` names it. Also returned to a client `push_delta` while an execution is active, and to an abandon of the execution's own candidate (Guardian resolves its candidate itself). Over gRPC the abandon reports it in-band, as the response's `error_code`, without `blocking_proposal_id`. |
| `GUARDIAN_EXECUTION_BUSY` | 409 (gRPC `Aborted`) | Another request is starting an execution for the same account and has not reserved it yet, the process already holds `GUARDIAN_EXECUTION_MAX_CONCURRENT` executions (default 64), a safety bound on memory, or the process is shutting down (its drain refuses every new execution). Nothing was reserved. Retryable; retry shortly. If `guardian_execution_capacity_refusals_total` keeps rising, give the task more memory before raising the bound. |
| `GUARDIAN_EXECUTION_NOT_FOUND` | 404 | The proposal exists but was never executed. `proposal_not_found` means the proposal itself is gone and no execution record is left, which is also how a finished execution reads once `GUARDIAN_EXECUTION_RECORD_RETENTION_DAYS` deleted its records. |
| `GUARDIAN_PROPOSAL_REQUEST_TOO_LARGE` | 413 (gRPC `InvalidArgument`) | Stored request over `GUARDIAN_MAX_PROPOSAL_REQUEST_BYTES`. |
| `GUARDIAN_ACCOUNT_REQUEST_CAPACITY_EXCEEDED` | 409 (gRPC `FailedPrecondition`) | The account's viable proposals already hold `GUARDIAN_MAX_ACCOUNT_REQUEST_BYTES`; finish or discard one. |

Causes of a `failed` execution, in `error.code`:

| Code | `meta` | Retry? |
|---|---|---|
| `GUARDIAN_EXECUTION_REQUEST_INVALID` | `reason`: `bound_block_not_declared`, `auth_args_missing`, `approval_expiration_missing`, `input_notes_not_pinned`, `too_many_declared_blocks` (the request declares more than 16 blocks in `block_numbers`) | No; the request cannot be executed by Guardian. |
| `GUARDIAN_EXECUTION_EXPIRATION_REACHED` | `bound`: `approval` or `transaction` | `approval`: no, the cosigners must sign a new proposal. `transaction`: yes, a new request executes at the new tip with a fresh transaction window. |
| `GUARDIAN_EXECUTION_FOREIGN_ACCOUNT_UNAVAILABLE` | `reason`: `private` or `unavailable` | Only for `unavailable`. |
| `GUARDIAN_EXECUTION_CHAIN_BEHIND`, `GUARDIAN_EXECUTION_NODE_UNAVAILABLE`, `GUARDIAN_EXECUTION_CHAIN_INCONSISTENT`, `GUARDIAN_EXECUTION_PROVING_FAILED`, `GUARDIAN_EXECUTION_SEALING_FAILED`, `GUARDIAN_EXECUTION_ACKNOWLEDGEMENT_FAILED`, `GUARDIAN_EXECUTION_LEASE_EXPIRED`, `GUARDIAN_EXECUTION_ABANDONED` | none | Yes; the proposal is untouched. |
| `GUARDIAN_EXECUTION_BINDING_MISMATCH`, `GUARDIAN_EXECUTION_STATE_MISMATCH`, `GUARDIAN_EXECUTION_REQUEST_CODEC`, `GUARDIAN_EXECUTION_PROTOCOL_MISMATCH`, `GUARDIAN_EXECUTION_INSUFFICIENT_FEE`, `GUARDIAN_EXECUTION_EXPIRATION_BEYOND_HORIZON`, `GUARDIAN_EXECUTION_ACCOUNT_INADMISSIBLE` | none | Not until the cause is fixed. |
| `GUARDIAN_EXECUTION_INSUFFICIENT_SIGNATURES` | none | Yes, once more cosigners have signed; the proposal is untouched. |
| `GUARDIAN_EXECUTION_SUBMISSION_NOT_PROCESSED` | none | Yes; the node refused the send before processing it (a rate limit that outlasted the client's retries, an authentication or permission refusal, an unimplemented call, or inputs sealed against an encryption key the validator no longer holds), so the transaction cannot land and the proposal is kept. Check the node endpoint and its limits if it repeats. |
| `GUARDIAN_EXECUTION_MODULE_DENIED` | `reason_code`, plus `module`, `layer` and `client_message` unless the instance reports generic denials (`reason_code: policy_denied` only) | Not while the policy holds; the proposal is untouched. Only on servers built with policy modules. |
| `GUARDIAN_EXECUTION_MODULE_UNAVAILABLE` | `module`, unless the instance reports generic denials | Yes, once the fail-closed module answers again; the proposal is untouched. |
| `GUARDIAN_EXECUTION_SUBMISSION_REJECTED`, `GUARDIAN_EXECUTION_CANDIDATE_DISCARDED`, `GUARDIAN_EXECUTION_EXPIRED` | none | No; the transaction was sent, and the proposal is gone (`proposal_exists: false`). |

`error.message` is a fixed, user-safe sentence for its cause, plus chain facts such as block
numbers and transaction ids. The underlying node, prover, storage or decoder error is never
stored or served; find it in the server log (`WARN`, same `code`) for the account and proposal.
A transaction whose execution stopped because the node could not serve a note script it needed
fails as `GUARDIAN_EXECUTION_NODE_UNAVAILABLE`, not as a binding mismatch.

### Policy modules

Only on servers started with a module catalog. See
[the symptom section](#a-policy-module-refuses-or-blocks-requests) and the
[policy modules runbook](./runbooks/policy-modules.md).

| Code | HTTP | `meta` | First check |
|---|---|---|---|
| `GUARDIAN_MODULE_DENIED` | 403 (gRPC `PermissionDenied`) | `module`, `reason_code`, `layer` (`global` or `account`), and `client_message` when the module set one; only `reason_code: "policy_denied"` for an instance with `client_reason = "generic"` | A policy refused the request: proposal creation, delta push, account registration or the dry-run check. Not retryable while the policy holds. The server log line `Policy module denied the request` has the module's own `message`. |
| `GUARDIAN_MODULE_UNAVAILABLE` | 503 (gRPC `Unavailable`) | `module`, unless the instance has `client_reason = "generic"` (then the `Policy module failed; refusing` log line names it) | A fail-closed module timed out, errored, sent an invalid decision or was skipped by an open circuit, or the Guardian could not build the module's request (an account view or the projection could not be extracted, a proposal or state read failed), whatever the instance's `on_error`. Retryable. A request over the size cap is a `GUARDIAN_MODULE_DENIED` with `reason_code = request_too_large` instead. On the operator API, enabling an instance that fails its startup checks returns it too. |
| `GUARDIAN_MODULE_NOT_FOUND` | 404 | `module` | Operator API: no catalog instance with this id. Instances come only from the catalog file. |
| `GUARDIAN_MODULE_PARAMS_STALE` | 409 (gRPC `Aborted`) | none | Operator API: a params write sent `expected_version`, and the params changed since that version was read (another operator, or a module migrating its params); or an account layer or assignment write, with or without `expected_version`, raced another write to the same account. Nothing was written. Read the params again and reapply the change. |
| `GUARDIAN_MODULE_NOT_DISABLEABLE` | 409 (gRPC `FailedPrecondition`) | `module` | Operator API: the instance's catalog entry has `operator_can_disable = false`. Changing that is a deploy (edit the catalog and restart). |

### Validation

| Code | HTTP | First check |
|---|---|---|
| `invalid_input` | 400 | Generic validation failure; the message explains. |
| `invalid_account_id` | 400 | Malformed account ID, or on `Configure` a Miden account ID that is not in its canonical form (the lowercase hex of `AccountId::to_hex`). |
| `invalid_delta` | 400 | Delta payload failed schema or commitment validation. Also a delta or proposal labelled with the wrong nonce (issue #518): a delta's `nonce` must be the account nonce it leaves the account at, and a proposal's the account's next nonce (the newest queued candidate's plus one, or the canonical nonce plus one with nothing queued). The response carries only the code; the server logs the refusal at `info` with the label and the expected nonce (`next_nonce` for a proposal, `applied_nonce` for a delta). Both SDKs label this way by default (the TypeScript SDK since 0.18.1, which used `Date.now()` before), so check an explicit `nonce` option or a custom client. A proposer whose state is behind GUARDIAN's, or ahead of it because GUARDIAN has not recorded a landing yet, is refused the same way: resync and retry. A Guardian execution request for a proposal an earlier release recorded under another label gets it too: create the proposal again. |
| `invalid_commitment` | 400 | Commitment string isn't a valid hex hash. |
| `commitment_mismatch` | 400 | `prev_commitment` doesn't match server's view; use `GetDeltaSince` to catch up. On `PushDeltaProposal`: the payload's `base_commitment` (issue #517) is neither the canonical state nor a queued candidate's post-state; `expected` is the canonical commitment. Resync and build the proposal again. On `ConfigureAccount` for an existing account: the submitted state is older than the stored one, which the chain already reached, or a delta was promoted while the request ran; `expected` is the commitment now stored. Re-read the account's state and retry. |
| `state_not_on_chain` | 409 | `ConfigureAccount` that must submit the account's on-chain state (a first registration past nonce 0, a released account, a key the stored auth does not list, or a state other than the stored one) submitted a state the chain does not hold yet (typically right after submitting a guardian switch back or a signer change). Retryable: register again once the transaction lands. After a guardian switch both SDKs wait for the chain to hold the switched state (about 45 seconds at most, with no wallet signature) before they register, and do not retry the registration; if it persists, check that the transaction landed, or that the client is not submitting a state the chain has already moved past (sync and register again). |
| `invalid_proposal_signature` | 400 | Signature doesn't verify against the proposal payload, its signer is not a cosigner of the account, or it is made under another scheme than the account registers that cosigner with (an ECDSA approval for a key the account stores as Falcon, which the chain would refuse). |
| `invalid_network_config` | 400 | `Configure` payload's network config is malformed. |
| `invalid_cursor` | 400 | Pagination cursor doesn't decode. |
| `invalid_limit` | 400 | Pagination limit out of range. |
| `invalid_status_filter` | 400 | Status filter string isn't in `{candidate, canonical, retained, discarded}`. |
| `unsupported_for_network` | 400 | Endpoint not available for the account's network. |
| `unsupported_evm_chain` | 400 | EVM chain ID not in the configured allowlist. |
| `invalid_evm_proposal` | 400 | EVM proposal payload validation failed. |
| `insufficient_signatures` | 400 | Multisig threshold not met: an EVM execute, or a Miden `push_delta` whose matching proposal lacks verified cosigner signatures for the lowest threshold the account permits (its default threshold, or a lower override on one of its non-auth procedures). |

### Network and infrastructure

| Code | HTTP | First check |
|---|---|---|
| `rpc_unavailable` | 502 | Miden RPC endpoint unreachable. Check the configured endpoint and Miden node health. |
| `rpc_validation_failed` | 502 | Miden RPC returned an error during validation. |
| `network_error` | 502 | Miden network call failed mid-flight. |
| `rate_limit_exceeded` | 429 | Backoff using the `Retry-After` header; tune `GUARDIAN_RATE_*` if legitimately needed. |
| `data_unavailable` | 503 | Cross-account aggregate degraded (filesystem backend above `DEFAULT_FILESYSTEM_AGGREGATE_THRESHOLD`). Distinct from `account_data_unavailable`, which is account-scoped. |

### Server-side

| Code | HTTP | First check |
|---|---|---|
| `storage_error` | 500 | Persistence backend rejected the write. Check disk (filesystem) or DB (Postgres) health. A short burst right after a database failover or network drop is expected: pooled connections are reused without a test query, so each one that died silently fails one request and is then replaced. |
| `signing_error` | 500 | ACK signer failed. Check the keystore mount and Secrets Manager IAM. |
| `configuration_error` | 500 | Server misconfiguration. Usually a startup-time env var. On the dashboard routes it can also mean the operator allowlist source was unreadable: it is re-read per request and retried three times over 100ms, so this code means it stayed unreadable, not that a writer caught it mid-update. |

## Logging and observability

The server emits `tracing` logs — `text` by default, `json` when `GUARDIAN_LOG_FORMAT=json` (see [`CONFIGURATION.md`](./CONFIGURATION.md#logging)). `text` uses ANSI colors only when stdout is a TTY; `json` emits flattened JSON with span context for CloudWatch Logs Insights.

Hot-path service handlers emit request events at `debug`: enable them with `RUST_LOG=server=debug` or `RUST_LOG=server::services=debug`. At the default `info` filter each request except the canonical nonce poll (whose span is `debug`) emits one span-close line instead, carrying the span's fields (account ID, nonce, commitment, signer/match counts) and `time.busy` / `time.idle`:

```
2026-08-19T11:53:31.172132Z  INFO push_delta_proposal{account_id="0x1234…" nonce=7 commitment="0xabcd…" signer_count=2}: server::services::push_delta_proposal: close time.busy=4.1ms time.idle=112µs
```

That line is emitted whether the request succeeded or failed. This matters because the centralized error lines (`guardian error (HTTP 5xx)`, `guardian error (gRPC internal)`) are emitted from the `GuardianError` → response conversion, which runs after the service span has closed: they carry `code` and `detail` only, and the immediately preceding close line is what identifies the account. Low-volume domain milestones (`Account configured`, `Delta proposal created`, `Delta proposal signed`) keep their own `info` line.

`resolve_account` is a nested helper rather than a request boundary, so its span is `debug` and it contributes no close line at `info`.

The per-read `Commitment mismatch during state verification` (`network::miden`) is also `debug`; persistent divergence is surfaced by the canonicalization processor's streak-gated WARN (confirmed divergence), not the per-read log.

Useful filters:

```bash
# Watch canonicalization worker decisions (including confirmed divergence WARN)
RUST_LOG=server::jobs::canonicalization=debug

# Watch per-request debug events
RUST_LOG=server=debug
RUST_LOG=server::services=debug

# Watch auth verifier rejections
RUST_LOG=server::middleware::auth=debug,server::metadata::auth=debug

# Watch dashboard authz
RUST_LOG=server::dashboard=debug

# JSON output for CloudWatch
GUARDIAN_LOG_FORMAT=json RUST_LOG=info cargo run -p guardian-server
```

### Startup configuration banner

At boot, before any listener binds, the server emits a one-shot summary
of its resolved, non-secret configuration (target
`server::builder::startup`). Use it to confirm which version, backends,
network, and signers a process is actually running:

```
===== Guardian server configuration =====
Guardian server starting version="0.1.0" git_sha="<sha>" profile="release"
network network=MidenTestnet rpc_endpoint="https://rpc.testnet.miden.io"
storage backend storage=Postgres
ack signers falcon="enabled" falcon_commitment=0x… ecdsa_backend="aws-kms" ecdsa_commitment=0x…
dashboard operators=0 cursor_secret="ephemeral"
canonicalization check_interval_seconds=10 fast_promotion_enabled=true fast_promotion_interval_seconds=3 fast_promotion_window_seconds=30 max_retries=48 submission_grace_period_seconds=600 max_concurrent_accounts=10 max_pending_candidates_per_account=1 retained_ttl_seconds=86400 reconcile_interval_seconds=60
release sweep rotation_seconds=21600 max_rate_per_second=5 page_size=100 recheck_seconds=60 confirmations=2
block watch transport="auto" poll_seconds=3 poll_max_rate_per_second=10 stall_seconds=60 max_catchup_blocks=10000 ban_cooldown_seconds=600 stream_retry_seconds=600 max_attempts=20
listeners http=3000 grpc=50051
compiled features features=["postgres"]
=========================================
```

Notes:

- Only backend **kinds** and ports appear — never connection strings,
  KMS key ids, keystore paths, or credentials.
- `git_sha="unknown"` means the build received no `GUARDIAN_GIT_SHA`
  build arg and had no git working tree — expected for some Docker
  builds; not an error.
- `cursor_secret="ephemeral"` corroborates the separate
  `GUARDIAN_DASHBOARD_CURSOR_SECRET` warning: multi-replica deployments
  must set a stable shared secret (see
  [`CONFIGURATION.md`](./CONFIGURATION.md)).
- `canonicalization` absent (replaced by an "optimistic mode" line)
  means deltas are accepted without on-chain verification.

In ECS, container logs flow to the CloudWatch log group named
`/ecs/<stack>-server` ([`infra/data.tf:88`](../infra/data.tf#L88)). Use ECS Exec
to attach to a live task when needed:

```bash
aws ecs execute-command --cluster <stack>-cluster \
  --task <task-id> --container <stack>-server \
  --interactive --command "/bin/sh"
```

ECS Exec requires the task role's `ssmmessages:*` actions
([`infra/iam.tf:115`](../infra/iam.tf#L115)) — already granted by default.

### What an operator should watch

- **`candidate` deltas exceeding the canonicalization grace period** —
  indicates Miden submission isn't happening.
- **`discarded` delta rate** — small numbers are normal (race conditions);
  spikes mean RPC trouble or wrong network targeting.
- **`retained` delta count** — a persistently non-zero gauge means
  give-ups are outpacing reconciliation; check Miden RPC health and the
  `reconcile_*` outcomes above.
- **`rpc_unavailable` / `rpc_validation_failed` rates** — Miden node
  health.
- **`storage_error` rate** — DB or filesystem trouble.
- **`authentication_failed` rate** — sudden spike usually means a client
  clock drift event or an attacker probing.
- **ACK pubkey on `GET /pubkey`** — should not change unless you rotated.
- **`guardian_release_sweep_accounts_total{outcome="own_key_mismatch"}`
  above zero** — accounts are bound to an ack key this server does not
  hold: its ack secret changed (check `GUARDIAN_ACK_SECRET_PROVIDER` and
  the secret it points to; left unset outside prod, it generates new
  keys on every boot). The sweep releases none of these accounts, but
  none of them can transact through this server until the previous key
  is restored.
- **`guardian_release_sweep_accounts_total{outcome="storage_opaque"}`
  growing** — private accounts whose chain state moved past the stored
  one with no pending proposal or unpromoted delta explaining it; the
  sweep cannot verify their guardian binding, so switched ones stay
  active here until the wallet re-onboards. There is no manual release;
  pausing the account is the operator's lever for refusing its
  mutations meanwhile.
- **`guardian_release_sweep_accounts_total{outcome="chain_behind_stored"}`
  growing** — the configured node keeps serving states older than this
  server's: it is lagging, which also delays canonicalization. Expected
  in optimistic mode and briefly after a re-onboarding, while the stored
  state has not landed on chain yet.
- **`guardian_block_watch_lag_blocks` above a few blocks for minutes, or
  `guardian_block_watch_last_block` not advancing** (alarms
  `<stack>-block-watch-lag`, more than 200 blocks behind and not
  catching up for 10 minutes, and `<stack>-block-watch-stalled`) — the
  feed is behind or stopped, and switch detection falls back to the
  rotation. A replay after a restart starts far behind but shrinks the
  lag by thousands of blocks a period, which the lag alarm does not
  count; it fires while the lag shrinks by fewer than 100 blocks per
  5 minutes. Check the `block_watch_transport` / `block_watch_reconnect`
  events and Miden RPC health. A feed stuck on `transport=poll` with
  `reason=status_resource_exhausted` repeating means this server keeps
  falling behind the stream: the store is slow
  (`guardian_block_watch_block_processing_seconds`) or the public node's
  subscription slots are taken; a dedicated node avoids the latter.
- **`guardian_block_watch_observations_pending` growing** — the
  detectors visit observations more slowly than guarded accounts move
  (they share `GUARDIAN_RELEASE_SWEEP_MAX_RATE_PER_SECOND` with the
  rotation), or their chain reads keep failing
  (`guardian_block_watch_observation_visits_total{outcome="deferred"}`).
- **`guardian_block_watch_walk_requests_total` rising steadily** (alarm
  `<stack>-block-watch-walk-requests`, more than 10 in an hour) —
  something keeps block watch from seeing what blocks do to the guarded
  accounts, and each time it asks for a walk of the fleet: requests made
  during a walk fold into one more walk, so the rotation runs
  continuously (within `GUARDIAN_RELEASE_SWEEP_MAX_RATE_PER_SECOND`).
  The `reason` dimension names the cause: `undecodable_updates` or
  `skipped_malformed_block` mean this server is older than the node's
  protocol (upgrade it); `cursor_jump` / `skipped_unavailable_block`, a
  feed that keeps falling out of reach of the node; `observation_dropped`,
  observations whose chain reads keep failing.
- **`guardian_block_watch_observations_long_waiting` above 0** — accounts
  whose observation has waited about a day for this server's own
  candidate or an open confirmation; `block_watch_observation_waiting`
  names them. A candidate canonicalization cannot settle, or re-checks
  that keep failing, hold the account unjudged.
- **`guardian_release_sweep_rotations_total` not advancing** for twice
  `GUARDIAN_RELEASE_SWEEP_ROTATION_SECONDS` — no replica holds the
  `release_sweep` lease, or the walk keeps failing (see the rotation
  log lines). A rotation always ends slightly after the window, and a
  fleet too large for it at `GUARDIAN_RELEASE_SWEEP_MAX_RATE_PER_SECOND`
  takes longer, so alert on a multiple of the window, not the window.

There are no Terraform-managed dashboards or alarms yet — building these
out remains an open production-hardening item.

## When all else fails

1. Capture the server logs around the failing request (timestamps,
   request IDs, error codes).
2. Capture the client SDK version and the request envelope it built.
3. Compare against Miden directly — if Miden agrees with the client and
   Guardian disagrees, the operator probably has a stale or corrupted
   backend.
4. Open an issue at <https://github.com/OpenZeppelin/guardian/issues>
   with the request ID, error code, and log excerpt.
