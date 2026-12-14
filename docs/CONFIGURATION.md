# Configuration Reference

Every environment variable Guardian honours, in one place.

Use this as a lookup table — pair it with [`LOCAL_DEV.md`](./LOCAL_DEV.md)
for which combinations make sense locally and
[`SERVER_AWS_DEPLOY.md`](./SERVER_AWS_DEPLOY.md) for how the deploy script
sets them in production.

For Terraform variables (everything under `infra/`), see
[`infra/README.md`](../infra/README.md#variables-reference) — those are a
separate surface; the deploy script translates between Terraform vars and
the runtime env vars in this document.

## Conventions

- **Required** means the server will refuse to start if the variable is
  missing in the relevant build/feature combo.
- **Default** is what the server picks when the variable is unset.
- **Build mode** indicates which Cargo feature gate consumes the value.
  Defaults builds are the no-feature filesystem build unless stated.

## Runtime — server identity and storage

| Variable | Default | Build mode | Notes |
|---|---|---|---|
| `DATABASE_URL` | _required_ | `postgres` | Postgres connection string. Server panics at startup if unset under `--features postgres`. TLS verification is controlled by the standard `sslmode`/`sslrootcert` parameters — see [Database TLS](#database-tls). |
| `GUARDIAN_HTTP_LISTEN_PORT` | `3000` | any | Port the HTTP listener (REST API, dashboard) binds inside the server. A value outside 1 to 65535 or malformed fails startup. Not the same as `GUARDIAN_HTTP_PORT`, which the production Compose files use for the host port they publish container port 3000 on. |
| `GUARDIAN_GRPC_LISTEN_PORT` | `50051` | any | Port the gRPC listener binds inside the server. A value outside 1 to 65535 or malformed fails startup. Set it when another local service already uses `50051`, such as the Miden test node's remote prover. Not the same as `GUARDIAN_GRPC_PORT`, the Compose host port for container port 50051. |
| `GUARDIAN_STORAGE_PATH` | `/var/guardian/storage` | filesystem | Path for state + delta blobs. |
| `GUARDIAN_METADATA_PATH` | `/var/guardian/metadata` | filesystem | Path for accounts, auth credentials, network config. Holds `.metadata/accounts.json` (account records) and `.metadata/auth_state.json` (replay-protection timestamps). Back up and restore the two files together: the server refuses to start if `auth_state.json` is missing while migrated accounts exist, because empty replay state would re-accept previously seen requests (see [Troubleshooting](./TROUBLESHOOTING.md#server-fails-to-start)). |
| `GUARDIAN_KEYSTORE_PATH` | `/var/guardian/keystore` | any | Local Falcon/ECDSA key files (ACK signers and per-account creds). |
| `GUARDIAN_DB_POOL_MAX_SIZE` | `16`; `32` when `GUARDIAN_ENV=prod` | `postgres` | Storage backend pool size. |
| `GUARDIAN_METADATA_DB_POOL_MAX_SIZE` | matches storage | `postgres` | Metadata backend pool size; usually leave equal. |
| `GUARDIAN_STARTUP_ACCOUNT_RECOVERY` | `off` | `postgres` | `off`, `dry-run` or `apply`. Checks account records against the Miden network for up to 5 minutes before starting API listeners. `dry-run` logs what it would change and writes nothing. `apply` continues on later startups where it stopped; use it with stop-before-start upgrades and one replica, and Guardian skips it when `GUARDIAN_MAX_REPLICAS` exceeds `1`. In `apply`, if another process holds the recovery lease, or the server cannot confirm it holds it alone, the server exits before opening its listeners. AWS deployments set it through Terraform variable `guardian_startup_account_recovery`, which also lengthens the task health check timings. See [Startup account recovery](./PRODUCTION.md#startup-account-recovery). |
| `GUARDIAN_METADATA_CACHE_MAX_BYTES` | `268435456` (256 MiB) | `postgres` | Memory bound of the per-replica account metadata cache used by read routes. Every read still confirms the copy is current against the database (one indexed lookup of a version the database raises on every metadata update), so the cache never serves stale authorization data; it only saves loading and parsing the row. `0` disables caching. |
| `GUARDIAN_CANONICALIZATION_FAST_PROMOTION_ENABLED` | `true` | any | Enables the additional promotion-only pass for recent candidates. Set to `false` to use only the full canonicalization interval; AWS deployments can set Terraform variable `guardian_canonicalization_fast_promotion_enabled = false`. |
| `GUARDIAN_CANONICALIZATION_MAX_CONCURRENT_ACCOUNTS` | `10`; `50` when `GUARDIAN_ENV=prod` | any | Accounts one canonicalization pass processes in parallel; `1` = fully sequential. Each account holds a DB connection only during its short fenced transactions (the dominant cost is a connectionless chain RPC), so this may exceed `GUARDIAN_DB_POOL_MAX_SIZE`; simultaneous write bursts just queue briefly at the pool. |
| `GUARDIAN_CANONICALIZATION_REBUILD_ADMISSION` | `auto` | any | How many background state reconstructions the canonicalization worker may run at once, out of the process-wide reconstruction slots (half the host's cores) that `push_delta` shares. `auto` takes every slot but one, so background rebuilds never hold every slot and a push only waits behind other pushes (on 8 vCPU and up, concurrent pushes share one slot instead of the several they could take before; measured with one push at a time only): 1 on 2 and 4 vCPU hosts, 3 on 8 vCPU. A number from 1 to 64 sets it, capped at the slots; taking every slot makes pushes wait up to one rebuild. An invalid value stops startup. See `benchmarks/prod-server/results/2026-10-30-rebuild-admission-local.md`. |
| `GUARDIAN_MAX_PENDING_CANDIDATES_PER_ACCOUNT` | `1` | any | Candidate deltas one account may hold in flight at once (issue #17). The default, `1`, is the historical one-in-flight-candidate behavior: while a candidate is pending, every further delta and proposal for the account gets `409 conflict_pending_delta`. A value from `2` to `16` opts in to queueing chained candidates, so the client that pushed the newest candidate can push its next transaction before the previous one canonicalizes: each new delta must build on the newest queued candidate's post-state (or the canonical state when nothing is queued) and carry a higher nonce. A delta or proposal arriving while the queue is full, a delta competing for a base another queued candidate already claimed, a delta or proposal whose nonce does not exceed the newest queued candidate's, and any delta or proposal behind a queued candidate that changes the account's signer set or guardian key get `409 conflict_pending_delta`; a delta building on a state the server does not know gets `400 commitment_mismatch` against the canonical commitment. At every depth, a delta whose nonce is not the one it leaves the account at, and a proposal whose nonce is not the account's next nonce (the newest queued candidate's plus one, or the canonical nonce plus one with nothing queued), get `400 invalid_delta` (issue #518). `/state` serves the canonical state; `GET /state/tail` (gRPC `GetStateTail`, issue #517) serves the queue tail and the queued candidates, so another device or cosigner can build on it (its `accepts_submissions` is false while the queue would refuse anything built on it), and a proposal that names its base (`base_commitment`, sent by both multisig SDKs) is refused with `409` when that base is one a queued candidate already claimed. The multisig SDKs do not import the tail yet, so a cosigner using them is refused until the queue drains, as at depth `1`. Each chained admission, and each `GET /state/tail`, replays the queued payloads onto the canonical state (one delta application per queued candidate), so the depth also bounds per-request reconstruction cost; a value above `16` stops startup. The Miden node accepts a transaction built on another still in its mempool, and evicts the dependents of one it drops. Before raising it, upgrade TypeScript clients to `@openzeppelin/miden-multisig-client` 0.18.1 or later and Rust clients to `miden-multisig-client` 0.19.0 or later. TypeScript 0.18.0 and earlier execute a proposal whatever state GUARDIAN pinned it to, so a queue can admit an execution behind a candidate while its transaction lands on an older state, leaving GUARDIAN behind the chain for that account, and they label proposals with a timestamp by default, which the server refuses at every depth since 0.19.0 (issue #518). Rust 0.18.3 and earlier execute a proposal on the client's own state whatever state GUARDIAN pinned it to, so its transaction can land on a state its signers did not approve it for. Newer releases of both SDKs refuse to execute a proposal pinned to a state the client does not hold, and both label proposals with the account's next nonce. A Guardian execution does not join the queue, at any depth: requesting one while any candidate is queued gets `409 conflict_pending_delta`, and while an execution holds the account every delta push gets `GUARDIAN_EXECUTION_CONFLICT` (proposals can still be created). AWS deployments set it through Terraform variable `guardian_max_pending_candidates_per_account`. |
| `GUARDIAN_CANONICALIZATION_RETAINED_TTL_SECONDS` | `86400` | any | How long a give-up candidate is kept as `retained` for background reconciliation; `0` disables retention (historical delete-on-give-up). The same TTL bounds the `superseded_deltas` archive: a retained or client-abandoned row replaced by a resubmission at its nonce stays recoverable for the TTL counted from the supersede, so a row can be kept up to about twice the TTL after it was parked. `0` also disables the archive: a superseded row is deleted. The archive also takes a parked row that a Guardian execution replaces at its nonce, so reconciliation restores it if its transaction lands instead. |
| `GUARDIAN_CANONICALIZATION_RECONCILE_INTERVAL_SECONDS` | `60` | any | Cadence of the reconcile pass over retained deltas. |
| `GUARDIAN_RELEASE_SWEEP_ENABLED` | `true` | any | Runs the chain-driven release sweep (issue #434), a background task that walks every unreleased Miden account against the chain and releases those whose guardian switch never reached this server (offline switches, failed pushes, a network-dead old operator). A switch is recognised either through a pending proposal (any label) or an unpromoted switch delta whose post-state the chain reached, at the head or in the account's transaction history (works for private accounts, even after they transacted again), or, for public accounts, through the guardian key in the account's published on-chain storage. It also writes a push-path release whose own write failed. A key counts as a switch only when it is neither this server's nor the one the account was stored with, so a server restarted under a different ack key releases nothing. Set to `false` to turn the walk off. Block watch follows this switch unless `GUARDIAN_BLOCK_WATCH_ENABLED` is set, so `false` alone still leaves release detection to the push path, as before block watch existed; with `GUARDIAN_BLOCK_WATCH_ENABLED=true` block watch keeps detecting switches from the block feed with the walk off. Once block watch is healthy the walk is only a safety net; raise `GUARDIAN_RELEASE_SWEEP_ROTATION_SECONDS` (for example to `604800`, weekly) rather than turning it off. All `GUARDIAN_RELEASE_SWEEP_*` values are trimmed; one that does not parse, or lies outside the range given for it, stops startup. AWS deployments set the switch, the rotation and the rate through Terraform variables `guardian_release_sweep_enabled`, `guardian_release_sweep_rotation_seconds` and `guardian_release_sweep_max_rate_per_second`. |
| `GUARDIAN_RELEASE_SWEEP_ROTATION_SECONDS` | `21600` (6 h) | any | Target time for one full walk of the fleet: every eligible account is visited once per rotation, with the visits spread evenly over the window. A switch executed through a proposal pending on this server is released within one rotation. 1 to 2592000 (30 days). |
| `GUARDIAN_RELEASE_SWEEP_MAX_RATE_PER_SECOND` | `10` | any | Upper bound on account visits per second, rotation, confirmation re-checks and block watch observations together, i.e. the sweep's share of chain-node RPC capacity. A visit is one `GetAccount`; only for an account whose chain state moved past the stored one it adds a storage read and, per candidate that moves the guardian key away, a chain-tip read and at least one `SyncTransactions` page. A walk is spread over the rotation, so the cap only binds once the fleet exceeds rate times rotation (216,000 accounts at the defaults); a warning is logged at rotation start when the cap leaves less than twice the fleet's need. A fleet too large to cover in one rotation at this rate simply takes longer. 1 to 1000. |
| `GUARDIAN_RELEASE_SWEEP_PAGE_SIZE` | `100` | any | Accounts fetched from the metadata store per listing page during the walk. A batching detail only: the walk's cursor advances per visited account, never per page. 1 to 10000. |
| `GUARDIAN_RELEASE_SWEEP_RECHECK_SECONDS` | `60` | any | Delay between confirmation re-checks of an account whose published storage showed a foreign guardian key. Re-checks share the rotation's pacing, so they never raise the visit rate. Also the first retry delay of a block watch observation whose visit could not check the account, and of the accounts a walk block watch asked for could not check (both double per attempt, at most 1 h; that walk stays owed until each of its accounts is checked). 1 to 86400. |
| `GUARDIAN_RELEASE_SWEEP_CONFIRMATIONS` | `2` | any | Observations of the same foreign guardian key in published storage, each at a strictly later block, required before releasing on that evidence (the rotation visit is the first, re-checks follow). A read of a state older than the stored one never counts. A pending proposal or unpromoted delta whose post-state is found on chain is proof and releases at once. 1 to 100. |
| `GUARDIAN_BLOCK_WATCH_ENABLED` | follows `GUARDIAN_RELEASE_SWEEP_ENABLED` (`true`) | any | Runs block watch (issue #585): the release sweep's lease holder consumes the node's committed blocks and hands every guarded account that moved to a state this server does not hold to the release sweep's detectors, so a switch is detected within blocks instead of within one rotation, at a node cost that does not grow with the fleet. A block is never evidence by itself; the detectors still prove the switch. Set to `false` to leave detection to the rotation and the push path. Unset, it follows `GUARDIAN_RELEASE_SWEEP_ENABLED`, so a deployment that turned the release sweep off keeps both off; set it to `true` to run block watch with the walk turned off. The cursor records the chain's genesis commitment: on a reset network (devnet) block watch starts over at the new tip and requests one walk. All `GUARDIAN_BLOCK_WATCH_*` values are trimmed; one that does not parse, or lies outside the range given for it, stops startup. AWS deployments set the switch and the transport through Terraform variables `guardian_block_watch_enabled` and `guardian_block_watch_transport`. |
| `GUARDIAN_BLOCK_WATCH_TRANSPORT` | `auto` | any | How blocks are read. `auto`: the node's `BlockSubscription` stream, falling back to `GetBlockByNumber` polling when the stream is unavailable (`UNIMPLEMENTED` or refused), closed for lag (`RESOURCE_EXHAUSTED`) or failing repeatedly, and trying the stream again after a cooldown. `stream`: the stream only (reconnects, never polls). `poll`: polling only. A public RPC endpoint shares 10 subscription slots per node instance with everyone; a dedicated node is recommended for production. |
| `GUARDIAN_BLOCK_WATCH_POLL_SECONDS` | `3` | any | Chain-tip read interval of the polling transport once caught up (Miden commits a block every 3 s); behind the tip, blocks are read at `GUARDIAN_BLOCK_WATCH_POLL_MAX_RATE_PER_SECOND`. 1 to 300, and less than `GUARDIAN_BLOCK_WATCH_STALL_SECONDS`. |
| `GUARDIAN_BLOCK_WATCH_POLL_MAX_RATE_PER_SECOND` | `10` | any | Most blocks the polling transport reads per second while behind the tip (a replay after downtime or a lease failover, up to `GUARDIAN_BLOCK_WATCH_MAX_CATCHUP_BLOCKS`), each one `GetBlockByNumber` and one cursor write. Block watch polls when the node refused or banned the stream, so the replay is spread out instead of sent as fast as the node answers. Any rate above one block per 3 s catches up; at 10 a full 10,000-block catch-up takes about 17 minutes. The stream replays at the node's own pace. 1 to 1000. |
| `GUARDIAN_BLOCK_WATCH_STALL_SECONDS` | `60` | any | No block for this long triggers a chain-tip read; a tip past the last processed block means the source stalled, and it is reopened. An idle chain is not a stall. 5 to 3600. |
| `GUARDIAN_BLOCK_WATCH_MAX_CATCHUP_BLOCKS` | `10000` | any | Largest gap between the last processed block and the chain tip that is replayed when block watch (re)starts (10,000 blocks is about 8 h). A larger gap, no cursor yet (the first start), or a block the node no longer serves starts at the tip instead and requests one walk of the release sweep rotation to cover the skipped blocks, even when the rotation is disabled. The request is recorded until that walk completes, so a lease failover or a restart still runs it. `0` always starts at the tip. 0 to 1000000. |
| `GUARDIAN_BLOCK_WATCH_BAN_COOLDOWN_SECONDS` | `600` | any | After the node closed the stream as too slow or had no subscription slot (`RESOURCE_EXHAUSTED`; the node then refuses the caller for 10 minutes), how long block watch polls before trying the stream again. Keep it at or above the node's ban. 1 to 86400. |
| `GUARDIAN_BLOCK_WATCH_STREAM_RETRY_SECONDS` | `600` | any | How long block watch polls after the stream was unavailable (`UNIMPLEMENTED`, `PERMISSION_DENIED`, `UNAUTHENTICATED`, or five failures in a row) before trying it again. 1 to 86400. |
| `GUARDIAN_BLOCK_WATCH_MAX_ATTEMPTS` | `20` | any | Visits of one observation that end without checking the account (a chain read failed or came from before the observed block, the stored state moved) before it is dropped with a warning (`block_watch_observation_dropped`), once one walk of the release sweep rotation is recorded to cover the account. A visit that waits, while this server's own candidate is in flight or a foreign guardian key it found awaits confirmation, spends no attempt and comes back after `GUARDIAN_RELEASE_SWEEP_RECHECK_SECONDS`. 1 to 1000. |
| `GUARDIAN_SERVER_FEATURES` | _build-time_ | deploy script | Comma list (`postgres`, `evm`) the deploy script compiles in; it defaults to `postgres`. Guardian execution is not a feature: it is always built in, and off until `GUARDIAN_TX_PROVER_URL` is set. Not read at runtime — controls how the image is built. |

Canonicalization settings apply as follows:

| Setting | Full pass | Fast promotion |
|---|---|---|
| `check_interval_seconds` | Sets the full-pass cadence. | Stops new fast work when the next full pass is due. |
| `fast_promotion_enabled` | No effect. | Enables or disables the pass. |
| `fast_promotion_interval_seconds` | No effect. | Sets its cadence and admission window. Work already in flight may finish after the deadline. |
| `fast_promotion_window_seconds` | No effect. | Limits eligibility to recently created candidates. |
| `max_retries` | Controls when repeated verification failures discard a candidate. | Not read or modified. |
| `submission_grace_period_seconds` | Defers retry consumption for young candidates. | Not read or modified. |
| `divergence_confirmations` | Controls confirmed-divergence discard decisions. | Not read or modified. |
| `max_concurrent_accounts` | Bounds concurrent accounts. | Bounds concurrent accounts. Candidates remain sequential within each account. |

Fast promotion is promotion-only: a miss, absent account, RPC failure, invalid
claim, or reconstruction mismatch does not change candidate status, retry count,
or divergence count. The full pass remains responsible for every retry, defer,
divergence, and discard decision.

### Database TLS

TLS behavior is driven entirely by the standard libpq parameters in
`DATABASE_URL`; there is no Guardian-specific TLS env var. To migrate a deployed
AWS stack to verified TLS, see
[`runbooks/enable-db-tls.md`](./runbooks/enable-db-tls.md). The same parameters
govern both the synchronous startup-migration connection and the asynchronous
runtime pools, so they always behave identically.

| `sslmode` | `sslrootcert` | Behavior |
|---|---|---|
| _omitted_ / `disable` | _(any)_ | Plaintext, no TLS. |
| `require` | _(none)_ | Encrypted, certificate **not** verified. |
| `require` | `<path>` | Encrypted + certificate chain verified (promoted to `verify-ca`, matching libpq). |
| `verify-ca` | `<path>` | Encrypted + chain verified (hostname not checked). |
| `verify-full` | `<path>` | Encrypted + chain **and** hostname verified. Recommended for managed providers. |

- `sslrootcert=<path>` points at a PEM CA bundle file the server can read; the
  whole bundle must parse (a malformed entry fails startup). It may contain
  multiple roots.
- Verifying modes **fail closed**: a missing/unreadable/empty CA bundle, an
  unknown `sslmode`, `allow`/`prefer` (which permit plaintext fallback), or
  `sslrootcert=system` (unsupported — needs libpq ≥16) all abort startup with an
  actionable error rather than connecting insecurely.
- Hostname matching under `verify-full` is strict SAN-based; certificates without
  a matching Subject Alternative Name (including Common-Name-only certs) are
  rejected.

Per-provider examples:

```text
# AWS RDS (managed; recommended). Mount a combined bundle of the Amazon RDS CA
# roots AND the Amazon Trust Services roots — the RDS Proxy presents an ACM
# certificate chaining to Amazon Trust Services, a direct instance chains to the
# RDS CA roots.
DATABASE_URL=postgres://USER:PW@HOST:5432/guardian?sslmode=verify-full&sslrootcert=/etc/guardian/tls/rds-combined-ca.pem

# Another managed provider (GCP Cloud SQL / Azure / Supabase / Neon …)
DATABASE_URL=postgres://USER:PW@HOST:5432/guardian?sslmode=verify-full&sslrootcert=/etc/guardian/tls/provider-ca.pem

# Local docker compose (no TLS)
DATABASE_URL=postgres://guardian:guardian@localhost:5432/guardian
```

## Runtime — ACK signing and network

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_ENV` | _unset_ | Deployment stage. `prod` turns on the [prod-stage startup guards](#prod-stage-startup-guards--ha-behavior), switches the runtime defaults to the production profile (rate limits `200`/`5000`, pool size `32`, canonicalization concurrency `50`, `json` logs; an explicitly set variable always wins), and selects AWS Secrets Manager as the **default** ACK secret source. Anything else (or unset) keeps the development defaults and ephemeral filesystem ACK keys, regenerated each restart. Override the ACK source explicitly with `GUARDIAN_ACK_SECRET_PROVIDER` (below), e.g. `file` for a stable identity without AWS. |
| `AWS_REGION` | _unset_ | **Required** whenever an AWS-backed source is selected: the default `aws` ACK provider under `GUARDIAN_ENV=prod`, `GUARDIAN_ACK_ECDSA_BACKEND=aws-kms`, `GUARDIAN_STORAGE_ENCRYPTION_KEY_SECRET_ID`, or `GUARDIAN_OPERATOR_PUBLIC_KEYS_SECRET_ID`. Not needed on the no-AWS path (`GUARDIAN_ACK_SECRET_PROVIDER=file` with file-backed keys), even in prod. |
| `GUARDIAN_ALLOWED_ACCOUNT_SCHEMES` | unset (`falcon,ecdsa`) | Comma-separated signature schemes that **new** accounts may register with: `falcon`, `ecdsa`, case-insensitive. A `/configure` for a new account that uses any other scheme, for a cosigner or for the GUARDIAN, is rejected with stable code `signature_scheme_not_allowed` (HTTP 403, gRPC `PERMISSION_DENIED`; `meta.scheme` and `meta.allowed_schemes` name the rejected scheme and the accepted set). Accounts already configured on **this** Guardian keep the schemes they use: every later request is verified with the scheme stored for its signer, so re-configuring a known Falcon account still works with `ecdsa` alone. A reconfiguration that adds a scheme the stored account does not use yet (switching a known ECDSA account to Falcon, or adding a Falcon cosigner to it) is held to the policy like a new account, even when the submitted state already holds that cosigner on chain; once canonicalization has synced such an on-chain change, the account uses the scheme and re-onboarding under it is open. The gate applies to `/configure` only: when an existing account's signer set changes on chain, Guardian follows it, so a cosigner of an excluded scheme that the account adds that way can authenticate. The one exception is an account whose first `/configure` failed after it was registered but before its state was stored: its retry finishes the creation and is held to the policy like a new account. An on-chain Falcon account that is *not* in the metadata (re-onboarding after a metadata restore, or a `SwitchGuardian` from another Guardian) counts as new and is rejected; allow `falcon,ecdsa` for the duration of such a migration. Both ACK signers stay loaded regardless. Unset or blank allows every scheme; a value naming an unknown scheme fails startup. The check runs before signature verification so a rejected registration costs no chain call; the only information it reveals to an unauthenticated caller is the policy itself (`meta.allowed_schemes`), whether an account id is already registered here, and, for a registered account, whether it already uses a scheme the request declares. The startup banner reports the set as `account_schemes` on the `ack signers` line. New production deployments should set `ecdsa` ([Falcon is second-class](./PRODUCTION.md#account-signature-scheme)). |
| `GUARDIAN_NETWORK_TYPE` | _none — **required**_ | Miden network identifier: `MidenLocal` (`local`), `MidenDevnet` (`devnet`), `MidenTestnet` (`testnet`), `MidenCedar` (`cedar`; addresses use the `mm` prefix, today the same as mainnet's), `MidenMainnet` (`mainnet`); case-insensitive. Pins the network *identity* (bech32 address prefixes, dashboard rendering) and the default Miden RPC endpoint. The server refuses to start when it is unset or unrecognized — there is no fallback network. |
| `GUARDIAN_MIDEN_RPC_ENDPOINT` | per-network default | Overrides the Miden node RPC endpoint (self-hosted node, private RPC, sidecar container) without changing network identity. Must be an origin-only `http(s)` URL (`scheme://host[:port]`); userinfo, non-root paths, queries, and fragments are rejected because tonic does not send them as authentication. An invalid value fails startup. Startup logs the validated origin. Combining an override with `MidenDevnet`/`MidenTestnet`/`MidenCedar`/`MidenMainnet` logs a warning (legitimate for a mirror). A configured endpoint never falls back to the network default. |
| `GUARDIAN_MIDEN_RPC_TIMEOUT_MS` | `10000` | Per-request deadline on the node channel (the same 10s default every Miden RPC surface uses). Block watch's long-lived block stream has no deadline, but the node must answer the subscription within this long or block watch opens it again (`reason=timeout`). Positive integer; `0` or a malformed value fails startup. |
| `GUARDIAN_MIDEN_RPC_MAX_ATTEMPTS` | `1` (retries off) | Attempt budget for eligible idempotent node reads **outside canonicalization**. Canonicalization performs exactly one node read per observation regardless of this value — transient failures there are recovered by the next scheduled pass, so raising this budget never makes a canonicalization pass hold its lease longer. Transaction submission is never retried regardless of this value. Endpoint failover is not currently implemented. Retry activity is visible as `guardian_miden_rpc_retries_total` (never incremented by canonicalization reads). |

> **Upgrade note:** this release reduces the default Miden RPC deadline from 30
> seconds to 10 seconds for existing deployments. The deadline is applied at
> the channel level, so it caps submissions as well as reads even though
> submissions remain single-attempt. Set `GUARDIAN_MIDEN_RPC_TIMEOUT_MS=30000`
> to retain the previous deadline.

ACK secret IDs are configurable. The server reads two env vars at startup
and falls back to fixed defaults when they're unset
([`crates/server/src/ack/secrets_manager.rs:10-13`](../crates/server/src/ack/secrets_manager.rs#L10)):

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_ACK_FALCON_SECRET_ID` | `guardian-prod/server/ack-falcon-secret-key` | Secrets Manager name/ARN for the Falcon ACK secret key. |
| `GUARDIAN_ACK_ECDSA_SECRET_ID` | `guardian-prod/server/ack-ecdsa-secret-key` | Secrets Manager name/ARN for the ECDSA ACK secret key. Used only when the ECDSA backend is `in-memory`. |

### ACK secret provider (stable identity without AWS)

Outside prod the default (`GUARDIAN_ACK_SECRET_PROVIDER=none`) generates a fresh
ACK keypair on every restart, which changes the Guardian's on-chain ack-key
commitment and freezes accounts that pinned the old one. Set the provider to
`file` to load fixed keys from local files instead — a stable identity without
AWS Secrets Manager. Each file holds the hex string emitted by `ack-keygen` (shipped in the image as `/app/ack-keygen`; `--out-dir` writes both files directly)
(identical to what Secrets Manager stores). See the
[Secrets runbook](./runbooks/secrets.md#self-hosted-stable-identity-without-aws).

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_ACK_SECRET_PROVIDER` | `aws` when `GUARDIAN_ENV=prod`, else `none` | Source of the ACK signing keys: `aws` (Secrets Manager), `file` (local files), or `none` (ephemeral, dev only). An unrecognized value fails startup; `none` is rejected when `GUARDIAN_ENV=prod`. |
| `GUARDIAN_ACK_FALCON_SECRET_PATH` | _unset_ | **Required** when `GUARDIAN_ACK_SECRET_PROVIDER=file`. Path to a file holding the hex-encoded Falcon ACK secret key. On Unix the file must be owner-only (mode `0600`) or startup fails. |
| `GUARDIAN_ACK_ECDSA_SECRET_PATH` | _unset_ | **Required** when `GUARDIAN_ACK_SECRET_PROVIDER=file`, **unless** `GUARDIAN_ACK_ECDSA_BACKEND=aws-kms` (then the ECDSA key comes from KMS and this file is never read). Path to the hex-encoded ECDSA ACK secret key; same `0600` requirement. |

### Storage encryption at rest

Application-layer encryption of the sensitive stored payloads (account state,
delta and proposal payloads, and each delta's dashboard metadata). It is
**opt-in by key-source presence**: configure a key and the server encrypts;
configure none and it stores plaintext exactly as before. Routing/index fields
(account id, nonce, commitments, status, timestamps) always stay plaintext,
including each stored state's nonce, which reveals the account's transaction
count.

**Which variable do I set?** Choose **one key source**: the direct key for
local work, the key-document file for self-managed deployments without Secrets
Manager, or the Secrets Manager secret where AWS is available. The file and
the secret hold the same `{active, keys}` document, so both support multi-key
rotation. You never set more than one (doing so is a startup error).
`GUARDIAN_STORAGE_ENCRYPTION_KEY_ID` is **not** a key: it is an optional label,
and most users leave it unset.

**Key sources** (set exactly one; presence is what turns encryption on):

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_STORAGE_ENCRYPTION_KEY` | _unset_ | **Direct key source.** The actual 32-byte key, base64-encoded (`openssl rand -base64 32`). Single key: no multi-key rotation reads, and it lives in the process environment. For local development; self-managed production should prefer the key-document file below. |
| `GUARDIAN_STORAGE_ENCRYPTION_KEY_FILE` | _unset_ | **Key-document file source.** Path to a file holding the structured `{ "active": kid, "keys": { kid: base64-32-bytes } }` document (one or more keys), read once at startup. The file must be owner-only (`0600`; a Kubernetes secret mount needs `defaultMode: 0400`) or startup fails, as for the ACK key files. This is the self-managed counterpart of the Secrets Manager source, with the same rotation procedure (see the [production guide](./guides/production/README.md#track-b-self-managed-docker-image-no-aws)). |
| `GUARDIAN_STORAGE_ENCRYPTION_KEY_SECRET_ID` | _unset_ | **Secrets Manager key source.** AWS Secrets Manager name/ARN of a secret holding a structured `{ "active": kid, "keys": { kid: base64-32-bytes } }` document (one or more keys). Reuses `AWS_REGION`. |

**Optional label:**

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_STORAGE_ENCRYPTION_KEY_ID` | `k1` | Only used with the direct key source. Sets the key id (`kid`) recorded on each encrypted record so the key can be identified later. The default is fine for almost everyone: leave it unset unless you specifically need the dev key's id to match an id used elsewhere. (With a key document, from the file or from Secrets Manager, the ids come from its `keys`/`active` fields instead, so this variable is ignored.) |

Every encrypted record stores the `kid` of the key that wrote it, and on read the
key is resolved by that id. This is what lets a key document (in Secrets
Manager or in a mounted file) hold several keys and rotate them (add a new key,
repoint `active`, keep the old key so existing records still decrypt). The
direct key source holds a single key, so it cannot do multi-key rotation reads.

Rules: configure **exactly one** key source (more than one set → startup error). When a key
source is set the server validates it at startup and fails fast on a
missing/malformed/wrong-length key — it never silently falls back to plaintext.
Encryption is fixed for a populated store: the server records a marker on the
first encrypted write and refuses to mix plaintext and ciphertext, so enable it
against an empty store (e.g. after the Miden 0.16 reset, see
[`MIDEN_COMPATIBILITY.md`](./MIDEN_COMPATIBILITY.md#data-resets)). Switching an existing
store requires an explicit re-encryption migration (not yet provided).

Delta metadata (the activity summary the dashboard reads) is stored as its own
envelope in the `metadata` column of every delta written with a key source
set. A sealed value that does not open is logged as an error and left out; the
delta is still served. On Postgres, a server from an earlier release reads a
sealed value as absent, so its dashboard shows those deltas without a summary,
and a delta it restores from the superseded archive is stored without one;
nothing else is affected. The filesystem backend (development only) has no
such fallback: an earlier release cannot read a delta file whose metadata is
sealed.

### Hosted ECDSA signer backend

The ECDSA ACK signer can keep its private key outside the process in a hosted
backend. Falcon is unaffected and always uses the in-memory path.

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_ACK_ECDSA_BACKEND` | `in-memory` | `in-memory` (filesystem keystore, or Secrets Manager when `GUARDIAN_ENV=prod`) or `aws-kms`. An unrecognized value fails startup listing the supported values. |
| `GUARDIAN_ACK_ECDSA_KMS_KEY_ID` | _unset_ | **Required** when `GUARDIAN_ACK_ECDSA_BACKEND=aws-kms`. KMS key id, ARN, or alias. The key must be `ECC_SECG_P256K1` with usage `SIGN_VERIFY`. |

With `aws-kms`, the server holds only the key handle; the private key never enters
the process. At startup it fetches the public key, validates the key spec, and
performs a sign probe to confirm `kms:Sign` permission — failing fast otherwise.
The ECDSA secret in Secrets Manager (`GUARDIAN_ACK_ECDSA_SECRET_ID`) is **not**
read on this path. Credentials resolve through the standard AWS chain (the ECS
task role in production); required IAM is `kms:GetPublicKey` and `kms:Sign` on the
key.

> Switching an existing deployment from `in-memory` to `aws-kms` means a new
> keypair, hence a new ECDSA `pubkey`/`commitment`. Re-establish downstream trust
> accordingly.

> **`_SECRET_ID` (runtime) vs `_SECRET_NAME` (deploy-side):** the server
> reads `GUARDIAN_ACK_*_SECRET_ID` at startup, but you typically don't
> set these by hand. The deploy script accepts
> `GUARDIAN_ACK_*_SECRET_NAME` (see the [Deploy script
> section](#deploy-script-scriptsaws-deploysh) below), passes it into
> Terraform as `guardian_ack_*_secret_name`, and Terraform sets the
> matching `_SECRET_ID` env var on the ECS task. Same value, three
> places — see the [Secrets runbook](./runbooks/secrets.md#ack-signing-keys)
> for the full override chain.

In the reference AWS deploy, Terraform sets both `_SECRET_ID` env vars on
the ECS task to `${stack_name}/server/ack-{falcon,ecdsa}-secret-key` so
multi-stack deployments get scoped IDs.

## Runtime — request safety

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_RATE_LIMIT_ENABLED` | `true` | Master kill-switch for rate limiting on **both** transports (HTTP and gRPC; there is no per-transport toggle). Set `false` only in test environments. Client identity for keying comes from the ingress (rightmost `X-Forwarded-For` entry, then `X-Real-IP`, then the socket peer); deployments not behind the reference ALB must forward the client address on both listeners, strip any client-supplied `X-Forwarded-For` if they identify callers with `X-Real-IP`, and restrict direct access to the server ports; see [PRODUCTION.md](./PRODUCTION.md#running-behind-your-own-ingress-non-aws). |
| `GUARDIAN_RATE_BURST_PER_SEC` | `10`; `200` when `GUARDIAN_ENV=prod` | Requests allowed in any one-second window, keyed per IP **and** endpoint, where the endpoint is the HTTP path or the gRPC method. Both transports are metered from one store, but because their endpoint names differ, a burst bucket is never shared across transports. |
| `GUARDIAN_RATE_PER_MIN` | `60`; `5000` when `GUARDIAN_ENV=prod` | Sustained rate, keyed per IP only, so HTTP and gRPC calls from one client draw on the same allowance. This is the cross-transport limit: deployments sized for HTTP-only traffic should re-check it, since gRPC traffic (the Rust SDK's default transport) counts against it since the transport-bypass fix. |
| `GUARDIAN_MAX_REPLICAS` | `1` (code default); greater of desired count and autoscaling max when enabled, or desired count otherwise, set by Terraform | Per-replica rate-limit divisor used by global HTTP+gRPC and dashboard per-commitment limits. Each replica enforces `global / GUARDIAN_MAX_REPLICAS`, keeping the aggregate at or below the configured limit through steady-state autoscaling. During a rolling deployment the temporary aggregate may rise by up to `deployment_maximum_percent / 100` (2× by default). Drives rate-limiting only — coordination mode is backend-derived. Running below the steady-state maximum over-throttles; HTTP keep-alive can pin a client to one replica. An override is clamped up to steady-state capacity by Terraform. Must be a positive integer when set: an invalid value **fails startup in prod** and is treated as `1` with a warning elsewhere. See [`runbooks/horizontal-scaling.md`](./runbooks/horizontal-scaling.md). |
| `GUARDIAN_DASHBOARD_COMMITMENT_RATE_BURST_PER_SEC` | `6` | Fleet-wide dashboard challenge and verification burst budget for one operator commitment. Divided by `GUARDIAN_MAX_REPLICAS` and clamped to at least 1 per replica. A custom value below the divisor can therefore exceed its nominal fleet-wide budget. |
| `GUARDIAN_DASHBOARD_COMMITMENT_RATE_PER_MIN` | `30` | Fleet-wide dashboard challenge and verification sustained budget for one operator commitment. Divided by `GUARDIAN_MAX_REPLICAS` and clamped to at least 1 per replica. A custom value below the divisor can therefore exceed its nominal fleet-wide budget. |
| `GUARDIAN_MAX_REQUEST_BYTES` | `1048576` (1 MB) | Reject request bodies larger than this. |
| `GUARDIAN_MAX_PENDING_PROPOSALS_PER_ACCOUNT` | `20` | Account-level cap; hitting it returns `pending_proposals_limit`. |
| `GUARDIAN_CORS_ALLOWED_ORIGINS` | _unset_ | Comma-separated explicit origins. **Unset → permissive `Any` origin / `Any` methods / `Any` headers, credentials disabled** (suitable for local dev). **Set → strict allowlist with `allow_credentials(true)`** (required for production browser clients). |

## Runtime — Guardian execution

Guardian can prove and submit a threshold-met proposal itself when its cosigners ask it to. The
capability is built into every binary and exists only when all of these hold:
`GUARDIAN_TX_PROVER_URL` is set, `GUARDIAN_PROVING_ENABLED` is not `false`, and canonicalization
is on. A server that is missing any of them refuses every execution request with
`GUARDIAN_PROVING_UNAVAILABLE`, and says why at startup. It warns when a prover is configured
but `GUARDIAN_PROVING_ENABLED=false` keeps execution off. Execution enabled with
canonicalization off refuses to start.

The public `GET /status` (and `GET /`) reports the same decision as
`"execution": {"enabled": true}` or `"execution": {"enabled": false, "reason": "..."}`, with the
reason one of `prover_not_configured`, `disabled` or `canonicalization_disabled`. It reflects
configuration only: it does not show whether the prover is reachable, and it never includes the
prover URL.

| Variable | Default | Effect |
|---|---|---|
| `GUARDIAN_TX_PROVER_URL` | _unset_ | Remote transaction prover. Unset, the server offers no execution. The public ones are `https://tx-prover.testnet.miden.io` and `https://tx-prover.devnet.miden.io`. Must be an `http` or `https` URL with a host and no userinfo (`user:pass@`) or query string, or the server refuses to start, as with `GUARDIAN_MIDEN_RPC_ENDPOINT`; the error never repeats the URL. Setting it is an explicit choice, never defaulted from `GUARDIAN_NETWORK_TYPE`, since the prover sees full transaction inputs. A public prover run for a different network than `GUARDIAN_NETWORK_TYPE` logs a startup warning: a prover is bound to a protocol version, so it works only while both networks run a compatible one. The prover must be trusted: see below. |
| `GUARDIAN_TX_PROVER_TIMEOUT_SECS` | `300` | Per-attempt proving deadline. Set it explicitly: the underlying client's own default is 10 s, too short for a real proof. |
| `GUARDIAN_TX_PROVER_MAX_CONCURRENT` | _unset_ | Optional limit on the proofs one server process has at the prover at once. Unset, proofs are bounded only by `GUARDIAN_EXECUTION_MAX_CONCURRENT`. Set it when the prover is shared or small: a prover times out when overloaded, and the public testnet prover failed most proofs at 16 concurrent writers. The slot is held only for the prover call, not while an attempt reads the chain, executes locally, backs off between prover retries or submits, so a limit costs nothing while the prover keeps up. Per process: the prover sees up to this many times the number of tasks. Must be a positive integer when set. |
| `GUARDIAN_PROVING_ENABLED` | `true` | Kill switch. `false` refuses every execution request without contacting the prover. |
| `GUARDIAN_MAX_PROPOSAL_REQUEST_BYTES` | `262144` (256 KiB) | Largest decoded transaction request one proposal may store. Over it, creation is refused with `GUARDIAN_PROPOSAL_REQUEST_TOO_LARGE`. |
| `GUARDIAN_MAX_ACCOUNT_REQUEST_BYTES` | `4194304` (4 MiB) | Total decoded request bytes the account's viable proposals may hold, checked atomically with insertion. Over it, creation is refused with `GUARDIAN_ACCOUNT_REQUEST_CAPACITY_EXCEEDED`. Proposals on a superseded base do not count. |
| `GUARDIAN_EXECUTION_LEASE_SECS` | `120` | Execution lease length. A worker renews it every third of this; a lease that lapses before the no-retry boundary fails the attempt (`GUARDIAN_EXECUTION_LEASE_EXPIRED`), and after it hands the attempt to reconciliation. At most `3600`. A renewal that fails for a transient reason is retried every second until the lease would lapse. |
| `GUARDIAN_EXECUTION_MAX_CONCURRENT` | `64` | Safety bound on memory: the most executions one server process holds at once, each counted from acceptance until its worker has submitted the transaction or failed. Each holds its account, chain view and proving inputs, and when `GUARDIAN_TX_PROVER_MAX_CONCURRENT` is set, the ones beyond it wait in memory for a proof slot. It is not a throughput setting. A request arriving at the bound is refused at once with `GUARDIAN_EXECUTION_BUSY` (409, gRPC `Aborted`, retryable) and reserves nothing; each such refusal increments `guardian_execution_capacity_refusals_total`. Must be a positive integer: `0` or a malformed value refuses startup. Per process. Raise it only with the task's memory. |
| `GUARDIAN_EXECUTION_RECONCILE_INTERVAL_SECS` | `30` | How often reconciliation looks at executions whose worker is gone. Must be below `GUARDIAN_EXECUTION_LEASE_SECS`, or the server refuses to start. Reconciliation runs whenever canonicalization does, including with execution switched off, so turning `GUARDIAN_PROVING_ENABLED` off still settles executions already in flight. |
| `GUARDIAN_EXECUTION_EXPIRATION_HORIZON_BLOCKS` | `512` | The furthest past its reference block a proven transaction may expire and still be submitted: an upper bound Guardian enforces, not the window it waits. At least `256`, the transaction expiration every built-in Guardian-executable proposal scripts. The transaction sets its own window, and it can only be lowered: a fee faucet with a transfer policy caps every fee-paying transaction at its reference block plus 20 (`miden::standards::expiration::apply_default`), which devnet's fee faucet does. That 20-block window, about one minute, is the real budget for proving plus sending there, and a slow prover can exhaust it (`GUARDIAN_EXECUTION_EXPIRATION_REACHED`, `meta.bound: "transaction"`). A custom request that scripts no expiration and pays no capping faucet expires at its approval window (28,800 blocks by default) and is refused with `GUARDIAN_EXECUTION_EXPIRATION_BEYOND_HORIZON` under this default: custom producers must script the 256-block delta. |
| `GUARDIAN_EXECUTION_RECORD_RETENTION_DAYS` | `30` | How long a finished execution attempt (its reservation, submission evidence and outcome) is kept after it resolved. A sweep on every replica deletes, once a day starting a few minutes after startup, the finished attempts older than this whose proposal is gone or that a newer attempt of the same proposal supersedes; it never touches an active attempt or the newest attempt of a proposal that still exists. Only attempts of a deleted proposal lose their last record, so a status read after a sweep gets `proposal_not_found`; `GUARDIAN_EXECUTION_NOT_FOUND` means the proposal exists but was never executed. `0` keeps records forever and disables the sweep. Any other value below `2` refuses startup, so records outlive the approval window (28,800 blocks, about one day, by default). Each run counts what it deleted in `guardian_execution_records_pruned_total`. The sweep runs whenever reconciliation does. |
| `GUARDIAN_EXECUTION_MAX_TXS_PER_BATCH` | `1` | **Experimental.** The most Guardian-proved transactions one submission carries. `1` sends each transaction alone. Above `1`, transactions of different accounts that cross the no-retry boundary within `GUARDIAN_EXECUTION_BATCH_WINDOW_MS` of each other are proved together as one batch and sent with the node's `SubmitProvenTxBatch`, which commits them in one block or not at all; a batch that fills up leaves at once. At most `4`, the node's own `max_txs_per_batch` by default on node 0.18: the node refuses a larger batch. Nothing about an execution's outcome changes: each transaction is still the one its boundary commit recorded and is still resolved from its own account's chain state. A transaction joins a batch only with the window plus 35 s of its send window left: at least 5 s for the build, at least 15 s for the batch send, and 15 s kept back for its own send should the node refuse the batch. With less, it is sent alone at once. When the node refuses a batch, whatever for, none of its transactions is in flight, so Guardian sends each one alone, each with at least those 15 s, and each gets its own answer. That resend has less time than an immediate send would have had: if the node does not answer it in time, its outcome is unknown and the chain settles it, like any send of unknown outcome. A batch the node has not answered when its transactions' 15 s begin is cut off and left to the chain the same way, never sent again. Some transactions are always sent alone: one that consumes an unauthenticated note (it depends on another transaction still in flight), one that expires within 8 blocks of the tip (the node drops a whole batch at its earliest expiration), one whose proof left it less than the window plus 35 s (on devnet, where fee-paying transactions expire 20 blocks, about a minute, after their reference block, a slow proof does), and every transaction of a group that does not assemble or prove in its time, or that waits for another batch's proof for all of its build time (a batch waits for the in-process batch prover, but only within that time). The batch proof is computed in this process, unlike transaction proofs. On the pinned protocol (0.18) the batch kernel is still a skeleton whose proof takes milliseconds and binds nothing, and the node verifies and re-executes every transaction anyway, so batching buys no fee or speed yet; it is in place for when the real batch kernel and batch fees ship upstream. `guardian_execution_batches_total` and `guardian_execution_batched_transactions_total` count groups by outcome, and `guardian_execution_batch_proving_duration_seconds` times each batch proof. Per process. |
| `GUARDIAN_EXECUTION_BATCH_WINDOW_MS` | `1000` | With batching on, how long a batch collects transactions after its first one, matching the node's own one-second batch interval. It bounds the collection, not the time to submission: a transaction waits at most this long for others to join, then a group of two or more is built and proved before it is sent (milliseconds on the pinned protocol); the build ends while every transaction still has the batch send and its own send after a refusal ahead of it (30 s). A lone transaction is sent this much later than without batching. A planned stop sends every transaction still collecting, or whose batch is still being built, alone at once. Positive and at most `5000`, so the window plus the 35 s a batch needs fits in the 60 s a send is given. Has no effect while `GUARDIAN_EXECUTION_MAX_TXS_PER_BATCH` is `1`, but must still be a valid value. |

**Prover trust.** The remote prover receives the complete transaction inputs: the account's
state including its private storage and vault, every cosigner signature, and Guardian's own
acknowledgement signature. Anyone operating it sees all of that and holds everything needed to
submit the proven transaction to the node itself. Use a prover whose operator you already trust
with that data (the public provers above are run by the Miden team), or host one yourself. Guardian verifies that the returned
proof matches the transaction it executed before submitting it, so a faulty prover cannot make
Guardian submit a different transaction, but this does not protect the confidentiality of the
inputs.

## Runtime — metrics (Prometheus)

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_METRICS_ENABLED` | `false` | Master switch for the Prometheus integration. When `false` (default) nothing runs: no metrics listener, no recorder, no storage instrumentation, no background refresher. |
| `GUARDIAN_METRICS_ADDR` | `127.0.0.1:9464` | Bind address of the **dedicated** metrics listener (separate from the API port). Loopback by default; set `0.0.0.0:9464` in containers so a Prometheus sidecar/agent can reach it. Invalid values fall back to the default with a warning. |
| `GUARDIAN_METRICS_PATH` | `/metrics` | Path serving the Prometheus text exposition on that listener. Must start with `/`. |
| `GUARDIAN_METRICS_REFRESH_INTERVAL_SECS` | `30` | Cadence of the background task that refreshes slow aggregate gauges (delta status counts, in-flight proposals, account count). Scrapes never query storage directly. |
| `GUARDIAN_METRICS_BEARER_TOKEN` | _unset_ | Optional shared-secret scrape token. When set, scrapes must send `Authorization: Bearer <token>` (Prometheus `authorization.credentials` in the scrape config); anything else gets `401`. Compared in constant time, held as a non-loggable secret wrapper in process. |

The metrics endpoint is intentionally **not** part of the main API
router: it bypasses rate limiting and CORS and is protected by network
isolation first (loopback default / private network / security group),
the bearer token second, and proxy-terminated TLS where transport
encryption is required. Never expose it to a public network. The
exposed metric taxonomy and cardinality rules are documented in
[`spec/api.md`](../spec/api.md); see the
[Observability guide](./guides/observability/README.md) for scraping and a
one-command Grafana dashboard stack.

## Runtime — sessions

Session authentication for Miden accounts ([issue #219](https://github.com/OpenZeppelin/guardian/issues/219)):
a wallet signs one session grant, then a client-held P-256 delegated signer
signs per-account requests. Always on; `GET /status` advertises the maximum
lifetime. See [`spec/api.md`](../spec/api.md#session-authentication).

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_SESSION_MAX_TTL_SECONDS` | `28800` (8 h) | Latest a session may expire, counted from registration; grants asking for longer are rejected. Operators may only shorten it: the value must be between 361 (the 5-minute request clock-skew window plus the 60-second margin SDKs keep below the maximum) and 28800, otherwise startup fails with an error saying so. Sessions live in `auth_sessions` (realm `miden`) on Postgres, in memory otherwise (lost on restart; clients start a new session). |

Session read replay protection is not configurable. Session reads must carry
a timestamp within 60 s of server time (wallet requests and session writes:
5 minutes); the SDKs sign reads at send time, so only clock difference counts,
and a client outside the window gets `timestamp_out_of_window` and keeps its
session. Each signed read except the canonical nonce poll is admitted once,
in any order, through a record of accepted reads: on Postgres the table `session_read_seen`,
partitioned by 5 minutes, at one database call per read and about 550 MB of
records at 10,000 recorded reads/s; on the filesystem backend (development only)
`<GUARDIAN_METADATA_PATH>/session_read_seen`. The
session sweep keeps partitions an hour ahead and drops them once older than
the read window plus a minute; if no replica maintains them for an hour,
session reads fail with `storage_error` (gauge
`guardian_session_read_maintenance_timestamp_seconds`, CloudWatch alarm
`<stack>-session-read-maintenance-stale`). Creating or dropping a partition
briefly locks the parent table: session reads can wait for it, bounded by a
2 s lock timeout, about once every 5 minutes. Session writes always use the
per-key timestamp floor. Sessions stored by an earlier release keep working:
their reads are admitted by the record like any other session's.
The canonical nonce poll, by far the most frequent session read, writes no
record: it is accepted every time inside a window of 60 s behind and 30 s
ahead of server time (one read-only database call, no record and no fence
lock). Counter `guardian_session_reads_total` splits session reads by `kind`
(`recorded`, `window_only`) and `outcome`.

## Runtime — dashboard

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_OPERATOR_PUBLIC_KEYS_SECRET_ID` | _unset_ | AWS Secrets Manager secret name/ARN holding the operator allowlist JSON. Hot-reloaded on every challenge and authenticated `/dashboard/*` request. |
| `GUARDIAN_OPERATOR_PUBLIC_KEYS_FILE` | _unset_ | Local JSON path for the same payload; re-read on every challenge and authenticated request. For local dev and for self-managed deployments without Secrets Manager (see the [production guide](./guides/production/README.md#track-b-self-managed-docker-image-no-aws)); protect it like the ACK key files. |
| `GUARDIAN_DASHBOARD_STATS_REFRESH_INTERVAL_SECS` | `300` | Cadence at which the holder of the `dashboard_stats` lease starts a new inventory walk for the `GET /dashboard/stats` aggregate (which also backs the cross-account fields of `GET /dashboard/info`). One replica walks; every replica reads the published result from the shared store. Not a bound on snapshot age — a slow or failed walk keeps the previous publication and `as_of` reports the real age. Operators with `stats:refresh` can request an out-of-cycle walk via `POST /dashboard/stats/refresh` (60 s cooldown). Must be a positive integer. See [DASHBOARD.md](./DASHBOARD.md#aggregate-stats). |
| `GUARDIAN_DASHBOARD_CURSOR_SECRET` | random per process if unset | 32-byte hex HMAC key for dashboard pagination cursors. Pin a shared value across replicas so cursors validate everywhere. The prod Terraform profile injects a pre-created Secrets Manager value into every task. If unset outside that profile, the server **warns** and generates an ephemeral per-process key and still boots (in every stage); an ephemeral key breaks pagination cursors across replicas and restarts — the dashboard feeds and the client `GET /delta/history` endpoint — nothing else, so it is not a startup guard. |

`GET /dashboard/info.environment` is derived from `GUARDIAN_NETWORK_TYPE`
(`testnet`, `devnet`, or `local`) rather than configured separately.

### Prod-stage startup guards & HA behavior

When `GUARDIAN_ENV=prod`, the server switches its runtime defaults to the
production profile: `GUARDIAN_RATE_BURST_PER_SEC=200`, `GUARDIAN_RATE_PER_MIN=5000`,
`GUARDIAN_DB_POOL_MAX_SIZE=32` (the metadata pool follows it),
`GUARDIAN_CANONICALIZATION_MAX_CONCURRENT_ACCOUNTS=50`, and `GUARDIAN_LOG_FORMAT=json`.
These are the values the AWS Terraform profile injects explicitly, so a
self-managed deployment gets them from the stage alone; a variable you set
always wins. `GUARDIAN_MAX_REPLICAS` is deliberately not part of the profile
(it is your topology, not a stage).

> **Upgrade note:** before this release `GUARDIAN_ENV=prod` only enabled the
> guards and selected Secrets Manager; the tuning values stayed at the
> development defaults unless set. A deployment that sets `GUARDIAN_ENV=prod`
> without setting the five variables above (for example the
> [aws-signers guide](./guides/aws-signers/README.md) stack) moves to the
> production values on upgrade, including `json` logs. Set any of them
> explicitly to keep the previous value. Terraform-managed stacks are
> unaffected because the profile injects every value explicitly.

It also fails fast on misconfigurations that are silently broken across
replicas:

- the **filesystem** storage backend is refused (single-instance only — use the
  Postgres image with `DATABASE_URL`);
- a rate limit that partitions to **0 requests per replica** is refused — i.e.
  the global `GUARDIAN_RATE_BURST_PER_SEC`/`GUARDIAN_RATE_PER_MIN` is below
  `GUARDIAN_MAX_REPLICAS`, which would make every replica throttle all traffic.
  Raise the global limit or lower `GUARDIAN_MAX_REPLICAS`. (Non-prod only warns.)

On the Postgres backend, operator/EVM sessions, login challenges, and the
canonicalization lease are shared across replicas (backend-derived — no tunable
disables this). If the database is briefly unavailable, authentication **fails
closed** (rejected, never bypassed) and recovers automatically. See the
[horizontal-scaling runbook](./runbooks/horizontal-scaling.md).

Allowlist payload shapes and enrollment flow:
[`docs/DASHBOARD.md`](./DASHBOARD.md).

## Runtime: policy modules

From 0.20.0 ([RFC 0002](./rfcs/0002-guardian-modules.md)). See the [policy
modules guide](./guides/policy-modules/README.md).

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_MODULES_CONFIG` | _unset_ (no modules) | Path of the module catalog (TOML). A value that is set but empty, or a catalog that declares no module, refuses startup: unset the variable to run without modules. Without it the server logs that no policy module runs, as a warning when its database still holds module state from an earlier catalog; in the prod stage that case refuses startup instead, unless `GUARDIAN_MODULES_DISABLED=true`, so a deploy that lost the variable cannot run every account without its policies. Read once at startup; it declares every instance and seeds its global params on first start, after which params are managed through the [operator API](./DASHBOARD.md#policy-modules), except params that reference secrets or that the catalog locks (`operator_can_set_params = false`), which stay in the file and apply from it at each start. A relative path resolves against the working directory; a relative `tls.ca_file` in the catalog resolves against the catalog's directory, and `auth.token_secret`, `tls.client_cert_secret`, `tls.client_key_secret` and `$secret` params name secrets read through `GUARDIAN_MODULE_SECRET_PROVIDER`. An enabled instance that fails its startup checks stops startup, with one exception: an instance that has run enabled on this Guardian before (a disabled one whose module never answered does not count) and whose module does not answer starts unavailable (its breaker open, so its accounts follow `on_error`) and runs its startup checks on each health probe until they pass, so a module's outage does not keep the Guardian from restarting. "Started before" goes by instance id: an instance whose `endpoint`, `kind` or `tls` changed keeps the exception, so after changing them check that `guardian_module_up` is 1 for it. A module that answers but rejects the token, the params or the protocol still stops startup, and so does an unreachable module of an instance new to this Guardian. An instance stored as disabled that the catalog declares enabled and not `operator_can_disable` is enabled at startup, and every replica on that catalog treats it as enabled whatever is stored, so a disable written by a replica on an older catalog does not apply. In the prod stage remote instances must use TLS (`grpc://`) and set `auth`. |
| `GUARDIAN_MODULES_DISABLED` | `false` | `true` lets a prod-stage server start without `GUARDIAN_MODULES_CONFIG` although its database holds policy module state, running no module on purpose (for example when retiring modules). Without it that start is refused. `true` or `false`; any other value refuses startup. Ignored when a catalog is set. |
| `GUARDIAN_MODULE_CHECK_RATE_PER_MIN` | `30` | Dry-run proposal checks (`POST /delta/proposal/check`) one signer may make for one account per minute; excess returns `rate_limit_exceeded` (`scope = proposal_check`). Counted apart, the same number of that signer's proposals the modules deny at creation per minute (a creation in flight holds a place until it finishes); after that, creation returns `rate_limit_exceeded` (`scope = proposal_denials`) without running the modules. Per replica. A value that is not a positive integer refuses startup. |
| `GUARDIAN_MODULES_STATE` | `<GUARDIAN_METADATA_PATH>/modules` when that variable is set, otherwise the catalog path with its extension replaced by `.tables` (`built-in.toml` keeps its state in `built-in.tables/`) | Filesystem builds only: directory of the module state file (`module_state.json`). Set it, or `GUARDIAN_METADATA_PATH`, when the catalog sits on a read-only mount. Postgres builds keep module state in the database. |
| `GUARDIAN_MODULE_EVALUATION_BUDGET_MS` | `1000` | Time spent in module calls for one hook invocation (request assembly is not charged). Each call gets the smaller of its `timeout_ms` and what is left; once spent, later modules count as timed out and their `on_error` applies. In the prod stage startup refuses a catalog whose `all` and `default` instances, enabled or not, exceed it at any hook, and a budget not below the execution reservation lease; account assignments and layers that would raise an account's cost over it are refused at write time, while writes that keep or lower the cost pass. A dry-run check (`POST /delta/proposal/check`) runs two hooks, `before_proposal_created` and `before_transaction_approved`, each with its own budget, so it can take up to twice this. Client and SDK request timeouts must exceed it (twice it for checks), or a slow approval arrives after the client retried. |
| `GUARDIAN_MODULE_REQUEST_MAX_BYTES` | `2097152` (2 MiB) | Largest encoded request sent to a module. A larger one is not sent and the request is refused with `GUARDIAN_MODULE_DENIED` (`reason_code = request_too_large`), whatever the instance's `on_error`. |
| `GUARDIAN_MODULE_BREAKER_FAILURES` | `5` | Consecutive failures (timeouts, transport errors, malformed decisions, unanswered health probes) that open an instance's circuit breaker on a replica, counted from the first health probe that failed since the module last answered: failed calls alone, which can depend on the request, never open it. While open the module is not called and its `on_error` applies at once. A deny is an answer and resets the count, and so is a request the module rejects as one it cannot judge (that request is refused whatever `on_error` says). A timeout that earlier modules caused by using up the budget does not count, and dry-run checks neither count nor reset. |
| `GUARDIAN_MODULE_PROBE_INTERVAL_MS` | `5000` | Interval of the `Describe` health probe of every enabled instance. A successful probe moves an open breaker to half-open, where one call at a time is sent as the trial and decides, while other requests are treated as while open and dry-run checks are let through without deciding anything; the result is `guardian_module_up`. A probe that gets no answer counts as a failed call toward the breaker. A probe that finds the module answering with a protocol version, a required capability or a hook set this Guardian cannot work with opens the breaker at once and keeps it open until a probe passes. |
| `GUARDIAN_MODULE_PARAMS_MAX_BYTES` | `65536` (64 KiB) | Largest params value one write may store (global params, an account layer or an assignment entry), measured as compact JSON with sorted keys. A larger write is refused with `invalid_input` before the module is called, and a larger catalog seed refuses startup, so no params value can push every request for an account over `GUARDIAN_MODULE_REQUEST_MAX_BYTES`. |
| `GUARDIAN_MODULE_SECRET_PROVIDER` | `aws` in the prod stage, `file` otherwise | Where the secrets a module catalog names (`auth.token_secret`, `tls.client_cert_secret`, `tls.client_key_secret`, `$secret` params) are read from, once at startup. `file`: one file per secret below `GUARDIAN_MODULE_SECRET_DIR`, readable by its owner only (`0600`). `aws`: AWS Secrets Manager secret ids, with `AWS_REGION` set. Not consulted when the catalog names no secret. |
| `GUARDIAN_MODULE_SECRET_DIR` | the catalog's directory | Directory of the `file` secrets provider; a secret name is a relative path below it. |

## Runtime — EVM (feature-gated)

These take effect only when the server is built with `--features evm`.
The server reads only the two variables in this table; the allowed chain
set is **derived from the keys of `GUARDIAN_EVM_RPC_URLS`** rather than a
separate variable.

| Variable | Default | Notes |
|---|---|---|
| `GUARDIAN_EVM_RPC_URLS` | _unset_ (treated as an empty registry) | Comma list `chain_id=rpc_url`. E.g. `1=https://…,11155111=https://…`. Allowed chain IDs are the keys of this map. **Required for usable EVM chains** — when unset, the server starts but the EVM registry is empty and every chain ID will be rejected. |
| `GUARDIAN_EVM_ENTRYPOINT_ADDRESS` | `0x433709009b8330fda32311df1c2afa402ed8d009` (EntryPoint v0.9) | Shared EntryPoint address used for finality checks across chains. |

## Logging

| Variable | Default | Notes |
|---|---|---|
| `RUST_LOG` | `info` | Standard `tracing-subscriber` filter. Module-scoped filters work: `RUST_LOG=server::jobs::canonicalization=debug`. Hot-path request *events* (`get_state`, `get_delta`, `push_delta`, proposal create/sign, `lookup_account`) are `debug`; use `RUST_LOG=server=debug` or `RUST_LOG=server::services=debug` to see them. At `info` each request instead emits a single span-close line carrying the span's fields (account ID, nonce, commitment, signer/match counts) plus `time.busy` / `time.idle`. That line is emitted on the success *and* the error path, which is what correlates the centralized 5xx log (see below) back to an account. The canonical nonce poll (`GET /state/nonce`, `GetCanonicalNonce`) is the exception: its span is `debug`, since clients poll it continuously and the line cost about 15% of server CPU at 4,000 polls/s. |
| `GUARDIAN_LOG_FORMAT` | `text`; `json` when `GUARDIAN_ENV=prod` | Log output format. `text`: human-readable (ANSI when TTY, plain otherwise). `json`: flattened JSON with span context for CloudWatch Logs Insights. `compact`: single-line text. Value is trimmed and case-insensitive; unknown values fall back to `text` with a stderr warn (emitted before the tracing subscriber is installed). Unset follows the stage default; ECS sets it explicitly (see `infra/variables.tf` `guardian_log_format`). |

The 5xx and 4xx lines emitted from `GuardianError`'s HTTP `IntoResponse` and
`tonic::Status` conversions run *after* the service span has closed, so they
carry only `code` and `detail`, never account fields. The preceding span-close
line is what supplies the account context for them.

Useful filters during debugging — see
[`TROUBLESHOOTING.md`](./TROUBLESHOOTING.md#logging-and-observability).

## Deploy script (`scripts/aws-deploy.sh`)

These are read by the deploy script, not by the server itself. The script
turns them into Terraform variables or build-time choices.

| Variable | Default | Notes |
|---|---|---|
| `STACK_NAME` | `guardian` | Base name for all AWS resources and Terraform state file. |
| `DEPLOY_STAGE` | `dev` | `dev` or `prod`; selects stage profile (autoscaling, RDS Proxy, etc.). |
| `CPU_ARCHITECTURE` | `X86_64` | `X86_64` or `ARM64`. Picks the Docker buildx platform and the ECS task arch. |
| `AWS_REGION` | _required_ | All AWS API calls. |
| `DOMAIN_NAME` | `openzeppelin.com` | Root domain for the canonical public hostname. |
| `SUBDOMAIN` | `guardian` | Host portion of the public hostname. The OZ stacks override it with `guardian-devnet` (devnet) or `guardian-testnet` (testnet). |
| `ACM_CERTIFICATE_ARN` | _unset_ | ACM certificate for HTTPS on the canonical hostname. |
| `ROUTE53_ZONE_ID` | _unset_ | Optional Route 53 hosted zone for an alias record. |
| `CLOUDFLARE_ZONE_ID` | _unset_ | Optional Cloudflare zone for CNAME management. |
| `CLOUDFLARE_API_TOKEN` | _unset_ | Required when either primary or secondary Cloudflare DNS management is enabled. |
| `CLOUDFLARE_PROXIED` | `true` | Whether the Cloudflare CNAME should be proxied. |
| `ALIAS_SUBDOMAIN` | _unset_ | Migration-only legacy subdomain under `DOMAIN_NAME`; leave unset for normal deployments. DNS may be Terraform-managed or external. |
| `ALIAS_ACM_CERTIFICATE_ARN` | `ACM_CERTIFICATE_ARN` | Migration-only distinct certificate for the legacy hostname, attached through SNI when needed. |
| `GUARDIAN_ACK_FALCON_SECRET_NAME` | _unset_ → `${STACK_NAME}/server/ack-falcon-secret-key` | Deploy-side override for the Falcon ACK secret. Passed into Terraform as `guardian_ack_falcon_secret_name` and set on the ECS task as the runtime `GUARDIAN_ACK_FALCON_SECRET_ID`. |
| `GUARDIAN_ACK_ECDSA_SECRET_NAME` | _unset_ → `${STACK_NAME}/server/ack-ecdsa-secret-key` | Deploy-side override for the ECDSA ACK secret. Same flow as the Falcon entry above. |
| `GUARDIAN_OPERATOR_PUBLIC_KEYS_JSON` | _unset_ | Inline JSON array of operator pubkeys; Terraform creates the secret from this. Mutually exclusive with `GUARDIAN_OPERATOR_PUBLIC_KEYS_SECRET_ARN`. |
| `GUARDIAN_OPERATOR_PUBLIC_KEYS_SECRET_ARN` | _unset_ | ARN of an externally-managed operator pubkeys secret. When set, Terraform does not create one and the task reads from this ARN instead. |
| `GUARDIAN_EVM_CHAIN_CONFIG_FILE` | _unset_ | Path to a JSON file the deploy script reads to derive `GUARDIAN_EVM_RPC_URLS` (and the bookkeeping `GUARDIAN_EVM_ALLOWED_CHAIN_IDS` Terraform variable). Not read by the server. |
| `GUARDIAN_EVM_ALLOWED_CHAIN_IDS` | _unset_ | Comma list of chain IDs used **only by Terraform** for bookkeeping / secret naming. The server itself derives allowed chains from `GUARDIAN_EVM_RPC_URLS` keys. |
| `GUARDIAN_EVM_RPC_URLS_SECRET_ARN` | _unset_ | ECS-injection only: when set, the ECS task reads `GUARDIAN_EVM_RPC_URLS` from this Secrets Manager ARN at task start (the server still sees a plain env var). |
| `GUARDIAN_EVM_ALLOWED_CHAIN_IDS_SECRET_ARN` | _unset_ | Same, for the bookkeeping chain-ID list. |
| `TF_VAR_*` | _unset_ | Any standard Terraform var override; the script passes through. |

## Secrets in env vars — scope of in-process protection

Secret-bearing env vars (`DATABASE_URL`, `GUARDIAN_DASHBOARD_CURSOR_SECRET`,
`GUARDIAN_EVM_RPC_URLS`) are wrapped at the point of read into
zero-on-drop, no-`Display`/no-`Serialize` types inside the server
process, so they cannot accidentally appear in logs, panic messages, or
serialized responses. **This does not protect the OS process
environment block** — `/proc/<pid>/environ`, coredumps, fork-inherited
env, and ECS task-definition `environment` fields all remain visible at
the OS layer regardless. For the highest-sensitivity material (ACK
signing keys) prefer the AWS Secrets Manager runtime-fetch path
(`GUARDIAN_ACK_FALCON_SECRET_ID` / `GUARDIAN_ACK_ECDSA_SECRET_ID`),
which is already how production loads those keys.

## What's _not_ env-configurable

A few things are deliberately compile-time or builder-API only — knowing
this saves you from grepping:

- **HTTP / gRPC ports.** `3000` and `50051` are builder defaults
  ([`builder/mod.rs:68`](../crates/server/src/builder/mod.rs#L68));
  configurable through the Rust builder but not via env. ECS pins these
  in the task definition.
- **Storage backend choice.** Cargo feature `postgres` (or its absence),
  not an env var. See
  [Storage modes](./architecture/services.md#storage-modes).
- **EVM support.** Cargo feature `evm`. If the binary wasn't built with
  it, no env var will turn it on.
- **Canonicalization knobs** (`check_interval_seconds`,
  `fast_promotion_interval_seconds`, `fast_promotion_window_seconds`,
  `max_retries`, `submission_grace_period_seconds`,
  `divergence_confirmations`). Currently hard-coded in the canonicalization
  worker; require a code change to alter. The exceptions are
  `fast_promotion_enabled`, `max_concurrent_accounts`, `retained_ttl_seconds`,
  `reconcile_interval_seconds`, and `max_pending_candidates_per_account`,
  configurable via `GUARDIAN_CANONICALIZATION_FAST_PROMOTION_ENABLED`,
  `GUARDIAN_CANONICALIZATION_MAX_CONCURRENT_ACCOUNTS`,
  `GUARDIAN_CANONICALIZATION_RETAINED_TTL_SECONDS`,
  `GUARDIAN_CANONICALIZATION_RECONCILE_INTERVAL_SECONDS`, and
  `GUARDIAN_MAX_PENDING_CANDIDATES_PER_ACCOUNT` (see the environment table
  above).
- **Auth timestamp window.** `MAX_TIMESTAMP_SKEW_MS = 300_000` (5 min) is
  hard-coded in
  [`metadata/auth/credentials.rs:6`](../crates/server/src/metadata/auth/credentials.rs#L6).

## Quick combos

| I want… | Set |
|---|---|
| Minimum local dev | _nothing_ — `docker compose up` works |
| Postgres backend locally | `DATABASE_URL=…` + build with `--features postgres` |
| EVM support locally | `GUARDIAN_EVM_RPC_URLS` (allowed chain set derives from its keys) + build with `--features evm` |
| Use Secrets Manager for ACK keys | `GUARDIAN_ENV=prod` + `AWS_REGION=<region>` + secrets pre-created |
| Run the dashboard locally | `GUARDIAN_OPERATOR_PUBLIC_KEYS_FILE=/path/to/allowlist.json` |
| Multi-replica (HA) | Postgres backend + `GUARDIAN_DASHBOARD_CURSOR_SECRET=<64 hex>` pinned across tasks + `GUARDIAN_MAX_REPLICAS=<steady-state max capacity>`. The prod Terraform profile sets these after `bootstrap-dashboard-cursor-secret` creates the required Secrets Manager entry. |
| Production defaults without AWS | `GUARDIAN_ENV=prod` (applies the profile) + `GUARDIAN_ACK_SECRET_PROVIDER=file` + `GUARDIAN_STORAGE_ENCRYPTION_KEY_FILE`; see the [production guide](./guides/production/README.md#track-b-self-managed-docker-image-no-aws) |
| Higher throughput than the prod profile | `GUARDIAN_RATE_BURST_PER_SEC`, `GUARDIAN_RATE_PER_MIN`, `GUARDIAN_DB_POOL_MAX_SIZE`, `GUARDIAN_CANONICALIZATION_MAX_CONCURRENT_ACCOUNTS` |
