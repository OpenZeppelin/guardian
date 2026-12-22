# Miden compatibility

Which Miden protocol line each Guardian release targets, what changed between
lines, and what each upgrade does to stored data.

> Guardian's own version and Miden's are **not** aligned. Guardian 0.16.x runs on
> Miden 0.15; Miden 0.16 arrives in Guardian 0.17.x; Miden 0.17 arrives in
> Guardian 0.18.x. Read the matrix rather than matching the numbers.

This page is the single source of truth for those facts. Procedures live
elsewhere and link here:

| For | Read |
|---|---|
| Operator upgrade steps | [`PRODUCTION.md`](./PRODUCTION.md) |
| Diagnosing a version-mismatch symptom | [`TROUBLESHOOTING.md`](./TROUBLESHOOTING.md) |
| SDK contract pinning and release policy | [`MULTISIG_SDK.md`](./MULTISIG_SDK.md#contract-version-pinning) |

## Support matrix

| Guardian | Miden protocol | `miden-protocol` / `miden-standards` | `miden-client` (Rust) | `@miden-sdk/miden-sdk` (npm) |
|---|---|---|---|---|
| unreleased | 1.0 pre-release (Rust), 0.19 (TypeScript, not interoperable) | `=1.0.0-rc.2` | git `9a0a394` | `0.19.2` (exact) |
| 0.22.0 | 0.19 | `=0.19.0` | `=0.19.2` | `0.19.2` (exact) |
| 0.21.0 | 0.19 | `=0.19.0` | `=0.19.0` | `0.19.0` (exact) |
| 0.20.0 | 0.18 (Rust), 0.17 (TypeScript) | `=0.18.0` | `=0.18.0` | `0.17.8` (exact) |
| 0.19.1 | 0.18 (Rust), 0.17 (TypeScript) | `=0.18.0` | `=0.18.0` | `0.17.8` (exact) |
| 0.19.0 | 0.18 (Rust), 0.17 (TypeScript) | `=0.18.0` | `=0.18.0` | `0.17.8` (exact) |
| 0.18.3 | 0.17 | `=0.17.1` | `=0.17.3` | `0.17.3` (exact) |
| 0.18.2 | 0.17 | `=0.17.1` | `=0.17.3` | `0.17.3` (exact) |
| 0.18.1 | 0.17 | `=0.17.1` | `=0.17.3` | `0.17.3` (exact) |
| 0.18.0 | 0.17 | `=0.17.0` | `=0.17.0` | `0.17.0` (exact) |
| 0.17.0 | 0.16 | `=0.16.1` | `=0.16.0` | `0.16.0` (exact) |
| 0.16.x | 0.15 | `0.15.3` | `0.15.0` | `^0.15.8` |
| 0.15.x | 0.15 | `0.15.x` | `0.15.0` | `^0.15.0` |
| 0.14.x | 0.14 | n/a | `0.14.x` | `^0.14.0` |
| 0.13.x | 0.13 | n/a | `0.13.0` | `^0.13.0` |
| 0.12.x | 0.12 | n/a | `0.12.5` | `^0.12.5` |

0.21.0 moves the server and both SDKs to Miden 0.19.0, so the Rust and npm pins embed the
same crates again: `@miden-sdk/miden-sdk` 0.19.0 embeds `miden-client`, `miden-protocol`
and `miden-standards` 0.19.0 and VM 0.36.3. Accounts, server data and client stores carry
over, and no data reset runs; see
[Miden 0.19 on both SDKs](#miden-019-on-both-sdks-0210).

0.22.0 keeps `miden-protocol` and `miden-standards` at 0.19.0 and moves `miden-client`
and `@miden-sdk/miden-sdk` to the 0.19.2 patch, whose pending transaction calls the SDKs use
to record a Guardian execution before it lands.

0.19.1 and 0.20.0 keep the 0.19.0 pins.

0.18.2 and 0.18.3 keep the 0.18.1 pins.

0.19.0 splits the pins: the server and the Rust SDK move to Miden 0.18.0, and the
TypeScript SDK moves to `@miden-sdk/miden-sdk` 0.17.8, because no 0.18 web SDK was
published when the split was made. Accounts and server data carry over; see
[Rust on Miden 0.18, TypeScript on Miden 0.17](#rust-on-miden-018-typescript-on-miden-017-0190).
It changes server and SDK contracts (see the 0.19.0 upgrade notes below). Its Postgres
migrations are additive and no data reset runs. The 0.19.0 release candidates were
published to npm under the `rc` dist-tag and are not supported: an rc.1 SDK or server
refuses the session requests of this release, so move off an rc to 0.19.0 on both sides.

0.18.1 moves to the Miden 0.17 patch releases. `@miden-sdk/miden-sdk` 0.17.3 embeds
`miden-client` 0.17.3 and `miden-protocol` / `miden-standards` 0.17.1, which is why the
Rust pins are 0.17.1 for the protocol crates and 0.17.3 for the client crates.

0.18.0 builds on the stable Miden 0.17 release. `@miden-sdk/miden-sdk` 0.17.0 embeds
`miden-client` 0.17.0 and `miden-protocol` / `miden-standards` 0.17.0, so every Rust pin
is 0.17.0. The 0.18.0 release candidates tracked the Miden 0.17 release candidates, were
published to npm under the `rc` dist-tag, and are not supported.

0.17.0 builds on the stable Miden 0.16 release. `@miden-sdk/miden-sdk` 0.16.0 embeds
`miden-client` 0.16.0 and `miden-protocol` / `miden-standards` 0.16.1, which is why the
Rust pins are 0.16.1 for the protocol crates and 0.16.0 for the client crates.

Pins are exact on both lines. Through 0.18.3 the Rust and npm pins embed the same
protocol crates and move together; from 0.19.0 through 0.20.0 they sit on adjacent
lines that share account code; from 0.21.0 they embed the same crates again. Nothing at build time verifies that the npm SDK's embedded
`miden-standards` builds the same account as the Rust pin, so the CI parity gates are
what catch drift. See
[`MULTISIG_SDK.md`](./MULTISIG_SDK.md#contract-version-pinning).

**Upgrading from 0.17.0 (Miden 0.16) to 0.18.x (Miden 0.17)** is a protocol-line change.
Stored Miden account data is reset by the embedded migration listed below, accounts
must be recreated, and both the Rust SQLite store and the browser IndexedDB store
must be recreated: a store created under 0.16 does not open under 0.17. 0.18.0 also
changes SDK and server contracts:

- **It needs a node on 0.17.0.** A node rejects a client whose version carries a
  different pre-release label, so a stable client and an `rc` node (or the reverse)
  cannot talk (`accept header validation failed`). See "Public networks" under
  [Open upstream items](#open-upstream-items).
- **Deploy the server first.** Both multisig SDKs ask GUARDIAN for the canonical nonce
  (`GET /state/nonce`, gRPC `GetCanonicalNonce`) before fetching the state: Rust `sync()`
  and `sync_from_guardian()`, TypeScript `syncState()`. A failed pre-check is a sync
  error, not a fallback to the full fetch, so these SDKs fail every sync against a server
  that does not serve the endpoint. The server migration `2026-09-30-000001_state_nonce`
  adds a nullable `nonce` column next to `commitment` in `states`, which the endpoint
  reads instead of decoding the stored account. Filesystem-backed deployments need no
  step.
- **`Multisig.syncState()` returns `SyncStateResult` instead of `AccountState`**:
  `{ source: 'guardian', state }` when it fetched and reconciled GUARDIAN's state, or
  `{ source: 'local', localNonce, guardianNonce }` when GUARDIAN had nothing newer.
  Callers that used the returned state read `state` after checking `source`, or call
  `fetchState()` when they need GUARDIAN's copy either way.
- **The TypeScript multisig SDK runs only on the supplied `MidenClient`.** It no longer
  opens a second `WasmWebClient` on that client's store; every store read and write,
  chain sync and transaction execution goes through the given client.
  `createMultisigAccount`, the `build*TransactionRequest` builders and
  `executeForSummary` / `executeForSummaryAt` / `executeForSummaryAtTip` take only a
  `MidenClient`. `midenRpcEndpoint` is removed from those helpers and from
  `SignatureOptions`, and the `MidenClientSignatureOptions` and
  `MidenClientMultisigRequestOptions` types are removed; `MultisigClient` still requires
  `midenRpcEndpoint`, now only for the SDK's direct node reads. SDK calls queue on the
  application's client, show up in its `observer` and can reach its keystore callbacks,
  so `executeForSummary*` on a transaction the client can fully authorize rejects with
  `TRANSACTION_ALREADY_AUTHORIZED`.
- **`getConsumableNotes()` applies the web SDK's consumable-now rule**
  (`notes.listAvailable`), so notes the account can never consume are no longer
  returned, matching the Rust SDK's `list_consumable_notes`.
- **Browser clients need `useWorker: false`** until the web SDK fixes worker mode; see
  "Web SDK worker mode" under [Open upstream items](#open-upstream-items).
- **Proposals execute at the chain tip** (see
  [`MULTISIG_SDK.md`](./MULTISIG_SDK.md#tip-execution-and-the-bound-block)).
- **Note transport requires inclusion proofs.** A private note can be relayed only after
  the transaction that created it is committed: Rust `send_private_note_with_proof`,
  TypeScript `notes.sendPrivate({ inclusionProof })` or `notes.sendPrivateOutput`.
- **A delta that carries account code no longer means a new account**, because a code
  upgrade (`native_account::upgrade`) carries code too. GUARDIAN and both SDKs treat a
  code-carrying delta as an account creation only when the account has not executed a
  transaction yet (nonce zero), and apply it as a code upgrade otherwise.
- **The Rust SDK no longer supplies its own random generator.** `ClientBuilder::rng` is
  available only under the `testing` feature, and the client always uses an OS-seeded
  `ChaCha20Rng`.
- **Custom-proposal producers must serialize `TransactionRequest`s with a client on the
  same pin as the SDK**, because `propose_custom_transaction` / `createCustomProposal`
  and `prepare_custom_execution` / `prepareCustomExecution` take serialized request
  bytes, and their encoding changed across the 0.17 line.

**Upgrading from 0.16.x (Miden 0.15) to 0.17.0 (Miden 0.16)** is a protocol-line change:
the guarded-multisig auth component now pays the transaction fee and transaction summaries
bind the reference block, so nothing signed or stored on 0.15 verifies on 0.16. Stored Miden account data is
reset by the embedded migration listed below, accounts must be recreated, and the Rust
SDK's local `miden-client` SQLite store must be recreated (the browser IndexedDB store
migrates in place). `miden-client` 0.16.0 also raises the MSRV to 1.98.1.

**0.17.0-rc.1 to rc.3 were pre-releases on the Miden 0.16 release candidates**, published
to npm under the `rc` dist-tag. They are not supported. Every rc pinned a different
`auth_tx` procedure root than 0.17.0 (0.16.1 factored the fee payment into
`miden::standards::auth::multisig::pay_bounded_fee`), so an account created on an rc is
rejected with `UnsupportedContractVersion`, and a proposal still pending from an rc cannot
be reproduced: `TransactionRequest` serialization changed and the auth arg commitment moved.
Execute or cancel every pending proposal on the rc version, have GUARDIAN drop any that
cannot be executed, then recreate the account on 0.17.0. Recreating the account does not
clear proposals served for the old one.

**Upgrading from 0.21.0 to 0.22.0: Guardian executions recorded as pending.** The
account contracts, the `auth_tx` procedure root and the protocol line `0.19` are unchanged,
so accounts, server data and client stores carry over. The server adds no Postgres
migration and no configuration. What to plan for:

- **Deploy the server before the SDKs if GUARDIAN executes proposals.** The 0.22.0 SDKs
  record a proposal's transaction as pending before they request its execution, and roll
  it back when the attempt they requested fails. They learn the attempt from the
  `attempt` field a 0.22.0 server adds to the execution envelope. Against a 0.21.0 server
  no attempt is known, so a failed execution keeps its pending transaction until the app
  calls `discard_pending_execution` / `discardPendingExecution`.
- **TypeScript apps sync the chain after a Guardian execution commits.** The recorded
  transaction already moved the local account, so `syncState()` finds it matching
  GUARDIAN and skips the chain; call `midenClient.syncChain()` first to commit the
  transaction, as [`MULTISIG_SDK.md`](./MULTISIG_SDK.md) shows.
- **Rust and TypeScript callers move to `miden-client` and `@miden-sdk/miden-sdk` 0.19.2**
  (exact pins).

**Upgrading from 0.20.0 to 0.21.0: Miden 0.19 on the server and both SDKs.** The
account contracts and the `auth_tx` procedure root are unchanged, so accounts, server
data and client stores carry over. The server adds no Postgres migration, no
configuration and no Terraform variable, and no data reset runs. What to plan for:

- **Deploy the server before the SDKs if GUARDIAN executes proposals.** The 0.21.0
  SDKs seal a Guardian-executable request with protocol line `0.19`, which a server
  up to 0.20.0 refuses with `GUARDIAN_EXECUTION_PROTOCOL_MISMATCH`. Every other
  call the 0.21.0 SDKs make works against a 0.20.0 server, and 0.20.0 SDKs keep
  working against a 0.21.0 server.
- **Upgrade the SDKs, and the server if GUARDIAN executes proposals, before the
  network lowers its validator quorum.** Upstream notes that a client before Miden
  0.19 cannot sync past the first change to a network's validator configuration. A
  0.20.0 server reads the chain tip through Miden 0.18 on every Guardian execution,
  and Miden 0.18 refuses a block header whose quorum is below its validator count,
  so Guardian execution stops on that network. Rolling the server back to 0.20.0 is
  safe only until then.
- **Browser stores are migrated in place, one way.** After web SDK 0.19.0 opens a
  store, an SDK on web SDK 0.17.8 refuses it.
- **Rust and TypeScript callers have source changes**: the exact Miden pins, Rust
  1.100.1, a new required `NodeRpcClient` method and the removed web SDK setter
  `withAuthArg`.

Details for each are in [Miden 0.19 on both SDKs](#miden-019-on-both-sdks-0210).

**Upgrading from 0.19.1 to 0.20.0: policy modules, batched Guardian execution and
delta metadata encryption.** The Miden pins, the `auth_tx` procedure root and stored
account data are unchanged, so accounts and stores carry over, and 0.19.1 SDKs keep
working against a 0.20.0 server for every call they already make. The exception is
the operator client: a 0.19.1 operator client fails to parse a session that holds the
new `modules:disable` or `policies:write_global` permission, so upgrade it before
granting either. Each new feature is off until it is configured:

- **Policy modules (#602).** Off unless the operator sets a module catalog
  (`GUARDIAN_MODULES_CONFIG`); without one no module runs. New client calls, error
  codes, operator routes and the first `guardian-module-sdk` release, see
  [Policy modules](#policy-modules-0200). **Rust callers:** `ExecutionFailureCode`
  and `MultisigError` gain variants and neither is `#[non_exhaustive]`, so an
  exhaustive `match` over either needs new arms, and `ServerBuilder::build` returns
  `BuildError` for crates embedding `guardian-server`. These changes are why the
  release is 0.20.0 rather than a patch: update those matches with the upgrade.
- **Production startup with module state.** In the prod stage a server whose
  database holds policy module state refuses to start without
  `GUARDIAN_MODULES_CONFIG`, unless `GUARDIAN_MODULES_DISABLED=true`. A deployment
  that never configured a catalog holds no module state and is not affected.
- **Registration.** `/configure` accepts a Miden account ID only in its canonical
  form (#605), and orders its checks so every check that can refuse a registration
  runs before anything is stored. A failed read of an account's stored state is now
  refused as a retryable storage error. The SDKs already send the canonical form
  and retry with a fresh signature.
- **Delta metadata encryption (#610).** With a storage encryption key source set,
  each delta's `metadata` is sealed like its payload. Nothing changes without a key
  source. See [Storage encryption covers delta
  metadata](#storage-encryption-covers-delta-metadata-0200) for mixed versions and
  rollback.
- **Batched Guardian execution (#601).** Experimental and off by default
  (`GUARDIAN_EXECUTION_MAX_TXS_PER_BATCH` = `1`). Above `1`, Guardian-proved
  transactions of different accounts are proved and sent together as one batch;
  see [CONFIGURATION](./CONFIGURATION.md).
- **Postgres migrations.** Four additive migrations create the policy module tables
  and their snapshot and assignment functions. They run at startup whether or not a
  catalog is set, and no data reset runs.
- **Terraform.** The AWS stack gains `guardian_modules_config`,
  `guardian_modules_disabled`, `guardian_module_secret_names`,
  `alarm_module_fail_open_threshold`, `guardian_execution_max_txs_per_batch` and
  `guardian_execution_batch_window_ms`. Their defaults keep the previous behaviour.
- **Rolling back to 0.19.x.** A 0.19.x server refuses to start with an operator
  allowlist that grants `policies:write_global` or `modules:disable`. Before
  rolling back, remove both from the allowlist (the file, the Secrets Manager
  secret or `GUARDIAN_OPERATOR_PUBLIC_KEYS_JSON`); the entries keep their other
  permissions. An allowlist that never granted them needs no change. With a module
  catalog set, also follow [Rolling back with a
  catalog](#policy-modules-0200).

**Upgrading from 0.19.0 to 0.19.1: startup account recovery.** The Miden pins, the
`auth_tx` procedure root, stored account data, existing contracts and the wire contract
are unchanged, so accounts and stores carry over and 0.19.0 SDKs keep working against a
0.19.1 server. The SDK packages change in version only. The release is a server image:

- **Startup account recovery (#607).** An optional check, off by default, that runs
  before the API listeners open. It compares each stored account record with the
  network and brings a record that differs in line with the account's canonical
  delta history. Set `GUARDIAN_STARTUP_ACCOUNT_RECOVERY` to `dry-run` to preview and
  to `apply` to write. It needs the Postgres backend. See
  [Startup account recovery](./PRODUCTION.md#startup-account-recovery).
- **Postgres migrations.** Three additive migrations create
  `account_recovery_backups`, `account_recovery_startup` and
  `account_recovery_pending`. They run at startup in every mode and no data reset
  runs.
- **Terraform.** The AWS stack gains `guardian_startup_account_recovery` (default
  `"off"`), which passes the mode to the task and lengthens its health check
  timings while the check is on.

**Upgrading from 0.18.3 to 0.19.0: accounts that mix Falcon and ECDSA cosigners (issue #563).**
GUARDIAN can now register and operate a guarded multisig whose approvers use
different schemes, for example an ECDSA wallet or hardware signer next to a
locally held Falcon key. Existing stored data needs no migration, and
single-scheme accounts keep their wire and storage shape.

- **A new auth variant.** `/configure` (HTTP and gRPC) accepts `Miden { cosigners:
  [{ commitment, scheme }], guardian_scheme }` next to `MidenFalconRpo` and
  `MidenEcdsa`. Each request is verified under its signer's registered scheme,
  deltas are acknowledged with the GUARDIAN scheme's ACK key, and `auth_scheme`
  reads `mixed` for such an account. Servers up to 0.18.3 reject the variant, so
  upgrade the server before clients register mixed accounts; clients keep sending
  the single-scheme variants for every other account.
- **`/configure` also checks the scheme slots**, for every variant: the account
  must store the GUARDIAN under the scheme of the ACK key it holds
  (`authorization_failed`), and a supported scheme for every multisig approver
  (`invalid_input`). An account that does not would fail every transaction on
  chain, or every one that approver signs.
- **Approvals are checked against the approver's scheme.** `PUT` and `POST
  /delta/proposal` refuse an approval made under another scheme than the account
  registers its signer with (`invalid_proposal_signature`), and the multisig push
  gate does not count one. A correctly registered account is unaffected, since a
  key's commitment is derived under its own scheme; an account that registers a
  key under the wrong scheme now gets the refusal instead of an acknowledgement
  for a transaction the chain refuses.
- **The scheme policy holds for reconfigurations too.** With
  `GUARDIAN_ALLOWED_ACCOUNT_SCHEMES` set, a reconfiguration that adds a scheme
  the stored account does not use yet is refused with
  `signature_scheme_not_allowed`; re-configuring under the schemes an account
  already uses keeps working.
- **Canonicalization keeps schemes in step with the chain.** A single-scheme
  account that gains a cosigner of the other scheme is stored as `Miden` from then
  on, and that cosigner can authenticate.
- **Postgres** gains the index `idx_account_metadata_miden_cosigners` (embedded
  migration `2026-10-20-000001_miden_auth_cosigner_index`) so `GET /state/lookup`
  and session grants find the cosigners of such accounts.
- **No rollback once a mixed account is stored.** Servers up to 0.18.3 cannot
  read a stored `Miden` auth, whether `/configure` wrote it or canonicalization
  promoted an account to it: a filesystem metadata store then fails to load as a
  whole, and on Postgres every request for that account fails. During a rolling
  deploy, older replicas fail requests for such an account until they are
  replaced, so finish the rollout before clients register mixed accounts.
- **SDKs.** The base clients can send the variant. Both multisig SDKs, Rust
  (#549) and TypeScript (#576), create such accounts (Rust
  `create_account_with_signers`, TypeScript `SignerSpec` signers), register the
  schemes an account stores (the per-signer variant only when an approver's
  scheme differs from the GUARDIAN's), and keep every approver's and the
  GUARDIAN's scheme through signer updates and GUARDIAN switches. Their
  update-signers proposals carry `signer_schemes` unless every target signer uses
  the proposer's scheme and the scheme of the approvers it keeps, and both refuse
  a proposal that would rewrite a kept approver's scheme, such as one from an
  older SDK, which wrote its own scheme for every approver. Older SDKs ignore
  `signer_schemes`, so on a mixed account they may not reproduce such a proposal
  and then refuse to sign it. The TypeScript SDK reports a server up to 0.18.3
  refusing the variant as `GuardianMixedSchemesUnsupportedError`.
- **Rust SDK API.** `TransactionType::AddCosigner` gains `scheme` (`None` takes
  the proposer's; `add_cosigner` is unchanged), `ProposalMetadata` gains
  `signer_scheme_names` and `ExportedMetadata` `signer_schemes`, and
  `build_update_signers_transaction_request` takes `SignerSpec`s in place of
  commitments and one scheme. Code that matches the variant without `..`, or
  builds the metadata structs without `..Default::default()`, needs updating.
- **TypeScript SDK API.** `SignerSchemeMismatchError` now reports a signer update
  that would change a kept approver's scheme (`changes`), and is no longer thrown
  for mixed accounts; `KeySchemeMismatchError` and
  `GuardianMixedSchemesUnsupportedError` are new.
  `UpdateSignersProposalMetadata` gains `targetSignerSchemes`.

**Upgrading from 0.18.2 to 0.18.3: patched CA trust store.** The Miden pins, the
`auth_tx` procedure root, stored data, existing contracts and the wire contract are
unchanged, so accounts and stores carry over and 0.18.2 SDKs keep working against a
0.18.3 server. The release is mainly a server image:

- **CA trust store.** The image requires Debian `ca-certificates 20250419~deb12u2`,
  which distrusts the compromised
  [eMudhra intermediates](https://emudhra.we-have-a-problem.com/). Earlier images
  ship `20250419~deb12u1`. The server trusts the system store for Miden RPC and
  AWS, so redeploy the 0.18.3 image; restarting a container from an older image
  keeps the old trust store. The workspace lockfile also moves to
  `rustls-webpki` 0.103.16 and `webpki-roots` / `webpki-root-certs` 1.0.10.
  Applications using the Rust SDKs keep their own lockfile; run
  `cargo update -p rustls-webpki` there to pick up 0.103.16.
- **First configuration claims the account** before consuming its replay
  timestamp (#558), so two concurrent first `/configure` requests for one account
  can no longer both write state; the loser is judged as a reconfiguration.
- **Fewer account decodes** on `push_delta` and canonicalization promotion (#523),
  and `push_delta_proposal` verification now shares the reconstruction gate with
  pushes.
- **Logging.** Client-caused auth and configure rejections log at WARN instead of
  ERROR, and gRPC server-fault statuses produced by tonic are logged (#522).

**Upgrading from 0.18.1 to 0.18.2: Cedar and mainnet network labels.** The Miden pins,
the `auth_tx` procedure root, stored data and existing contracts are unchanged, so
accounts and stores carry over. The release only adds:

- **Two Miden network types.** `GUARDIAN_NETWORK_TYPE` accepts `MidenCedar` and
  `MidenMainnet`, and the `network_type` field of a Miden `NetworkConfig` (gRPC and
  HTTP) accepts `cedar` and `mainnet` next to `local`, `devnet` and `testnet`. A
  server on either reports that label in `/status` and session grants. Cedar
  addresses use the `mm` prefix. Older servers reject the new labels with
  `unsupported Miden network_type`, so deploy the server before configuring
  clients for Cedar or mainnet.
- **Rust SDK presets.** `MidenCedar::endpoint()` makes `MultisigClientBuilder` wire
  the Cedar prover and note transport, and `Endpoint::mainnet()` now wires the
  mainnet prover and note transport. `MidenCedar::network_id()` encodes Cedar
  addresses; miden-client's own `network_id()` returns the generic `mcst` id for
  Cedar.
- **TypeScript.** `@miden-sdk/miden-sdk` 0.17.3 has no Cedar or mainnet preset, so
  a browser client names the RPC, prover and note transport URLs explicitly (see
  the `@openzeppelin/miden-multisig-client` README).
- **`/pubkey` without `scheme` returns the Falcon key**, whichever schemes the
  server admits. This was already the behavior; it is now documented, and the
  examples pass the account's scheme.

**Upgrading from 0.18.0 to 0.18.1: Miden 0.17 patch pins.** 0.18.1 moves to
`miden-protocol` / `miden-standards` 0.17.1, `miden-client` 0.17.3 and
`@miden-sdk/miden-sdk` 0.17.3. The `auth_tx` procedure root and the stored
account data are unchanged, so accounts carry over. Upstream changes that reach
the SDKs:

- **Note transport keeps one cursor per tag** (miden-client 0.17.1). A tag
  without a cursor, such as a recovered account's, is served from the first
  retained note, and each fetch reads a bounded number of pages. Upstream does
  not carry the 0.17.0 global cursor over, so a store upgraded from 0.18.0
  restarts every tag from the first retained note: its first syncs re-walk
  transport history it already holds (imports dedupe) before they reach newer
  notes. The transport drain of the recovery flow keeps fetching until a fetch
  moves no tag's cursor instead of clearing the covered-tags bookkeeping, so
  it reaches those notes in one call, and pages fetched before a failed one
  stay imported. Upstream deprecated the covered-tags setting, the global
  transport cursor and `NoteTransportError::PaginationDidNotTerminate`.
- **The relay outbox is gone** (miden-client 0.17.2). Private notes are sent
  directly; upstream's store migration drops the stale outbox row.
- **`NodeRpcClient` gained `is_invitation_code_valid`** (miden-client 0.17.3).
  A custom `NodeRpcClient` implementation must add it.
- **Browser clients sharing a store name share one IndexedDB connection** while
  any of them is alive. Release a `MidenClient` with
  `await client[Symbol.asyncDispose]()` before deleting or reopening its store.

**Upgrading from 0.18.0 to 0.18.1: TypeScript proposals are labelled with the account's next
nonce.** Apart from the patch pins above, this keeps stored data and server
contracts, but changes a TypeScript SDK default and two admission rules of a
server that queues chained candidates (`GUARDIAN_MAX_PENDING_CANDIDATES_PER_ACCOUNT` above 1, issue #17):

- **`create*Proposal` defaults `nonce` to the store account's nonce plus one**, the
  nonce the executed transaction will have, as the Rust SDK has since #72. Through
  0.18.0 the default was `Date.now()`. `options.nonce` still overrides it, and
  an account nonce at or above `Number.MAX_SAFE_INTEGER` makes the default throw
  rather than round. The delta and proposal nonce is GUARDIAN's storage key
  (`UNIQUE(account_id, nonce)`), the order of `/delta/since`, the history and the
  candidate queue, and the lookup key of `getDelta` and `abandonCandidate`. Rows this
  SDK wrote before the change keep their timestamp keys, nothing is migrated: on such
  an account a timestamp sorts after every account nonce, so `/delta/since` (ascending)
  lists those rows last and the history (newest-first) lists them first, and neither
  order is chain order across the switch; `/delta/since?nonce=N` from a nonce-keyed
  cursor returns the timestamp-keyed rows every time.
- **Mixed-version cosigners.** A cosigner still on 0.18.0 or earlier labels with a
  timestamp. A server at the default depth accepts that proposal as before; a queueing
  server refuses it with `409 conflict_pending_delta` while a candidate is queued (next
  item), and refuses a delta labelled with anything but the nonce it leaves the account
  at while a candidate is queued, so a timestamp label cannot take the queue's tail. With
  nothing queued, a timestamp-labelled delta is still accepted, and the queue then holds
  only that candidate until it promotes, because no real nonce exceeds its label. Upgrade
  the proposing devices first; signing and executing a proposal another device created is
  unchanged, and a proposal GUARDIAN already holds under a timestamp key stays executable
  from the device that holds the state it is pinned to. 0.19.0 refuses these labels at
  every depth, and such a proposal no longer executes; see
  [Delta and proposal nonces are the account's](#delta-and-proposal-nonces-are-the-accounts-0190).
- **A queueing server records a proposal behind a queued candidate only at that
  candidate's nonce plus one**, and **admits nothing behind a candidate that changes the
  account's signer set or guardian key** until it promotes, both `409
  conflict_pending_delta`. At the default depth of one nothing changes: a queued
  candidate already refuses every submission. The queue helps the device that pushed
  the newest candidate; `/state` serves the canonical state, so every other cosigner
  is refused until it drains. From 0.19.0 the server serves the tail to cosigners
  (`GET /state/tail`; see "Queue tail for cosigners (0.19.0)" below).

A Guardian server or SDK built on one protocol line rejects a node from another.
Run a node matching the **Miden protocol** column. Node 0.18 is the exception: it
serves 0.17 clients as well, and `miden-client` 0.18 requires it.

## Data resets

Guardian has three times been unable to migrate stored account data across a Miden
line. Each reset is an embedded migration that runs automatically at server
startup, each is irreversible, and each scopes the purge to Miden rows using
`account_metadata.network_config->>'kind'` so EVM accounts survive.

| Migration | Introduced in | Deletes | Preserves |
|---|---|---|---|
| `2026-09-22-000001_miden_017_irreversible_reset` | Guardian 0.18.x | Miden rows in `delta_proposals`, `deltas`, `states`, `account_metadata`; `account_auth_state` by cascade | EVM rows, `admin_actions`, `auth_sessions`, `auth_challenges`, `storage_encryption_marker`, `worker_leases`, dashboard stats snapshot, keystore |
| `2026-08-24-000001_miden_016_irreversible_reset` | Guardian 0.17.x | Miden rows in `delta_proposals`, `deltas`, `states`, `account_metadata`; `account_auth_state` by cascade | EVM rows, `admin_actions`, `auth_sessions`, `auth_challenges`, `storage_encryption_marker`, `worker_leases`, keystore |
| `2026-06-14-000001_v015_account_id_cutover` | Guardian 0.15.x | pre-0.15 (v0 account ID) Miden rows in the same four tables | EVM rows, `admin_actions` |

All three are Postgres-only. Filesystem-backed deployments reset by starting from
empty storage and metadata directories, preserving the keystore directory.

A deployment upgrading across more than one line runs every pending reset in the
same startup; the newer reset subsumes the older ones.

## Rust on the Miden 1.0 pre-releases (unreleased)

The server and the Rust crates build on the Miden 1.0 pre-releases: `miden-protocol`,
`miden-standards`, `miden-tx`, `miden-tx-batch`, `miden-testing` and `miden-objects`
`=1.0.0-rc.2` and `miden-processor` `=1.0.0-rc.2`. `miden-client`,
`miden-client-sqlite-store` and `miden-client-proto` are git pins of rust-sdk `9a0a394`
(branch `tomasarrachea-external-draft-transaction`), and `miden-node-proto-build` is a
git pin of node `130b0c3` (branch `tomasarrachea-protocol-rc2`): the releases of both
still pin protocol `1.0.0-rc.1`. Protocol `1.0.0-rc.2` carries the multisig fee log
([0xMiden/protocol#4345](https://github.com/0xMiden/protocol/pull/4345)) and makes the
logs of every transaction public
([0xMiden/protocol#4344](https://github.com/0xMiden/protocol/pull/4344)).
Git pins cannot be published to crates.io, so no release is cut from this
state. Nothing on this line is compatible with the lines above:

- **It needs a node built on protocol `1.0.0-rc.2`.** The released `1.0.0-alpha` nodes
  build on `1.0.0-rc.1` and serve its transaction log shape, so the node is one built
  from the `tomasarrachea-protocol-rc2` branch. The node RPC gains code witnesses and
  block and proof subscriptions, and the SDK's RPC client calls its `miden.node.v2`
  service.
- **A Guardian execution is expected in the client's Miden store.**
  `MultisigClient::request_guardian_execution` and `request_imported_guardian_execution`
  return `RequestedExecution { execution, tracking }` instead of `ProposalExecution`. The
  requesting client saves the transaction as expected under the commitment of the signed
  summary (rust-sdk `save_delegated_transaction`); a sync commits it under its real ID and
  derives the account's state from the summary and the logged fee. The account does not
  hold the transaction's changes while it is expected, and awaits one transaction at a
  time: a second request fails with `MultisigError::AccountAwaitsTransaction`.
  `expected_execution_transaction_id` and `stop_expecting_execution` are new. The
  TypeScript SDK's `pendingExecutionTransactionId`, `discardPendingExecution` and
  `discardFailedExecution` have no counterpart on this line.
- **The fee log is the account's own.** Guardian reads the paid total from the last
  multisig fee log the account itself emitted, as the Miden client does, instead of from
  the transaction's last log whoever emitted it.
- **Hashing moves to Eidos.** `miden_protocol::Hasher` is Eidos, which replaces RPO
  for the request auth message and payload digests, the session grant and
  revoke-all digests, the lookup auth message and every domain tag. A signer that
  still hashes with RPO is rejected.
- **Falcon moves to Falcon over Eidos** (`falcon512_eidos`,
  `AuthScheme::Falcon512Eidos`). A Falcon secret key written on an earlier line
  still loads, but its public key commitment differs, so it no longer matches the
  commitment an existing account or allowlist stores. Generate new ACK keys
  (`ack-keygen`) rather than reusing the old ones.
- **Encoding moves to protobuf.** Account state, transaction summaries and stored
  Guardian-executable requests are encoded with the protocol's protobuf messages
  (`miden-objects`). A transaction summary also carries the code patch of the
  transaction. Stored states, delta payloads and requests written on an earlier line,
  or on this line before rc.1, do not decode; there is no fallback to the earlier
  encoding.
- **Procedure roots and the kernel commitment change**, so accounts are recreated.
  The `auth_tx` root is
  `0xc4ecbcbabd58311f96d5f8fbb4b2a549efc44bb15827453eb5de6b23accc7722`.
- **Signers sign a max fee.** A new proposal executes once to estimate its fee and
  binds the estimate plus half (`PROPOSAL_FEE_MARGIN_PERCENT`, 150) as the max fee
  the cosigners sign. If the chain's fee rises past it before execution, the
  transaction fails and the proposal has to be created again.
- **The fee is paid after the signed summary**, so the summary's account delta does
  not withdraw it. A Guardian execution reads the total the account paid from the
  multisig fee log (#4345): the transaction fee plus the fees of the network notes it
  sponsored. It checks the total against the fee and sponsorship notes created after
  the summary's output notes, records it in the delta payload (`paid_fee`) and
  rebuilds the account state with it. A pushed delta that already carries `paid_fee`
  is refused. A transaction a client executes and submits itself lands with a state
  that includes a fee the pushed delta does not. When canonicalization finds the
  chain at neither the candidate's base nor its expected state, Guardian looks up
  the transaction that took the account from the base to the chain's state
  (`SyncTransactions`), reads its fee log (`GetTransactionLogs`), records the total
  as `paid_fee` and promotes the candidate if the rebuilt state matches the chain.
  This requires a node built on protocol `1.0.0-rc.2`, which serves the logs of every
  account ([0xMiden/protocol#4344](https://github.com/0xMiden/protocol/pull/4344)).
  A transaction of a private account that an earlier node stored without its logs
  leaves such a candidate diverged
  ([0xMiden/protocol#4266](https://github.com/0xMiden/protocol/issues/4266)).
  Settlement only covers a transaction that started at the candidate's base and
  whose state the chain still shows; one already followed by another transaction
  is not settled.
- **The Rust SDK does not record a Guardian execution.** `miden-client` 1.0.0-rc.1 has
  no call to insert a pending transaction, so the requester's store does not show the
  transaction or its output notes until the client syncs after it lands.
  `pending_execution_transaction_id`, `discard_failed_execution`,
  `discard_pending_execution` and `MultisigError::GuardianExecutionInDoubt` are
  removed; a lost or busy answer to the request returns the plain request error. The
  TypeScript SDK, on Miden 0.19, still records.
- **Public note scripts arrive as a root.** The node serves a public note with only
  the root of its script, and Guardian holds no code registry to read the code from.
  Scripts from the standard library are unaffected. The Rust SDK refuses a
  Guardian-executable `consume_notes` proposal whose note carries only the root of any
  other script with `MultisigError::ConsumeNoteScriptCodeMissing`; self-executed, it
  works. A custom request must pin its input notes with their script code itself.
- **Submission refusals.** Only the node's typed `EncryptionKeyUnavailable` refusal
  keeps a Guardian execution's proposal as not processed so it can be retried; any
  other `FailedPrecondition` on submission now marks it rejected.
- **TypeScript.** No web SDK is built on this line yet. The TypeScript multisig
  SDK stays on `@miden-sdk/miden-sdk` 0.19.2 and cannot authenticate to, or decode
  state from, a server built on this line. The Rust determinism vectors that the
  TypeScript SDK shares are ignored until it catches up.

No data reset migration exists for this line yet. Deploy it only on empty storage.

## Guardian 0.18.x and 0.19.x on Miden 0.17

Nothing stored under Miden 0.16 survives:

- **Serialized accounts, headers, and asset ids carry a version.** `Account`
  decoding rejects the 0.16 encoding (`account version is 241 but only version 1
  is supported`).
- **Account code procedures are ordered with the authentication procedure
  first**, so the code commitment of an account built from the same components
  changes.
- **Delta and storage-patch commitments are versioned**, and their domain
  separators moved into the hasher capacity word, so a stored delta no longer
  recomputes to the commitment it was signed under.
- **The transaction summary is versioned.** It binds a caller-chosen block and
  carries six user params instead of seven: the approval-expiration block (zero
  when the approval never expires), a zero, then the four salt felts. Stored
  summaries cannot be deserialized or re-verified.
- **The multisig auth argument is the commitment to a three-word preimage**:
  `[bound_block, approval_expiration, 0, 0]`, the salt, and the native 1/1 fee
  conversion info. Both SDKs set that preimage on the request. Rust builds
  `MultisigAuthArgs`; TypeScript starts from `feeAwareTransactionRequestBuilder`.
  A 0.16 request that only declared `fee_conversion_salt` is one word short and
  aborts in the auth procedure.
- **The guarded-multisig auth procedure pays the transaction fee.** It creates the `TX_FEE` note from the
  account's vault before the transaction summary is built, so the fee note is
  covered by the approver and GUARDIAN signatures. Every transaction therefore
  needs a balance in the chain's native fee asset, including the first one
  that deploys the account. A node rejects a transaction without a canonical
  `TX_FEE` note.
- **The fee asset left the block header.** It lives in the chain's protocol
  configuration, which the client receives from the node with each sync and
  stores per header. The auth args name the fee faucet of the configuration at
  the client's sync height, the one an execution at the tip loads, read from
  that store.
- **P2ID note storage is four felts** (target account, then a two-felt salt that
  defaults to zero) and **P2IDE storage is six** (reclaimer, target, reclaim
  height, timelock height). The script roots moved with the layouts.
- **Execution proofs come from VM 0.35** (Plonky3 0.8). A 0.16 proof is rejected.

### Guardian execution

Guardian 0.19.0 adds server-side execution of Guardian-executable proposals on this line. A
stored request declaring a protocol line the server does not execute is refused before it is
decoded: the server executes `0.17` and `0.18` (see
[Rust on Miden 0.18, TypeScript on Miden 0.17](#rust-on-miden-018-typescript-on-miden-017-0190))
and, from 0.21.0, `0.19` (see [Miden 0.19 on both SDKs](#miden-019-on-both-sdks-0210)).
`TransactionRequest` serialization carries no version tag and the 0.17 release candidates
changed it, so the SDK that created a proposal and the server should run clients that write
the same layout: 0.19.0 pins client 0.18.0 in the server and the Rust SDK and web SDK
0.17.8 (client 0.17.5) in the TypeScript SDK, whose layouts differ only as described there,
and 0.21.0 pins client 0.19.0 everywhere, whose layout is the 0.18.0 one. A request from a different client either fails to decode
(`GUARDIAN_EXECUTION_REQUEST_CODEC`) or reproduces a transaction other than the signed one
(`GUARDIAN_EXECUTION_BINDING_MISMATCH`); either way nothing is submitted. The live
scenarios (`live-guardian-execute-*`) passed by hand on devnet (node 0.17.0) on 2026-10-06 with
the 0.17.0 pins, on both SDKs; the qualification matrix requires them on testnet and excludes
them from devnet runs, whose step budget they exceed.

Source-level changes in the Rust SDK (`miden-multisig-client`) for integrators upgrading:

- `ProposalPayload` has a new public field, `transaction_request`, so a struct literal must set
  it (`None` for a self-executed proposal) or start from `ProposalPayload::new` and
  `with_transaction_request`.
- `MultisigError` has new variants, so an exhaustive `match` on the error needs an arm for
  each:
  <!-- multisig-error-variants:start -->
  - `GuardianExecutionRefused { code, message, retryable, retry_after, blocking_proposal_id }`:
    Guardian refused an execution request with a stable code.
  - `LocalExecutionRequired { proposal_id, reason }`: the proposal must be executed by a
    client, not by Guardian; `reason` is a `LocalExecutionReason`.
  - `ProposalNotHeldLocally { proposal_id }`: execution was requested for a proposal this
    client has not listed, fetched, signed, created or imported, so it cannot check it first.
  - `GuardianExecutionWaitTimedOut { proposal_id, deadline, last_observed }`: from
    `wait_for_guardian_execution`, whose deadline passed while the execution kept running.
  - `GuardianProposalRefused { code, message, retryable, retry_after }`: Guardian refused a
    proposal push with a stable code, carried as the wire string (for example
    `GUARDIAN_PROPOSAL_REQUEST_TOO_LARGE`); a push failure
    without a Guardian code stays `GuardianServer`.
  - `ProposalBaseMismatch { proposal_id, pinned, local }`: GUARDIAN pinned the proposal to an
    account state other than the one this client holds, so executing it would build on the
    wrong base; sync the account and retry, or create a new proposal.
  <!-- multisig-error-variants:end -->
- `guardian_client::GuardianClient::execute_delta_proposal` is new:
  `execute_delta_proposal(account_id, proposal_id)`, signed by the session while one is
  active. The execute payload is tagged `guardian.ExecuteDeltaProposal`, so a client that signs
  the plain request bytes is refused with `authentication_failed`.
- `guardian_shared::execution::ExecutionFailureCode` includes
  `AcknowledgementFailed` (`GUARDIAN_EXECUTION_ACKNOWLEDGEMENT_FAILED`): Guardian could not sign
  or record its acknowledgement, a failure on Guardian's side that leaves the proposal
  retryable.
- `MultisigClient::request_guardian_execution(proposal_id)` and
  `MultisigClient::export_p2id_note_to_file(&proposal, path)` / `export_p2id_note_to_bytes` are
  new. A private P2ID is executed by Guardian like any other proposal; the export rebuilds its
  note from the proposal, whoever executed it, and is how the recipient receives it.
- `MultisigClient::request_imported_guardian_execution(&exported)` is new: it relays
  an exported document's approvals to Guardian before requesting execution, which
  `request_guardian_execution` alone cannot do for approvals collected off channel.
- `MultisigClient::abandon_candidate` takes `(nonce, proposal_id)` and returns
  `AbandonRequest { state, commitment }` instead of `AbandonRequestState`, and `abandon_status`
  takes `(nonce, commitment)`. A Guardian execution can archive an abandoned delta and take its
  nonce, so the proposal id names the abandoned transaction and the commitment identifies its
  delta; once another delta at the nonce is canonical, the status is `Abandoned`.
  `GuardianClient::abandon_candidate` takes `(account_id, nonce, proposal_id)`, the transaction
  summary's commitment (`tx_summary_commitment_hex`). The abandon needs a Guardian server from
  the same release: a server from 0.18.3 or earlier does not know `proposal_id`, so it refuses
  the signed request as unauthenticated, before recording anything.

Source-level changes in the TypeScript packages:

- `GuardianErrorCode` (`@openzeppelin/guardian-client`) has new members, so an exhaustive
  `switch` over it stops compiling until it handles them: `account_request_capacity_exceeded`,
  `execution_busy`, `execution_conflict`, `execution_not_found`,
  `proposal_executes_locally`, `proposal_missing_transaction_request`, `proposal_not_ready`,
  `proposal_request_too_large` and `proving_unavailable`.
- `GuardianHttpClient.executeDeltaProposal` is new:
  `executeDeltaProposal(accountId, proposalId)`, signed by the session while one is set. A
  direct HTTP caller signs the body `{account_id, proposal_id}` tagged as
  `guardian.ExecuteDeltaProposal` (`RequestAuthPayload.forOperation`); a plain signature is
  refused with `authentication_failed`. `GuardianErrorMeta.reason` (`switch_guardian`) says why
  a `proposal_executes_locally` refusal left the proposal to local execution.
- `Multisig.requestGuardianExecution(proposalId)` and
  `Multisig.exportP2idNoteToBytes(proposal)` / `exportP2idNoteToFile(proposal, filename?)` are
  new. A private P2ID is executed by Guardian like any other proposal; the export rebuilds its
  note from the proposal, whoever executed it.
- `StatusResponse.execution` is a new optional field (`{ enabled: true }` or
  `{ enabled: false, reason }`). `getStatus()` leaves it out when the server sends none, as a
  Guardian that predates Guardian execution does, so a client still starts a session against
  an older server; absent means the server does not offer Guardian execution.
- `Multisig.createProposal` (`@openzeppelin/miden-multisig-client`) throws on a client created
  with `executionMode: 'guardian_executable'`, because it takes a summary without the request
  Guardian would execute. Use a typed `create*Proposal` method or `createCustomProposal` there.
- The multisig execution methods (`requestGuardianExecution`, `executionStatus`,
  `currentExecution`) throw `GuardianExecutionRefusedError`, whose `code` is the wire code (for
  example `GUARDIAN_EXECUTION_CONFLICT`), instead of the base client's `GuardianHttpError`, which
  stays available as `cause`. `waitForGuardianExecution` throws
  `GuardianExecutionWaitTimeoutError` when its deadline passes.
- `requestGuardianExecution` relays the held proposal's approvals to Guardian before the
  request, so an imported, offline-signed proposal can be executed by Guardian. A Guardian
  refusal while relaying throws `GuardianExecutionRefusedError`, as one of the request does.
- `abandonCandidate` takes the proposal id: `abandonCandidate(nonce, proposalId)` on
  `Multisig`, `abandonCandidate(accountId, nonce, proposalId)` on `GuardianHttpClient`.
- `AbandonCandidateResponse` carries `commitment`, and `abandonStatus` takes it:
  `abandonStatus(nonce, commitment)` on `Multisig`, `abandonStatus(accountId, nonce,
  commitment)` on `GuardianHttpClient`. Once another delta at the nonce is canonical, the status
  is `'abandoned'`. As in Rust, the abandon needs a Guardian server from the same release; a
  server from 0.18.3 or earlier refuses it as unauthenticated, before recording anything.

Server behavior that changes for every client:

- The abandon response (`AbandonDeltaCandidateResponse`, HTTP `POST /delta/candidate/abandon`)
  carries the abandoned delta's `commitment`.
- The abandon request (`AbandonDeltaCandidateRequest`, HTTP `POST /delta/candidate/abandon`)
  takes `proposal_id`, the transaction summary's commitment. The abandon answers for the delta
  carrying that transaction, at the nonce or archived after a Guardian execution took the
  nonce, and records an intent only while the candidate at the nonce is still that one. A
  delta at the nonce carrying another transaction is answered as not found.
- Without `proposal_id` (an SDK from 0.18.3 or earlier), the abandon names whatever delta is at
  the nonce, as before.
- With or without `proposal_id`, an abandon never records an intent on an active Guardian
  execution's candidate, checked inside the storage write: that is refused with
  `GUARDIAN_EXECUTION_CONFLICT`. Naming the proposal Guardian is executing gets the same
  refusal.

- Pushing a proposal that already exists answers with the proposal as stored, not an echo of
  the push, and is refused as an invalid delta when its `transaction_request` differs from the
  stored one: the stored request is the one Guardian would execute.

#### Upgrading and rolling back

- **Migration.** `2026-10-01-000001_execution_reservations` runs at startup. It is additive,
  not a data reset: it creates `execution_reservations`, `execution_submissions` and
  `execution_outcomes`, and adds `delta_proposals.request_bytes` (default `0`). Stored accounts,
  deltas and proposals are kept.
- **Enable in two deploys.** A replica from an earlier release still canonicalizes during a
  rolling update, but it promotes a Guardian-executed candidate without releasing its execution
  reservation and skips the `ProtectedByExecution` gate that stops a candidate under a live
  execution from being discarded. Either can leave the account reserved with nothing able to
  release it, so no further execution starts on that account. Once every replica runs this
  release, reconciliation settles a reservation an older replica promoted, but nothing undoes a
  candidate an older replica discarded. Finish rolling out this release with
  `GUARDIAN_TX_PROVER_URL` unset, then set it in a second deploy once no old replica is
  running. Proposals stored by old replicas during the overlap have `request_bytes = 0`
  whatever request they carry, so they do not count toward `GUARDIAN_MAX_ACCOUNT_REQUEST_BYTES`.
- **Rolling back.** Set `GUARDIAN_PROVING_ENABLED=false` first and wait until no execution is
  active: `SELECT count(*) FROM execution_reservations WHERE released_at IS NULL` returns `0`,
  or `guardian_execution_oldest_reservation_age_seconds` reads `0`. Reconciliation keeps
  settling in-flight executions while execution is switched off. Only then roll back, for the same
  reason as above: an older replica cannot release a reservation.

### Proposals name their bound block (0.18.1)

0.18.1 changes the proposal metadata both SDKs write. It is a
breaking SDK change and needs no server change.

- **Proposals no longer carry `chain_anchor`.** Proposal creation captured an
  anchor at the proposer's sync height and refused any request bound to another
  block, so a dApp request built at block N and proposed after the proposer
  synced past N always failed with `SummaryAnchorMismatchError` (issue #538).
  Creation now syncs up to the bound block when it is behind and derives the
  summary at the tip.
- **Proposals carry `bound_block_num`**, the block the signed summary binds, as
  an unsigned `u32` metadata field. Both SDKs read the block from the summary
  and refuse a proposal whose `bound_block_num` disagrees, whatever its type,
  before it is signed or executed, so a wrong value can deny a proposal but
  never get a wrong one accepted.
- **0.18.0 clients cannot sign or execute new proposals.** They refuse a
  proposal without a `chain_anchor`. Upgrade every party that signs or executes
  an account's proposals together.
- **New clients accept proposals 0.18.0 clients made.** Both SDKs read their
  block from the signed summary; neither reads the legacy `chain_anchor`.
- **Servers need no redeploy.** The server stores proposal metadata as sent, so
  `bound_block_num` passes through like any other client field.
- **Removed APIs.** TypeScript: `executeForSummary` (use
  `executeForSummaryAtTip`), `executeForSummaryAt`, `SummaryAnchorMismatchError`,
  `chainAnchorToBase64`, `chainAnchorFromBase64`, `chainAnchorBlockNum`. Rust: the
  `chain_anchor` fields of `ProposalMetadataPayload` and `ExportedMetadata`,
  `ProposalMetadata::chain_anchor_b64` and `ProposalMetadata::chain_anchor()`,
  `ProposalPayload::with_chain_anchor`, and `MultisigError::SummaryAnchorMismatch`.
  New: `bound_block_num` / `boundBlockNum` on the metadata types, which
  `ProposalPayload::new` fills from the summary it is given, and
  `MultisigError::BoundBlockMismatch`. TypeScript: `summaryBoundBlockNum`,
  `BoundBlockMismatchError` and `TransactionSummaryLayoutError`, with the
  `AuthArgErrorCode` values `bound_block_mismatch` and
  `transaction_summary_layout_unsupported`.

### Multisig pushes need stored approvals (0.19.0)

0.19.0 makes the server refuse to acknowledge a multisig
delta unless the proposal it stores for that delta carries verified cosigner
approvals, at least as many as the lowest threshold the account permits (its
default threshold, or a lower override on one of its non-auth procedures; an
override on the auth procedure or on a root the account does not export is
never used on chain and is ignored; issue #524). The push
fails with `insufficient_signatures` (400). It is a breaking change for released SDKs, so
**release the SDKs first, then deploy the servers**.

- **Proposals signed through GUARDIAN keep working on every SDK.** Each
  cosigner's approval is already on the stored proposal.
- **0.18.3 and earlier clients cannot execute a proposal whose approvals were
  collected off channel** (an exported document signed elsewhere and imported),
  in either SDK, unless the approvals already stored reach that floor. Those
  approvals exist only in the document, and these clients push without
  relaying them.
- **New clients relay off-channel approvals before the push.** The signing
  endpoint credits an approval to the cosigner its signature verifies for, so
  any configured signer can relay the whole document. New clients relay the
  caller's own approval first. A 0.18.1, 0.18.2 or 0.18.3 server refuses each approval
  that is not the caller's own (with `invalid_proposal_signature`, or
  `proposal_already_signed` once the caller has signed); new clients skip that
  refusal and push anyway, and that server acknowledges the push as before, so
  new clients work against servers from 0.18.1 on, with or without the gate.
- **0.18.0 servers do not verify relayed approvals** and store each one under
  the request signer. Relaying the caller's own approval first makes such a
  server refuse the rest as already signed. If the caller has no approval in
  the document, the first relayed approval would be stored under the caller,
  and new clients stop with an error instead of executing. Upgrade the server
  to 0.18.1 or later before executing off-channel proposals.
- **Guardian switches pushed back to the old GUARDIAN.** The TypeScript SDK
  relays off-channel approvals to the old GUARDIAN's stored switch proposal
  before that best-effort push. A switch the old GUARDIAN never stored (one
  created offline) is refused there and released by its release sweep, as
  [`CONCEPTS.md`](./CONCEPTS.md) describes.
- **Accounts without the multisig auth.** `/configure` now registers only
  guarded multisig accounts and refuses any other state with `invalid_input`.
  An account registered before this change without the multisig is still
  acknowledged as before, but only for wallet-signed pushes.
- **P2ID transfers need the higher of the `send_asset` and `create_note`
  thresholds.** A transfer calls both procedures, and the chain counts each.
  Both SDKs now know `create_note` as a procedure name and take the higher of
  the two, so a lower `send_asset` override alone no longer lowers what a
  P2ID proposal asks for. Earlier SDKs asked for the `send_asset` override
  alone, and the chain refused such a transfer.

### Session-signed delta pushes (0.19.0)

0.19.0 lets a Guardian session sign delta pushes
(`POST /delta`, `PushDelta`), which a 0.18.1, 0.18.2 or 0.18.3 server keeps
wallet-only. The new SDKs sign a push with the session whenever one is active.

- **New SDKs fall back to the wallet on an older server.** An older server
  answers a session-signed push with `wallet_signature_required` (403); both
  SDKs then sign the same push again with the wallet, and keep the session for
  every other route. Against an older server the wallet signs the push, as it
  did before sessions could, so the order above holds for session users too:
  upgrade the SDKs first.
- **A push onto an account without the multisig auth stays wallet-only**
  (`wallet_signature_required`); see the previous section.

### Operation-bound session requests (0.19.0)

Session requests are now signed over a version 2 envelope that binds the
transport and the route's operation (`x-auth-format: session-v2`, see
`spec/api.md`, Session Authentication), so a signed request cannot be
replayed on another route. This is a breaking change for session requests
only; wallet-signed requests, session grants and logout are unchanged.

- Server and SDKs must be upgraded together. An upgraded Guardian answers
  `x-auth-format: session` with `unsupported_auth_version` (HTTP 400, gRPC
  `INVALID_ARGUMENT`), so browser apps on an older SDK lose session requests
  until they upgrade. An upgraded SDK refuses a Guardian that does not report
  `request_auth_version: 2` when it starts a session. Neither side falls back
  to the other format.
- Existing grants and stored session keys keep working after the SDK
  upgrade: the grant format and key usages are unchanged, so no new wallet
  prompt is needed.
- An earlier release answers a version 2 session request with
  `authentication_failed` (HTTP 401) on HTTP and `INVALID_ARGUMENT` on gRPC.
  The TypeScript SDK reads that as a rejected session: it drops the session
  key and signs later requests with the wallet until the app starts a new
  session. The Rust SDK returns the error to the caller and keeps the
  session. This happens only while a request can reach an earlier release:
  during a rolling update that overlaps both versions (a session started on
  a new replica, then served by an old one) and after a rollback.
- Cut a server fleet over as a whole (drained or blue/green) to avoid it. On a
  rolling update the exposure is the overlap: sessions started during it may
  end and be started again.
- Rolling the server back to an earlier release fails explicitly rather
  than silently: upgraded SDKs refuse to start a session against it
  (`UnsupportedAuthVersion`), a TypeScript session already running ends on
  its next request and falls back to the wallet, and a Rust session already
  running has its requests refused until the server is upgraded again.
  Wallet-signed requests keep working across the rollback.
- Each signed session read is accepted
  once, in any order, so parallel and reordered reads no longer fail with
  `authentication_replay`. Session writes keep the strict timestamp floor.
  A replica of an earlier release never accepts a version 2 session request.
- The session-signed canonical nonce poll (`GET /state/nonce`,
  `GetCanonicalNonce`) is the one exception: it is accepted every time
  inside its timestamp window and leaves no record, so polling it costs no
  database write. A copy of a poll returns only the nonce and state head the
  session could read anyway, and stops working once the session is revoked
  or expires.
- Existing sessions keep working: an upgraded SDK signs version 2 with the
  same session key, and its reads are admitted by the record like any other
  session's. No new wallet prompt is needed.
- Session reads must carry a timestamp within 60 s of server time (5 minutes
  before this release), and the canonical nonce poll at most 60 s behind and 30 s ahead;
  wallet requests and session writes keep 5 minutes. A client whose
  clock is more than a minute off gets `timestamp_out_of_window` on session
  reads and keeps its session: sync its clock.
- SDK API changes:
  - TypeScript `SessionRequestSigner` implementations receive the operation as
    a new first argument of `signRequest` and must sign the envelope returned
    by `sessionRequestEnvelope`. They must also provide `nextTimestamp(accountId)`
    (strictly increasing per account, at most 1 s ahead of the clock; the
    `SessionTimestamps` helper does this) and `writeSequencer` (a
    `WriteSequencer`, shared by every client using the session). A JavaScript
    signer without them fails on its first session request.
    `nextTimestamp(accountId, afterReplay)` takes a second argument: after a
    replay rejection the timestamp jumps near the 1 s ahead limit, so a
    session resumed in another page or tab does not keep colliding.
  - `resumeGuardianSession` / `MultisigClient.resumeSession` now read
    `GET /status` and throw `UnsupportedAuthVersionError` for a Guardian that
    does not report version 2, instead of returning a session that would fail
    on its first request.
  - The TypeScript `CreateSessionResponse` gains `requestAuthVersion`, and
    `StatusResponse.sessions` gains it as an optional field.
  - Rust `ClientError` gains `UnsupportedAuthVersion` (exhaustive matches must
    handle it); the generated `CreateSessionResponse` gains
    `request_auth_version`, so struct literals of it must set it.
  - A new error code, `timestamp_out_of_window` (401), replaces
    `authentication_failed` for a request timestamp outside its window. Both
    SDKs keep the session on it; integrations branching on
    `authentication_failed` for clock problems should add it.

### Registration and reconfiguration (0.19.0)

- **`/configure` registers only guarded multisig accounts.** A state without
  the multisig threshold slot is refused with `invalid_input`.
- **Registering from the chain's state.** `/configure` stores a state only
  when it is the account's current on-chain state, with two exceptions: a new
  account's first state at nonce 0, and a stored cosigner re-registering the
  state already stored. So an account that already transacted registers here
  for the first time (for example after switching to this GUARDIAN), and any
  reconfiguration that changes the stored state, must submit the on-chain
  state. Until the chain holds it the request fails with the new retryable
  code `state_not_on_chain` (409, gRPC `FailedPrecondition`), and so does a
  state the chain has moved past. A stored cosigner's state older than the
  stored one, while the chain sits at the stored state, is refused with
  `commitment_mismatch`, which is not retryable.
- **Breaking for older SDKs: switching GUARDIAN.** The new SDKs wait for the
  switch transaction to reach the chain (about 45 seconds at most, reading the
  chain without a wallet signature) before they register on the new GUARDIAN.
  A registration that still gets `state_not_on_chain` is returned to the
  caller, who registers again once the transaction lands. SDKs from 0.18.3 and earlier
  register on the new GUARDIAN right after submitting the switch, do not
  retry, and so fail every switch to a GUARDIAN on this release until the user
  registers again once the transaction lands
  ([recovery](./TROUBLESHOOTING.md#transaction-executed-successfully-but-failed-to-register-on-new-guardian)).
  Upgrade the SDKs before, or with, the servers.
- **Stored single-key accounts can no longer re-register.** An account stored
  before `/configure` required a multisig keeps being served, but any
  `/configure` for it is refused with `invalid_input`.
- **Canonical Miden account IDs (0.20.0).** `/configure` accepts a
  Miden account ID only in its canonical form, the lowercase hex of
  `AccountId::to_hex`, and refuses any other form, a malformed ID included,
  with `invalid_account_id`. The SDKs always send the canonical form.

### Storage encryption covers delta metadata (0.20.0)

With a storage encryption key source set, each delta's `metadata` column holds
an encryption envelope, like its payload. Nothing changes without a key source,
and there is no schema change.

- **Upgrade.** No operator step. It applies to the deltas this release
  writes; deltas already stored, or written by an earlier release that is
  still running, are read as before.
- **Mixed versions and rollback (Postgres).** A server from an earlier release
  reads a sealed value as absent: its dashboard shows those deltas without a
  summary (category, assets, counterparty, proposal). Pushes, proposals,
  execution and every client read are unaffected. A delta that such a server
  restores from the superseded archive is stored without its summary.
- **Rollback on the filesystem backend (development only).** Not supported
  with a key source set: an earlier release cannot read a delta file whose
  metadata is sealed. Start from an empty store instead.

### Delta and proposal nonces are the account's (0.19.0)

0.19.0 makes the server check the nonce a delta or proposal is labelled with
at every candidate-queue depth (issue #518). Up to 0.18.3 it checked the
label only behind a queued candidate. The nonce is the storage key of deltas
(`UNIQUE(account_id, nonce)`), the order of the history, `/delta/since` and
the candidate queue, and the lookup key of `getDelta` and `abandonCandidate`,
so the check keeps every new row in chain order. It also refuses labels past
`i64::MAX`, which Postgres stored as negative numbers that sorted first.

- **Pushes.** `POST /delta` (`PushDelta`) is refused with `invalid_delta`
  (400, gRPC `InvalidArgument`) unless `nonce` is the account nonce the delta
  leaves the account at, one past the nonce of the state it builds on. Behind
  a queued candidate the same mislabel used to get `409
  conflict_pending_delta`. A delta whose nonce is at or below the newest
  queued candidate's still gets 409, before it is applied.
- **Proposals.** `POST /delta/proposal` (`PushDeltaProposal`) is refused with
  `invalid_delta` unless `nonce` is the account's next nonce: the newest
  queued candidate's plus one, or, with nothing queued, the canonical state's
  account nonce plus one, the label its delta will be pushed with. A proposal
  at or below a queued candidate's nonce still gets `409
  conflict_pending_delta`. Past the next nonce, behind a queue, it used to
  get 409 as well. A proposer whose state is behind GUARDIAN's canonical
  state is now refused at the head too, instead of having its proposal
  recorded and then refused when it is executed. So is one ahead of it,
  because GUARDIAN has not yet recorded a landing (a retained delta whose
  transaction landed late). The SDKs do not retry either refusal: the same
  request succeeds once the proposer resyncs, or once GUARDIAN's reconcile
  pass records the landing (every
  `GUARDIAN_CANONICALIZATION_RECONCILE_INTERVAL_SECONDS`, 60 s by default).
  A guardian switch proposed in that window is refused like any other
  proposal, so for a private account it is no longer there for the release
  sweep to match if the cosigners then switch without it. The Rust SDK's
  `propose_with_fallback` exports it offline automatically in that case; a
  TypeScript caller calls `createSwitchGuardianProposalOffline` itself, or
  proposes again once the reconcile pass has recorded the landing.
- **Guardian execution.** A request for a proposal whose nonce is not the
  account's next nonce is refused with `invalid_delta` before anything is
  reserved. Only a proposal recorded before this release can meet that.
- **Stored rows keep their labels.** Nothing is migrated. Deltas and
  proposals a TypeScript SDK through 0.18.0 labelled with `Date.now()` stay
  where they are, and the ordering caveats in the 0.18.1 notes above still
  apply to them. A pending proposal labelled that way can no longer be
  executed by any SDK, since its delta would carry the timestamp, and it no
  longer counts towards `GUARDIAN_MAX_PENDING_PROPOSALS_PER_ACCOUNT` or the
  account's request-byte budget. Create it again. A candidate a previous
  release queued under a timestamp label holds the queue's tail until it
  promotes, since no real nonce exceeds it.
- **Mixed-version cosigners.** A cosigner still on TypeScript 0.18.0 or
  earlier labels proposals with a timestamp, so at the default depth too its
  proposals are now refused, which they were not before. Executing or signing
  a proposal another device created is unaffected. Both SDKs label with the
  account's next nonce from TypeScript 0.18.1 and every Rust release, so their
  defaults pass. An explicit TypeScript `options.nonce`, a raw
  `createProposal(nonce, …)`, or a client that computes its own label must use
  that nonce too.
- **Rolling deploys.** Replicas still on an older release keep admitting a
  timestamp-labelled delta at the head until they are replaced. Such a
  candidate is treated as above once the rollout completes.

### Rust on Miden 0.18, TypeScript on Miden 0.17 (0.19.0)

In 0.19.0 the server and the Rust SDK build on Miden 0.18.0 (`miden-client`
0.18.0, VM 0.36), while the TypeScript SDK stays on `@miden-sdk/miden-sdk` 0.17.8
(`miden-client` 0.17.5, protocol crates 0.17.1, VM 0.35), because no 0.18 web SDK was
published when the pins split (web SDK 0.18.0 followed on 2026-11-16). The two lines work together because Miden 0.18.0 changes the VM and
the client, not the contracts:

- **Accounts carry over.** The MASM of `miden-protocol` and `miden-standards` is the
  same in 0.17.1 and 0.18.0, so procedure roots, account IDs and commitments are
  unchanged and a serialized account is byte-identical. No data reset runs and no
  account is recreated. The determinism vectors, the procedure-root table, the
  account round-trip test and the browser parity gate pass with Rust on 0.18.0 and
  the web SDK on 0.17.8.
- **The node must run 0.18.** `miden-client` 0.18 uses the node 0.18 RPC, so the
  server and the Rust SDK need a node on 0.18. Node 0.18 still serves 0.17 clients,
  so the TypeScript SDK works against the same node. Devnet and testnet ran node
  0.18.2 on 2026-11-11.
- **Rust client stores are recreated.** A SQLite store written by `miden-client`
  0.17 does not load in 0.18, which cannot read the RPC limits the earlier client
  stored. Unconsumed private notes exist only in that store, and the note
  transport returns only the notes it still retains, so one delivered outside the
  transport or already pruned from it cannot be fetched again. Before upgrading,
  consume the notes the account is waiting on, or keep a copy of the store file
  to read with the earlier SDK. Then start from an empty store, load the account
  from GUARDIAN again and run note recovery (`recover_notes`); keys live in the
  keystore and are unaffected. Browser stores are untouched.
- **Stored requests.** The Rust SDK seals a Guardian-executable request with
  protocol line `0.18` and the TypeScript SDK with `0.17`; the server executes
  both. A server before 0.19.0 does not execute the `0.18` line (0.19.0-rc.1
  refuses it with `GUARDIAN_EXECUTION_PROTOCOL_MISMATCH`), so upgrade the server
  before Rust clients create Guardian-executable proposals. The request layout is the same on
  both lines except for a public foreign account declaration, which only a custom
  proposal can carry: such a request written on one line does not decode on the
  other and is refused with `GUARDIAN_EXECUTION_REQUEST_CODEC`: execute such a
  proposal from an SDK on the line that created it.
- **Private note transport.** `miden-client` 0.18 keeps one transport cursor with
  the tags it covers instead of one cursor per tag, and reads every tag up to one
  bound per fetch, so the Rust SDK's backlog drain is one fetch. The Rust store
  is recreated on this upgrade, so no per-tag cursor is carried over.
- **Rust API.** `TransactionRequestBuilder::auth_arg` is deprecated upstream; the
  Rust SDK sets multisig auth args through `auth_args`. A custom producer that
  attaches them by hand should do the same, or use
  `TransactionRequestBuilderExt::multisig_auth_args`.
- **Verified live.** The live qualification suite passed on devnet (node 0.18.2)
  on 2026-11-11 with this split, 37 scenarios on each SDK, among them Guardian
  execution, guardian switch and migration, the candidate queue and the handoffs
  between the two SDKs. The upgrade qualification from the published 0.19.0-rc.1
  image passed the same day: a database that release wrote is read and served by
  this build. Both ran on a locally built image.

### Miden 0.19 on both SDKs (0.21.0)

In 0.21.0 the server, the Rust SDK and the TypeScript SDK all build on Miden 0.19.0:
`miden-client`, `miden-protocol`, `miden-standards` and `miden-tx` 0.19.0 in the Rust
workspace, and `@miden-sdk/miden-sdk` 0.19.0, whose WASM embeds the same crates, in
the TypeScript SDK. The split that 0.19.0 introduced is over. Miden 0.19.0 changes how
a client validates blocks, not the contracts:

- **Accounts carry over.** The MASM of `miden-protocol` and `miden-standards` is the
  same in 0.18.0 and 0.19.0, so procedure roots, account IDs and commitments are
  unchanged. No data reset runs and no account is recreated. The determinism
  vectors and the procedure-root table are the ones 0.20.0 shipped.
- **The node stays on the 0.18 line.** `miden-client` 0.19 uses the node 0.18 RPC
  (it builds against `miden-node-proto-build` 0.18.4). Its sync calls
  `SyncChainMmrV2` and falls back to `SyncChainMmr` when the node does not serve it.
  Devnet and testnet ran node 0.18.4 on 2026-12-07.
- **Clients verify block signatures.** State sync in both SDKs now verifies each
  block's signatures and follows changes to the validator configuration: a block is
  valid once a quorum of its parent's validators has signed it. Upstream notes that
  a client before 0.19 cannot sync past the first such change, so SDKs up to 0.20.0
  stop syncing on a network once it changes its validators. The server's execution
  chain view reads `SyncChainMmr` and does not check block signatures, but it reads
  the chain tip header on every Guardian execution, and Miden 0.18 refuses a header
  whose quorum is below its validator count (`quorum is 2 but must equal the
  validator count of 3`). A server up to 0.20.0 with execution enabled therefore
  loses Guardian execution once the network lowers its quorum: run 0.21.0 before
  then. Rolling the server back to 0.20.0 is safe only until the quorum changes.
- **Rust client stores carry over.** `miden-client-sqlite-store` 0.19.0 has the
  schema and migrations of 0.18.0, and no stored value changed encoding, so a store
  written by a 0.19.0 to 0.20.0 SDK opens as it is. A store written before 0.19.0
  is still recreated (see
  [Rust on Miden 0.18, TypeScript on Miden 0.17](#rust-on-miden-018-typescript-on-miden-017-0190)).
- **Browser stores are migrated in place.** Web SDK 0.19.0 upgrades a store written
  by 0.17.8 the first time it opens it (IndexedDB schema 8 to 12): it drops the
  cached RPC limits, which the client fetches again, prunes note tags no pending
  note needs, and adds indexes. Accounts and notes are kept. In a check on
  2026-12-07 against the SDK's mock chain, a store written by 0.17.8 read back the
  same accounts, notes and account commitment under 0.19.0, which then synced and
  consumed a private note the earlier SDK had left unconsumed. The migration is one
  way: web SDK 0.17.8 refuses a store that 0.19.0 has opened ("written by a newer
  Miden client") and deletes nothing, so a user who goes back to an earlier
  TypeScript SDK needs a new store. That store does not hold the private notes the
  account has not consumed yet: they exist only in the migrated store, and note
  recovery ([`recoverNotes`](./MULTISIG_SDK.md#recovering-notes-after-device-loss))
  returns only the notes the transport still retains. Before going back, consume
  the notes the account is waiting on, or keep the migrated database and give the
  earlier SDK a new `storeName`: web SDK 0.19.0 still opens the migrated store
  afterwards.
- **Stored requests.** Both SDKs seal a Guardian-executable request with protocol
  line `0.19`, and the server executes `0.19`, `0.18` and `0.17`. `miden-client`'s
  request serialization is the same in 0.18.0 and 0.19.0, so proposals that 0.20.0
  SDKs created keep executing after the upgrade, with the one exception the 0.19.0
  split already had: a `0.17` request that declares a public foreign account. A
  server up to 0.20.0 refuses the `0.19` line with
  `GUARDIAN_EXECUTION_PROTOCOL_MISMATCH` before decoding the request, so upgrade
  the server before clients on this release create Guardian-executable proposals.
  A proposal refused that way stays pending and can be executed from an SDK, or by
  GUARDIAN once the server is upgraded.
- **Mixed SDK versions.** A 0.20.0 SDK and a 0.21.0 SDK build and read the same
  account, because the account code is unchanged. Cosigning one proposal across the
  two releases was not part of this release's qualification.
- **VM crates.** The Rust workspace pins `miden-processor` and `miden-core-lib`
  0.36.3, one patch below the 0.36.4 of 0.20.0, to match what the web SDK's WASM
  embeds.
- **Private note transport (TypeScript).** Web SDK 0.19.0 keeps one transport
  cursor, as the Rust client has since 0.18, so the TypeScript SDK's backlog drain
  is one fetch, like the Rust one.
- **Rust API.** `miden-multisig-client` depends on `miden-client` `=0.19.0`, so a
  crate that also names Miden crates moves its pins with it, and the minimum Rust
  version is 1.100.1. `NodeRpcClient` gains the required method
  `sync_chain_mmr_v2`: a custom implementation or wrapper adds it. One that wraps
  another client should pass an `Unimplemented` answer through unchanged, because
  that is what makes the client fall back to `SyncChainMmr`.
- **TypeScript API.** Web SDK 0.19.0 removes `TransactionRequestBuilder.withAuthArg`;
  a custom producer that attaches auth args by hand calls `withAuthArgs` with the
  preimage. The request builders this SDK exports already set them. Web SDK 0.19.0
  also has a `createMainnet()` preset.
- **Building from source.** The toolchain is Rust 1.100.1, in `rust-toolchain.toml`,
  the Dockerfiles and the `custom-guardian` template.
- **Verified on a local chain.** For the pin change (#635), the live qualification
  scenarios that need one GUARDIAN (13 on each SDK, among them Guardian execution
  and a private P2ID) passed against node 0.18.4 with three validators, then again
  after the quorum was lowered to two and after one validator stopped. The
  scenarios that need a second GUARDIAN (migration, switch, queue, handoff) and the
  public networks were not part of that run.

### Queue tail for cosigners (0.19.0)

With `GUARDIAN_MAX_PENDING_CANDIDATES_PER_ACCOUNT` above 1, a new delta or
proposal must build on the queue tail, which only the device that pushed the
newest candidate held (issue #517).

- **`GET /state/tail` (gRPC `GetStateTail`)** serves the tail: the canonical
  state with every queued candidate applied, shaped as `GET /state` serves a
  state, and the queued candidates (`nonce`, `prev_commitment`,
  `new_commitment`, oldest first). With nothing queued it is the canonical
  state and an empty queue. `accepts_submissions` is false while a delta or
  proposal built on the tail would be refused with `409
  conflict_pending_delta`: the queue is full (at the default depth of 1,
  whenever anything is queued), the tail changes the signers or the guardian
  key, or its newest candidate was queued before 0.19.0 under a label other
  than its nonce; wait for the queue to drain instead of building. It is
  session-eligible as a recorded read (session operation 14), authorized like
  `GET /state`, and each read replays the queue on the server, so it is not a
  poll. A queue being swept after a candidate left it answers `409
  conflict_pending_delta`. A server before 0.19.0 answers `404` (gRPC
  `UNIMPLEMENTED`).
- **Base clients.** Rust `GuardianClient::get_state_tail` and TypeScript
  `GuardianHttpClient.getStateTail` read it; the proto gains `GetStateTail`,
  `GetStateTailRequest`, `GetStateTailResponse` and `QueuedCandidate`, the
  TypeScript client `StateTail` and `QueuedCandidate`, and the TypeScript
  `SessionOperation` gains `GetStateTail`.
- **Proposals name their base.** A proposal payload may carry
  `base_commitment`, the state its summary was built on. The server classifies
  it like a delta's `prev_commitment`: the tail is recorded, a base another
  queued candidate already claimed is `409 conflict_pending_delta`, any other
  state is `400 commitment_mismatch` (which also refuses a sibling state at the
  tail's nonce, which the nonce label alone could not), and a malformed value
  is `400 invalid_delta`. A proposal without it is judged as before. Both
  multisig SDKs send it for every proposal they build; TypeScript
  `createProposal(nonce, …)`, which takes a summary its caller built, sends
  none. So a proposer whose state is ahead of GUARDIAN's (a landing GUARDIAN has
  not recorded yet) now gets `commitment_mismatch` where it got `invalid_delta`;
  the Rust `propose_with_fallback` still falls back to an offline switch on it.
- **Proposals are pinned under the account lock.** Every proposal, with or
  without a base, is recorded pinned to the tail the request read, and the
  storage admission checks that pin again under the lock candidates are
  admitted under. A candidate admitted meanwhile (or one that left the queue)
  moved the tail, and the proposal is refused with `409
  conflict_pending_delta` instead of stored on a state its delta could never
  build on.
- **Older servers.** The base travels inside the opaque payload, which a server
  before 0.19.0 signs and stores unchanged, so new SDKs keep working against
  it (a request field would have failed its signature check there). That
  server ignores the base and keeps its old proposal rules.
- **SDK API.** Rust `ProposalPayload` gains `base_commitment` (struct literals
  of it must set it) and `with_base_commitment`; the TypeScript
  `DeltaProposalRequest.deltaPayload` gains `baseCommitment`. TypeScript
  `create*Proposal` with an explicit `options.nonce` now reads the store
  account too, for the base.
- **Not in the multisig SDKs yet.** Neither SDK imports the tail into its
  store: both adopt only a state the chain holds, and an imported tail whose
  candidate never lands would need rolling back, which the TypeScript store
  cannot do. So a cosigner using the multisig SDKs is still refused until the
  queue drains; integrations on the base clients can build on the tail.
- **Building on the tail with the base clients.** Do not import the tail into a
  miden-client store: the store cannot roll an account back to a lower nonce
  (`add_account` refuses an older account), so a tail whose candidate never
  lands cannot be undone, and a private account is locked when the chain
  reports a state the store never held, such as an intermediate queued state
  the imported tail skipped. Check the tail before building on it:
  `queue[0].prev_commitment` is the canonical commitment the client already
  verified against the chain, each later `prev_commitment` is the
  `new_commitment` before it, the last `new_commitment` is `state.commitment`,
  and `state.state_json` decodes to an account whose commitment is
  `state.commitment`. To see which notes the queued candidates consume, read
  `GET /delta` for each `queue[].nonce`: it serves the candidate's payload,
  whose transaction summary lists its input notes.

### Policy modules (0.20.0)

Policy modules are off unless the operator configures a catalog, so a
deployment without one behaves as before. With one:

- **New error codes.** `GUARDIAN_MODULE_DENIED` (403, final) and
  `GUARDIAN_MODULE_UNAVAILABLE` (503, retryable) on proposal creation, delta
  push and registration; `GUARDIAN_EXECUTION_MODULE_DENIED` and
  `GUARDIAN_EXECUTION_MODULE_UNAVAILABLE` as Guardian execution failure codes.
  SDKs up to 0.19.x surface the request codes as an untyped server error and
  reject the two execution codes as unknown.
- **Rolling back with a catalog.** A Guardian execution a module refuses is
  stored with one of the two new execution failure codes, which servers up to
  0.19.x cannot decode: after a rollback, the execution status of those
  proposals (`GET /delta/proposal/execution`) fails with a storage error. To
  roll back, first restart the new release without a catalog
  (`GUARDIAN_MODULES_DISABLED=true` in production) or with
  `GUARDIAN_PROVING_ENABLED=false`, so no new refusal is stored, and remove
  `policies:write_global` and `modules:disable` from the operator allowlist,
  which a 0.19.x server refuses to load otherwise. Then roll back as usual.
  Outcomes stored before that stay unreadable to the older server. The full
  procedure is in the [policy modules
  runbook](./runbooks/policy-modules.md#rolling-back-to-a-build-without-modules).
- **Breaking for Rust callers.**
  - `ExecutionFailureCode` is no longer `Copy`, and has the two new variants
    `ModuleDenied(ModuleDenial)` and `ModuleUnavailable { module }`.
  - `MultisigError` has the new variants `ModuleDenied` and
    `ModuleUnavailable`. A refusal that used to arrive as `GuardianServer` or
    `GuardianProposalRefused` now arrives as one of them, so a `match` that
    handled those two variants needs the new arms.
  - Neither enum is `#[non_exhaustive]`, so an exhaustive `match` over either
    stops compiling until the new variants are handled.
- **New calls.** `get_policies` / `getPolicies`, `check_transaction` /
  `checkTransaction`, Rust `check_custom_transaction`, session operations 15 (`GetPolicies`) and 16
  (`CheckDeltaProposal`), and the operator client's module routes and the
  `policies:write_global` and `modules:disable` permissions. An operator client
  up to 0.19.x fails to parse a session that holds either permission.
- **Module authors.** `guardian-module-sdk` is published from this release,
  and `guardian.module.v1` is frozen with it: later releases change it only
  additively ([RFC 0002](./rfcs/0002-guardian-modules.md), section 3.5).
- **Custom server builds.** `ServerBuilder::from_env()` configures the server
  from the environment as the `server` binary does, and
  `scripts/custom-guardian-template.sh`, run from a checkout of the release
  tag, generates a template that registers extra module kinds with
  `with_module_kind`. Custom builds call `ServerHandle::start()` instead
  of `run()`: `start` runs the startup account recovery
  `GUARDIAN_STARTUP_ACCOUNT_RECOVERY` asks for, as the `server` binary does,
  while `run` skips it. For crates embedding `guardian-server`,
  `ServerBuilder::build` now returns `BuildError` instead of `String`;
  `BuildError` is a `std::error::Error`, so map it with `.to_string()` where a
  `String` error is still wanted. The
  `custom_module_server` example is replaced by `examples/custom-guardian`.

### Open upstream items

The facts below change independently of this repository. This list is the one
place that tracks them; other documents point here rather than restating them.
Last checked 2026-11-18.

- **Public networks.** On 2026-12-07 devnet and testnet both ran node 0.18.4,
  the node line `miden-client` 0.19 builds against. On 2026-11-18 both ran node 0.18.2
  (protocol 0.18.0), which serves 0.17 and 0.18 clients: its RPC no longer
  refuses a client whose accept header names another version. The dated results that follow are
  from the 0.17 nodes. Devnet ran node 0.17.0, which the 0.17 pins reach:
  live qualification, including the `live-guardian-execute-*` scenarios, passed
  there on both SDKs on 2026-10-06, and on 2026-10-12 it answered requests whose
  accept header named client 0.17.3 (and 0.17.0), and refused 0.18.0 and
  0.17.0-rc.5. Testnet runs node 0.17.1: on 2026-10-20 it answered requests
  whose accept header named client 0.17.3 (and 0.17.1), and refused 0.16.0. The
  OZ stacks serve the 0.18.x line on both: `guardian-testnet` reports 0.18.1 and
  `guardian-devnet` 0.18.2. The manual devnet run described next is a separate,
  earlier run on the Miden 0.17 release candidates and has not been repeated on
  0.17.0. There, this build's protocol
  configuration for devnet's fee asset hashed to the commitment in devnet's
  block headers, so the transaction kernels matched. A guarded 2-of-2 multisig
  ran two proposals there end to end, a first consume-notes
  transaction and a P2ID send. Each was verified, signed and executed at the tip
  more than 70 blocks after the block it binds, once devnet already answered
  `block N has been pruned` for that block's account state. Devnet keeps about
  50 blocks of account history, and its fee faucet's account ID enables asset
  callbacks, so every fee payment loads the faucet as a foreign account.
  Devnet has no faucet front end: an account is funded by calling the node's
  `RegisterAccount` RPC, which pays it a small public P2ID note in the fee asset
  (`scripts/devnet-register-account.sh`). `miden-client`'s `register_account`
  does not send the request on devnet, because devnet enforces no allowlist and
  reports every account as already allowed.
- **miden-client fee path.** miden-client through 0.17.3 commits the two-word
  0.16 auth arg when a request declares `fee_conversion_salt`, so both SDKs set
  the three-word auth arg themselves (rationale in the multisig client's
  `transaction/auth_args.rs`). miden-client 0.17.4 and later build the
  three-word auth args for such a request; the SDKs still set them, so the
  helper can delegate to the client later and nothing stored or signed changes.
- **Web SDK worker mode.** A browser `MidenClient` created with the default
  `useWorker: true` is two WASM instances, each with its own in-memory copy of
  the account's storage trees: `accounts.insert` runs on the page, while
  transactions execute and apply in a Web Worker. The multisig SDK writes the
  state it loads or syncs from GUARDIAN with `accounts.insert`, so the worker
  cannot apply a device's first transaction after `MultisigClient.load`, and it
  applies the first one after a `syncState()` import on stale trees, saving a
  storage root that leaves the import out. The transactions still reach the
  chain; only the device's store breaks. Tracked as
  [0xMiden/web-sdk#441](https://github.com/0xMiden/web-sdk/issues/441), which
  was closed on 2026-09-30 without a web SDK fix. Web SDK 0.17.0 changes how
  clients sharing a database refresh account witnesses (web-sdk#453), but worker
  mode has not been re-verified on it. Until it is, browser clients pass
  `useWorker: false`, as `examples/web` and `examples/smoke-web` do; symptoms
  and recovery are in
  [`TROUBLESHOOTING.md`](./TROUBLESHOOTING.md#account-data-wasnt-found-or-incomplete-storage-map-in-a-browser).
  When the web SDK fixes it: remove that guidance (`git grep useWorker`).
- **Pins.** The Rust workspace pins the protocol crates 0.19.0 and the client
  crates 0.19.2, and the TypeScript SDK pins web SDK 0.19.2, which embeds the same crates and VM 0.36.3
  (see the matrix). The Rust VM crates stay on 0.36.3 for that reason: move them
  when a web SDK embeds a later VM, and rerun the parity gates.

Data effect of moving from Miden 0.16 to this line: full reset, see above. Client
stores are recreated, not migrated. Operator steps:
[`PRODUCTION.md`](./PRODUCTION.md#upgrading-to-miden-017). Releases within the line,
0.19.0 and 0.21.0 included, reset nothing on the server; 0.19.0 does recreate Rust
client stores (see
[Rust on Miden 0.18, TypeScript on Miden 0.17](#rust-on-miden-018-typescript-on-miden-017-0190)),
and 0.21.0 keeps both client stores (see
[Miden 0.19 on both SDKs](#miden-019-on-both-sdks-0210)).

### Before bumping the Miden pin

A deployed Miden account is immutable and its procedure roots fix at creation, so
moving the contract pin strands every account created under the previous one,
including each network's qualification treasury. Nothing catches this
automatically: the qualification suite deliberately carries no long-lived
account, because GUARDIAN holds the only full copy of a private account and the
suite's stack is torn down with every run (see "Current limits" in
[QUALIFICATION.md](./QUALIFICATION.md)).

So a pin bump owes these by hand, in this order:

1. Qualify an account created **before** the bump against a server built
   **after** it, and confirm it fails loudly rather than silently misbehaving.
   A run whose accounts are all created after the bump proves nothing about it.
2. Recreate each network's treasury with `treasury-new`, fund it, and record the
   new key. The old treasury is stranded like any other account.
3. Note the bump in the support matrix above, with whether existing accounts
   survive.

Step 1 is the one most easily skipped, because every other signal stays green.

## Guardian 0.17.x on Miden 0.16

Nothing stored under Miden 0.15 survives, because the account's on-chain surface
moved in several independent ways:

- **Procedure roots changed**, so stored proposals no longer address the
  procedures they were signed against, and root-keyed storage reads
  (`procedure_thresholds`) miss.
- **ECDSA-k256 public-key commitments changed** in `miden-crypto` 0.28 to hash
  native affine-coordinate limbs (`qx || qy` as little-endian `u32` limbs)
  instead of the compressed SEC1 bytes, so stored approver commitments no longer
  match their keys. Compressed SEC1 *serialization* is unchanged, which is why
  this fails as a commitment mismatch rather than a decode error.
- **The signature advice ABI changed** in `miden-vm` 0.29 to
  `QX[8] || QY[8] || SIG_R[8] || SIG_S[8]`, and the recovery byte is no longer
  part of it, so stored signatures cannot be replayed into a transaction.
- **Storage slot names moved** from `openzeppelin::*` to `miden::standards::*`,
  so stored state cannot be read back by name.
- **The transaction summary layout changed** and now binds a chain anchor, so
  stored summaries cannot be recomputed or re-verified. Proposals carry a
  serialized `ChainAnchor` (wire field `chain_anchor`) and verification and
  execution pin to it.
- **The custody account is now the upstream `miden-standards`
  `AuthGuardedMultisig` component** rather than Guardian's local MASM, and
  `guardianEnabled` is gone: the guardian is always present.
- **Transaction fees became the auth component's responsibility**, and
  `AuthGuardedMultisig` now pays them. Its auth procedure calls
  `miden::standards::fee::pay_fee` *before* building the transaction summary, so
  the fee note and the vault withdrawal funding it fall inside what the cosigners
  sign rather than being appended afterwards.

  That makes the auth arg carry double duty. `fee::load_conversion_info` reads it
  as the commitment `hash(CONVERSION_INFO || SALT)` and looks the preimage up in
  the advice map; the same word then serves as the transaction summary salt. A
  bare salt still satisfies the salt role but not the fee role: the lookup
  misses, conversion info comes back empty, and `pay_fee` aborts with
  `ERR_FEE_CONVERSION_INFO_MISSING` — though only once the computed fee is
  non-zero, so a zero-`verification_base_fee` chain never notices.

  **Every typed `create*Proposal` path in both SDKs therefore commits native
  conversion info**, at rate 1/1 under the chain's own fee faucet. This is the
  invariant change: a proposal's auth arg is no longer its salt.

  Cross-SDK reconstruction survives because the committed value is *derived*, not
  chosen. The faucet is read from the block the proposal is anchored at — the
  anchor travels with the proposal and is checked against the summary's block
  commitment before use — and the rate is fixed at 1/1. Both SDKs declare the
  stored proposal salt on their transaction request builders:
  `fee_conversion_salt(salt)` in Rust and `withFeeConversionSalt(salt)` in
  TypeScript. The pinned Miden clients then derive and commit the same native
  conversion info from the reference header used for execution.

  Two consequences worth knowing:

  - The pinned Miden clients classify `AuthGuardedMultisig` as
    `CallerChosenSalt`. A request declares a salt, and the client commits the
    chain-native conversion info under that salt. Components that do not read
    fee conversion info still fail with
    `TransactionRequestError::FeeConversionInfoUnsupported`.
  - `pay_fee` spends the faucet and rate the committed conversion info names, so
    what a guarded account must hold follows from what it commits. The built-in
    typed proposal paths always commit the chain-native asset at rate 1/1, so on
    a fee-charging chain an account driving them needs that native asset in its
    vault or `pay_fee` aborts before the summary exists — and guardian-assisted
    recovery cannot route around it, since it takes the same path. A custom
    request that commits a different fee asset must instead fund *that* asset:
    holding only it is enough to execute through fee payment, provided the
    request needs no other assets. Whether the resulting transaction is then
    *included* is a separate question — the batch builder decides what fee
    asset and rate it accepts.

  The exported builders always declare the fee conversion salt. A caller
  assembling a raw custom request can omit it, but the resulting request works
  only on a zero-fee chain. Typed proposal reconstruction always declares the
  stored `salt_hex`.

Data effect: full reset, see above. Operator steps:
[`PRODUCTION.md`](./PRODUCTION.md#upgrading-to-miden-016).

## Guardian 0.15.x and 0.16.x on Miden 0.15

Miden 0.15 invalidated account ID version 0: encoded version `0` is rejected, and
every serialized `AccountDelta` or `TransactionSummary` embedding a v0 ID fails to
deserialize. A v0 ID is a proof-of-work-derived commitment with no v1 equivalent,
so there is no in-place migration. Addresses also moved to bech32m.

Guardian 0.16.x stayed on Miden 0.15 and required no reset; the changes in that
release were Guardian-side only.

Data effect: the 0.15 cutover above, on the first 0.15 deploy.

## Adding a line

When Guardian adopts a new Miden line:

1. Add a matrix row with the exact pins.
2. Add a per-line section stating what broke and what it does to stored data.
3. If data cannot be migrated, add the migration to the reset table and write the
   operator steps in [`PRODUCTION.md`](./PRODUCTION.md).
4. Leave the procedural and symptom docs pointing here rather than restating the
   version facts, so there is one place to update.
