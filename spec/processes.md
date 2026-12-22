# Processes

## Services overview

- **configure_account**: creates a Miden account by validating the provided network configuration and auth policy, then storing account metadata and the initial state with its commitment and account nonce. Every entry in `auth.cosigner_commitments` must be a canonical commitment (`0x` plus 64 lowercase hex digits) and the list must be non-empty and duplicate-free. The account must be a guarded multisig: a state without the multisig threshold slot is rejected as `InvalidInput`. The list must exactly match the signer map extracted from `initial_state`, including the map's canonical (index) order, every approver must have a supported scheme in the state's approver scheme map, and each cosigner's declared scheme must match it, since the stored auth is the authorization source of truth for every later request, so any mismatch is rejected as `InvalidInput`. The state's GUARDIAN slot must hold this server's ACK commitment for the auth's GUARDIAN scheme and its GUARDIAN scheme slot must store that scheme (`AuthorizationFailed` otherwise); every scheme the auth uses must be allowed by `GUARDIAN_ALLOWED_ACCOUNT_SCHEMES` for a new account, and every scheme a reconfiguration adds to the stored auth for an existing one. The state is stored only when `initial_state` is the account's current on-chain state (`StateNotOnChain` until the chain holds it, retryable; one head read decides, so a state the chain has moved past is refused the same way; `RpcUnavailable` when the chain cannot be read), with two exceptions that need no chain read: a first configuration at nonce 0, whose seed binds it to the account id and whose vault must be empty (`InvalidInput` otherwise), judged before the signer check so a claim another key left behind cannot block it, and a stored cosigner of an active account re-registering the state already stored. A first configuration past nonce 0, a released account, a key the stored auth does not list, and any state other than the stored one all need the chain. The decision and the write guard use one read of the stored state. A configuration that skipped the chain read clears a release written while it ran only once its state proves to be the chain head; otherwise the release stands and the request fails with `StateNotOnChain`. The check runs before the policy modules judge the request, so they only ever see a vouched state, and, for a registered account, after the request's replay timestamp is consumed, so a replay is refused before any chain read or module call. A state the chain vouched for is read again after the modules ran, since the chain can move meanwhile. A new account is first claimed, once the modules allowed it, by inserting its metadata row only if none exists; the request's replay timestamp is then consumed before any state or default-module copy is written, for new and existing accounts alike. Of two concurrent first configurations exactly one creates the account and the other is judged as a reconfiguration of it, so a retry or replay of the same signed request is refused with `authentication_replay` before it writes any state; one from a different signer passes its own replay check and reconfigures the account it lost to. A storage failure after the claim leaves metadata without stored state: the account is not listed by lookup and is skipped by the release sweep, and a retry of the same account id finishes it as a first configuration, held to the new-account scheme policy and counted as a creation. EVM accounts are not configured through this service.
- **push_delta**: verifies a Miden delta against the tail of the account's candidate queue (the canonical state when nothing is queued, always so at the default depth of one), computes the new state's commitment and account nonce, refuses the delta with `400 invalid_delta` unless its `nonce` is that account nonce (at every queue depth, issue #518), attaches an acknowledgement, and either enqueues it as a candidate (canonicalization enabled) or immediately applies it and marks it canonical (optimistic mode). When the tail account is a multisig, the acknowledgement is refused with `insufficient_signatures` unless a matching pending proposal (the same transaction summary commitment) carries verified cosigner signatures from the account's approvers, each under the scheme the tail state stores for its approver (an approver it stores no supported scheme for is not counted; a state without the approver scheme map at all leaves the scheme unchecked), counted once per key, at least as many as the lowest threshold the account permits for any transaction: the default threshold, or a lower override on one of the account's non-auth procedures. The chain skips the auth procedure and never calls a root the account does not export, so overrides on either are ignored. This floor is a denial-of-service guard, not the authorization rule. The chain requires the threshold of the procedures the transaction calls, which the summary does not show, so the gate never asks for more than the chain will and never refuses a transaction the chain would accept. A push that meets the floor but not the chain's requirement is acknowledged, refused on chain, and holds a candidate slot until canonicalization drops it; on an account with no per-procedure override below the default, that takes the default threshold of cosigners. The `proposal_type` label plays no part. A storage fault while loading that proposal refuses the push. The gate runs before the delta is verified or applied. `/configure` registers only guarded multisig accounts. A session-signed push meets the same gate; on a tail without the multisig auth (an account registered before `/configure` required it) it is refused with `wallet_signature_required`, while a wallet-signed push there is acknowledged without the gate as before. EVM accounts do not support `push_delta` in v1.
- **get_state**: authenticates and returns the latest persisted account state.
- **get_state_tail**: authenticates like `get_state` and returns the tail of the account's candidate queue (issue #517): the canonical state with every queued candidate replayed onto it, one delta application per candidate on the reconstruction pool, and the queued candidates (nonce, base, post-state, oldest first). With nothing queued it is the canonical state and an empty queue. A queue that does not chain from the canonical state, re-read once in case a promotion raced the two reads, or whose replay does not reproduce the stored tail is refused with `409 conflict_pending_delta`.
- **get_canonical_nonce**: authenticates and returns the account nonce and commitment stored with the latest persisted account state, without loading the state blob, so a client can skip `get_state` when that nonce is below its local nonce, or equal to it at the same commitment (issue #191). A state stored before nonces were kept is decoded once, and its nonce is backfilled onto the row only while the row still holds that state.
- **get_delta**: authenticates and returns a specific delta by nonce.
- **get_delta_since**: authenticates, fetches deltas after a given nonce (excluding discarded), merges their payloads via the network client, and returns a single merged delta snapshot.
- **push_delta_proposal**: creates a pending Miden proposal by validating `tx_summary` against the tail of the account's candidate queue (the canonical state when nothing is queued) and deriving IDs through the Miden network client. Its `nonce` must be the account's next nonce, the label its delta will carry: the newest queued candidate's plus one, or the canonical state's account nonce plus one when nothing is queued (issue #518). When its payload names `base_commitment`, the state the summary was built on (issue #517), that base is classified against the queue like a delta's `prev_commitment`: the tail is admitted, a base another queued candidate claimed is `409 conflict_pending_delta`, any other is `400 commitment_mismatch`, and a malformed one is `400 invalid_delta`. It is refused with `409 conflict_pending_delta` when its delta could not be admitted until the queue drains: while the queue is full, when its nonce is at or below the newest queued candidate's, or when the newest queued candidate changes the account's signer set, a signer's scheme, or the guardian key or its scheme; and with `400 invalid_delta` when its nonce is otherwise not the next nonce. The metadata is stored as sent apart from normalizing `proposal_type`, `description`, `amount` and `required_signatures`; client fields such as `bound_block_num` pass through unread.
- **sign_delta_proposal**: appends one signer signature to a pending Miden proposal. The signature must verify for one of the account's cosigners, under the scheme the account registers that cosigner with; otherwise it is refused with `invalid_proposal_signature`. The append commits only if the proposal is unchanged since it was read, and otherwise is applied again to the current proposal, so concurrent signings never drop each other's approval (the multisig push gate counts the stored approvals).
- **evm_session**: issues an EIP-712 wallet challenge, recovers the EOA with `ecrecover`, consumes the nonce once, and creates a cookie-backed session.
- **evm_accounts**: registers EVM smart accounts under `/evm/accounts` by validating the cookie session signer, server-owned chain config, ERC-7579 validator installation, and signer snapshot before storing account metadata without state or acknowledgement data.
- **evm_proposals**: creates, lists, approves, fetches executable data for, and cancels EVM proposals with opaque payloads, UserOperation hashes, signer snapshots, TTL, and lazy EntryPoint nonce cleanup.

### Diagrams

#### configure_account
```mermaid
sequenceDiagram
  autonumber
  participant C as Client
  participant S as Server
  participant N as Network
  participant ST as Storage
  participant M as Metadata
  C->>S: POST /configure {account_id, auth, network_config?, initial_state} + credentials
  S->>S: verify timestamp (within 300s skew window)
  S->>S: validate network_config for account_id
  S->>N: validate_credential(initial_state, credential)
  S->>N: should_update_auth(initial_state)\n(extract signer map)
  S->>S: reject unless auth cosigners == extracted signer map\n(exact set, order and schemes)
  S->>S: auth.verify(account_id, timestamp, request_payload_digest, credential)
  S->>N: get_state_head(account_id, initial_state)\n(commitment, nonce)
  alt account already registered (metadata exists)
    S->>M: update last_auth_timestamp (verified signer, CAS)\n(refused: authentication_replay, nothing written)
    Note over S,M: before any stored-state or chain read and any module call, so a replayed request drives none of them
  end
  S->>S: vouch for the submitted state\n(a first state at nonce 0 with nothing stored, the stored state for a listed key of an active account,\nelse verify_commitment: it must be the chain head)
  Note over S,N: not vouched: StateNotOnChain or InvalidInput, no state written and no module called
  opt policy modules configured
    S->>S: before_account_registered gate\n(a new account also runs its default-scope modules)
    Note over S: a refusal: 403 GUARDIAN_MODULE_DENIED or 503 GUARDIAN_MODULE_UNAVAILABLE, no state written (a registered account's timestamp is consumed)
    S->>N: verify_commitment again when the chain vouched\n(the chain may have moved while the modules ran)
  end
  alt no metadata for account_id
    S->>M: create(account_id, auth, network_config, timestamps)\n(insert only if absent)
    Note over S,M: the claim guarantees the metadata row that replay state references by FK
    alt claim won
      S->>M: update last_auth_timestamp (verified signer, CAS)
    else claim lost to a concurrent first configuration
      S->>M: get(account_id)\n(a reconfiguration of that account from here)
      S->>M: update last_auth_timestamp (verified signer, CAS)\n(a replay of the winning request: authentication_replay)
      S->>S: vouch and before_account_registered gate again, against that account
    end
  end
  opt metadata exists but no state was stored when it was read (an unfinished or lost claim)
    S->>ST: pull_state_head(account_id)\n(a state stored meanwhile: 400 commitment_mismatch, no state written)
  end
  alt existing account, submitted nonce below the stored one (decoded from the stored state when its row has none)
    S->>N: verify_commitment / find_transaction_ending_at(stored commitment)
    Note over S,N: the chain reached the stored state: 400 commitment_mismatch (a stale state); the chain cannot be read: rpc_unavailable (fail closed)
  end
  opt the request claimed the account (or finishes an unfinished claim, or lost the claim to one that copied nothing) and default-scope modules apply
    S->>S: copy them into the account's assignment\n(only with no assignment and no assignment history)
  end
  alt existing account
    S->>ST: replace_state(state_json, commitment, nonce)\nonly while the stored commitment is the one read after the replay floor
    Note over S,ST: a state promoted meanwhile is never overwritten: 400 commitment_mismatch (expected = the stored commitment)
    S->>M: set(account_id, auth, network_config, timestamps)
  else first-time account
    S->>ST: submit_state(state_json, commitment, nonce)
  end
  S-->>C: 200 {account_id, ack_pubkey, ack_commitment}
```

#### push_delta
```mermaid
sequenceDiagram
  autonumber
  participant C as Client
  participant S as Server
  participant M as Metadata
  participant ST as Storage
  participant N as Network
  C->>S: POST /delta {delta, credentials}
  S->>M: get(account_id) & verify(credentials, timestamp, request_payload_digest)
  S->>S: check timestamp > last_auth_timestamp (per signer)
  S->>M: update last_auth_timestamp (per signer, CAS)
  alt EVM account
    S-->>C: error unsupported_for_network
  else Miden account
    S->>ST: pull_state(account_id)
    S->>ST: pull_candidate_deltas(account_id)
    opt the queue no longer chains from the state read, or it is empty\nand prev_commitment is not the state read
      S->>ST: pull_state_commitment(account_id)\n(a promotion may have raced the two reads)
      S->>ST: on a change: pull_state + pull_candidate_deltas again
    end
    alt the queue is full, still does not chain from the canonical state,\nprev_commitment competes with a queued candidate's base,\nor nonce does not exceed the newest queued candidate's
      S-->>C: 409 ConflictPendingDelta
    else prev_commitment is neither the canonical commitment\nnor a queued candidate's post-state
      S-->>C: 400 CommitmentMismatch (expected = canonical)
    else prev_commitment is the queue tail
      S->>S: replay queued payloads onto the canonical state\n(tail state; no-op when the queue is empty)
      S->>N: account_auth_binding(canonical_state), account_auth_binding(tail_state)
      alt the tail binds another signer set, guardian key or scheme
        S-->>C: 409 ConflictPendingDelta
      end
      S->>ST: pull_delta_proposal(account_id, summary commitment)
      alt the tail account is a multisig and the matching proposal is missing,\nits verified approver signatures are below the lowest threshold\nthe account permits,\nor the proposal row cannot be loaded
        S-->>C: 400 InsufficientSignatures, or 500 on a storage fault
      end
      S->>N: verify_and_apply_delta(tail_commitment, tail_state, payload)\n(one decode: new_state_json, new_commitment, new_nonce)
      alt new_nonce is not the delta's nonce (at every queue depth)
        S-->>C: 400 InvalidDelta
      end
      opt policy modules configured
        S->>S: before_transaction_approved gate\n(a refusal: 403 GUARDIAN_MODULE_DENIED or 503 GUARDIAN_MODULE_UNAVAILABLE, nothing signed)
      end
      S->>S: ack_delta(delta.new_commitment) -> ack_sig\n(records the approving catalog and params version in metadata.modules)
      alt canonicalization enabled
        S->>ST: submit_candidate(candidate)\n(the same gate again, under the account lock)
      else optimistic mode
        S->>ST: submit_state(new_state)
        S->>ST: submit_delta(canonical)
      end
      S-->>C: 200 {delta}
    end
  end
```

#### get_state
```mermaid
sequenceDiagram
  autonumber
  participant C as Client
  participant S as Server
  participant M as Metadata
  participant ST as Storage
  C->>S: GET /state?account_id=... {credentials}
  S->>M: get(account_id) & verify(credentials, timestamp, request_payload_digest)
  S->>S: check timestamp > last_auth_timestamp (per signer)
  S->>M: update last_auth_timestamp (per signer, CAS)
  S->>ST: pull_state(account_id)
  S-->>C: 200 {state}
```

#### get_canonical_nonce
```mermaid
sequenceDiagram
  autonumber
  participant C as Client
  participant S as Server
  participant M as Metadata
  participant ST as Storage
  participant N as Network Client
  C->>S: GET /state/nonce?account_id=... {credentials}
  S->>M: get(account_id) & verify(credentials, timestamp, request_payload_digest)
  S->>M: update last_auth_timestamp (per signer, CAS)
  S->>ST: pull_state_head(account_id)\n(commitment, stored nonce)
  alt nonce stored with the state
    S-->>C: 200 {account_id, nonce, commitment}
  else state stored before nonces were kept
    S->>ST: pull_state(account_id)
    S->>N: account_nonce(state_json)
    S->>ST: backfill_state_nonce(account_id, commitment, nonce)\n(only while the row still holds this commitment)
    S-->>C: 200 {account_id, nonce, commitment}
  end
```

#### get_delta
```mermaid
sequenceDiagram
  autonumber
  participant C as Client
  participant S as Server
  participant M as Metadata
  participant ST as Storage
  C->>S: GET /delta?account_id=...&nonce=... {credentials}
  S->>M: get(account_id) & verify(credentials, timestamp, request_payload_digest)
  S->>S: check timestamp > last_auth_timestamp (per signer)
  S->>M: update last_auth_timestamp (per signer, CAS)
  S->>ST: pull_delta(account_id, nonce)
  S-->>C: 200 {delta}
```

#### get_delta_since
```mermaid
sequenceDiagram
  autonumber
  participant C as Client
  participant S as Server
  participant M as Metadata
  participant ST as Storage
  participant N as Network
  C->>S: GET /delta/since?account_id=...&nonce=... {credentials}
  S->>M: get(account_id) & verify(credentials, timestamp, request_payload_digest)
  S->>S: check timestamp > last_auth_timestamp (per signer)
  S->>M: update last_auth_timestamp (per signer, CAS)
  S->>ST: pull_deltas_after(account_id, nonce)
  S->>S: filter -> only canonical
  S->>N: merge_deltas(delta_payloads) -> merged_payload
  S->>S: build merged_delta (nonce=last, prev=first.prev, new=last.new, status=canonical)
  S-->>C: 200 {merged_delta}
```

#### push_delta_proposal
```mermaid
sequenceDiagram
  autonumber
  participant C as Client
  participant S as Server
  participant M as Metadata
  participant ST as Storage
  participant N as Network
  C->>S: POST /delta/proposal {account_id, nonce, delta_payload}
  alt delta_payload.base_commitment is not a 0x-prefixed 32-byte hex commitment
    S-->>C: 400 InvalidDelta
  end
  S->>M: get(account_id) & verify(credentials, timestamp, request_payload_digest)
  S->>S: check timestamp > last_auth_timestamp (per signer)
  S->>M: update last_auth_timestamp (per signer, CAS)
  S->>ST: pull_state(account_id)
  S->>ST: pull_candidate_deltas(account_id)
  opt the queue no longer chains from the state read, or it is empty\n(and base_commitment, when named, is not the state read)
    S->>ST: pull_state_commitment(account_id)\n(a promotion may have raced the two reads)
    S->>ST: on a change: pull_state + pull_candidate_deltas again
  end
  alt the queue is full, does not chain from the canonical state,\nbase_commitment names a base a queued candidate claimed,\nor a queue exists and nonce is at or below the newest queued candidate's
    S-->>C: 409 ConflictPendingDelta
  else base_commitment names neither the canonical state\nnor a queued candidate's post-state
    S-->>C: 400 CommitmentMismatch (expected = canonical)
  else nonce is not the next nonce (the newest queued candidate's plus one,\nor with nothing queued the stored account nonce plus one,\ndecoded from the state when the row does not store it)
    S-->>C: 400 InvalidDelta
  else
    S->>ST: pull_pending_proposals(account_id)
    alt viable proposals (pinned to the tail at the next nonce) reach the limit
      S-->>C: 409 PendingProposalsLimit
    else
      S->>S: replay queued payloads onto the canonical state\n(tail state; no-op when the queue is empty)
      S->>N: account_auth_binding(canonical_state), account_auth_binding(tail_state)
      alt the tail binds another signer set, guardian key or scheme
        S-->>C: 409 ConflictPendingDelta
      end
      S->>N: verify_delta(tail_commitment, tail_state, tx_summary)
      opt policy modules configured
        S->>S: before_proposal_created gate\n(global params, then each account layer)
        Note over S: a refusal: 403 GUARDIAN_MODULE_DENIED or 503 GUARDIAN_MODULE_UNAVAILABLE, no proposal stored
      end
      S->>N: delta_proposal_id(account_id, nonce, tx_summary)
      S->>ST: submit_delta_proposal(id, pending_delta)\n(prev_commitment = tail commitment)
      S-->>C: 200 {delta, commitment:id}
    end
  end
```

The dry-run check (`POST /delta/proposal/check`, gRPC `CheckDeltaProposal`) takes the same
body and runs the same steps through `verify_delta`, then the account's gate modules with
`dry_run = true`: those subscribed to `before_proposal_created`, then those subscribed to
`before_transaction_approved` (an instance on both is asked once per hook), then the
account-wide proposal request byte limit (`GUARDIAN_ACCOUNT_REQUEST_CAPACITY_EXCEEDED`). It
stores nothing, takes no proposal slot, and answers `200 {allowed: true, complete}`
(`complete` is false when the catalog has an enabled gate instance with `dry_run = false`) or
the error creation would return. It is rate limited per
account and signer before the account state is rebuilt.

#### sign_delta_proposal
```mermaid
sequenceDiagram
  autonumber
  participant C as Client
  participant S as Server
  participant M as Metadata
  participant ST as Storage
  C->>S: PUT /delta/proposal {account_id, commitment, signature}
  S->>M: get(account_id) & verify(credentials, timestamp, request_payload_digest)
  S->>S: check timestamp > last_auth_timestamp (per signer)
  S->>M: update last_auth_timestamp (per signer, CAS)
  S->>ST: pull_delta_proposal(account_id, commitment)
  S->>S: ensure status.pending & signer not recorded
  S->>S: derive signer commitment from x-pubkey
  S->>ST: update_delta_proposal(commitment, append signature)
  S-->>C: 200 {delta_with_signatures}
```

#### evm_accounts_and_proposals
```mermaid
sequenceDiagram
  autonumber
  participant C as Client
  participant S as Server
  participant A as SmartAccount
  participant V as Validator
  participant E as EntryPoint
  participant ST as Storage
  participant M as Metadata
  C->>S: GET /evm/auth/challenge?address=...
  S-->>C: EIP-712 challenge
  C->>S: POST /evm/auth/verify {address, nonce, signature}
  S->>S: ecrecover challenge signer & consume nonce
  S-->>C: Set-Cookie guardian_evm_session
  C->>S: POST /evm/accounts {chain, account, validator}
  S->>A: isModuleInstalled(1, validator, 0x)
  S->>V: getSignerCount/getSigners/threshold
  S->>S: verify session EOA is a validator signer
  S->>M: store account metadata
  C->>S: POST /evm/proposals {account_id, user_op_hash, payload, nonce, signature}
  S->>M: load EVM account metadata
  S->>A: isModuleInstalled(1, validator, 0x)
  S->>V: getSignerCount/getSigners/threshold
  S->>S: verify proposer and initial signature against signer snapshot
  S->>ST: store active EVM proposal
  C->>S: POST /evm/proposals/{id}/approve {account_id, signature}
  S->>ST: load EVM proposal
  S->>E: getNonce(account, nonce_key)
  S->>S: delete if expired or finalized
  S->>S: verify signer is in stored snapshot and signature is unique
  S->>ST: append signature
  C->>S: GET /evm/proposals/{id}/executable?account_id=...
  S-->>C: {hash, payload, signatures, signers} once threshold is met
```

#### get_delta_proposals
```mermaid
sequenceDiagram
  autonumber
  participant C as Client
  participant S as Server
  participant M as Metadata
  participant ST as Storage
  C->>S: GET /delta/proposal?account_id=... {credentials}
  S->>M: get(account_id) & verify(credentials, timestamp, request_payload_digest)
  S->>S: check timestamp > last_auth_timestamp (per signer)
  S->>M: update last_auth_timestamp (per signer, CAS)
  S->>ST: pull_all_delta_proposals(account_id)
  S->>S: filter(status.pending) & sort_by_nonce
  S-->>C: 200 {proposals}
```

## Canonicalization

### Modes
- Candidate mode (enabled): `push_delta` stores deltas as `candidate`; a background worker promotes or discards them after verification.
- Optimistic mode (disabled): `push_delta` marks deltas as `canonical` immediately and updates state.

### Configuration
- Shipped server builder configuration: submission_grace_period_seconds = 600
  (10m), check_interval_seconds = 10, fast_promotion_enabled = true,
  fast_promotion_interval_seconds = 3,
  fast_promotion_window_seconds = 30, max_retries = 48,
  divergence_confirmations = 2, max_concurrent_accounts = 10,
  retained_ttl_seconds = 86400 (24h; 0 disables retention and restores
  the historical delete-on-give-up behavior),
  reconcile_interval_seconds = 60, reconcile_page_size = 100.
- These values are configured in code, not through server env vars. The
  exceptions are `GUARDIAN_CANONICALIZATION_FAST_PROMOTION_ENABLED=false`,
  which disables the promotion-only pass,
  `GUARDIAN_CANONICALIZATION_MAX_CONCURRENT_ACCOUNTS`, which overrides account
  concurrency at startup, `GUARDIAN_CANONICALIZATION_RETAINED_TTL_SECONDS`,
  which overrides the retained TTL (`0` is the runtime kill switch for
  retention), and `GUARDIAN_CANONICALIZATION_RECONCILE_INTERVAL_SECONDS`,
  which overrides the reconcile pass cadence.

### Worker Behavior
- A full pass runs every `check_interval_seconds` and owns all retry,
  divergence, and discard decisions.
- Between full passes, a promotion-only pass runs every
  `fast_promotion_interval_seconds` for candidates younger than
  `fast_promotion_window_seconds`. It scans candidates directly in storage in
  bounded, oldest-first pages, carrying a cursor across passes so bursts are
  visited fairly. The pass stops admitting new work when its next cadence tick
  or the next full-pass tick is due; already-started candidate work finishes.
  It first compares each stored `new_commitment` with the chain and reconstructs
  state only after that cheap probe matches (a probe that reports the
  post-state of a candidate queued after this one qualifies too — the chain
  landed through it). Promotion still requires the candidate to chain from
  the stored state and the reconstructed commitment to equal the claimed
  commitment before the normal auth refresh and fenced write. Missing,
  incorrect, or not-yet-landed claims, and orphaned candidates, are left
  unchanged for the next full pass.
- The fast pass never increments `retry_count` or `divergence_count`, applies
  `submission_grace_period_seconds`, or discards a candidate. Those behaviors
  belong exclusively to full passes. Both pass types use
  `max_concurrent_accounts`; candidates within one account remain sequential.
- Candidate queue (issue #17): an account holds up to
  `max_pending_candidates_per_account` candidates (env
  `GUARDIAN_MAX_PENDING_CANDIDATES_PER_ACCOUNT`, at most 16; the default,
  `1`, is the historical one-in-flight behavior and queueing deeper is an
  operator opt-in) as a strictly ordered chain. `push_delta` admits a
  delta only on the queue *tail* — the newest queued candidate's
  post-state, or the canonical state when nothing is queued — with a nonce
  above the tail's; the tail state is replayed from the canonical state on
  demand and never persisted. The admission rules, in order: a full queue
  refuses every delta, whatever its base (so depth 1 behaves exactly as
  before the queue existed); a queue that no longer chains from the
  canonical state (a predecessor left it without promoting and the worker
  has not swept the orphans yet) refuses everything; a delta competing for
  a base another queued candidate already claimed, or whose nonce does not
  exceed the tail's, is refused; so is anything behind a tail that changes
  who may act on the account (the signer set, the signers' schemes, or the
  guardian key or its scheme its state binds differ from the canonical state's; both bindings are read in one
  task on the reconstruction pool and compared on the replayed tail rather
  than on a proposal label, since a direct push changes signers without
  one): requests stay authorized against the canonical signer set until
  that candidate promotes, and a successor this server acknowledges behind
  a queued guardian switch could never land, all with `409
  conflict_pending_delta`; a delta building on a state the server does not
  know gets `400 commitment_mismatch` against the canonical commitment.
  Last, at every depth, a delta whose label is not the nonce it leaves the
  account at gets `400 invalid_delta` (issue #518; checked on the request
  path only, once the delta is applied and before the storage gate runs,
  so one that fails never reaches the lock). The label is the row's key
  and the order of the history, `/delta/since` and the queue, so the rule
  keeps every new row in chain order: a timestamp label would sort past
  every real nonce (and, behind a queued candidate, refuse each correctly
  labelled successor until it promoted), and a label past `i64::MAX` would
  be stored as negative by Postgres and sort first. No wait fixes a label,
  so it is not a pending conflict. Rows admitted before the rule keep
  their labels; a candidate queued under a timestamp holds the tail until
  it promotes, since no real nonce exceeds it.
  Both storage backends re-evaluate the chain-position rules under the
  account lock, so two racing submissions cannot both extend the tail and
  nothing is admitted behind an orphan; the binding and label rules are
  judged in the request path only, which is safe because a successor can only name a
  tail that exists once its candidate is admitted, and a candidate
  admitted in between moves the tail, so the lock-side position check
  refuses the successor as competing. The state and the queue are read separately, so a promotion
  can land between the two reads; admission re-reads the stored
  commitment when that would change its verdict (a queue that no longer
  chains, or an empty one that a delta on another base or a proposal is
  judged against) and re-validates against the fresh state. Proposals are
  pinned to the tail as well (their `prev_commitment` is the tail
  commitment), carry the label their delta will be pushed with, and are
  refused up front when their delta could never be admitted: with `409
  conflict_pending_delta` while the queue is full, when a queue exists and
  their nonce is at or below the tail's, or behind a tail that changes
  the signer set or guardian key; and with `400 invalid_delta` when their
  nonce is otherwise not the next one, the tail's plus one or, with
  nothing queued, the canonical account nonce plus one (issue #518; read
  from the stored state, decoded once when the row predates stored
  nonces). Both SDKs label a proposal with the account's next
  nonce (the TypeScript SDK since 0.18.1; earlier
  releases used a timestamp, which the rule refuses), so a proposal built
  on the tail carries the tail's nonce plus one, and one built on the
  canonical state (all `/state` serves) carries the tail's nonce or less:
  the cosigner on another device proposing while this device's candidate
  is queued. `GET /state/tail` (`get_state_tail`, issue #517) serves that
  cosigner the tail itself, so it can build on it and label with the
  tail's nonce plus one; the multisig SDKs do not import it yet, so a
  cosigner using them is still refused until the queue drains, as at
  depth one. With nothing queued, a proposer behind the canonical state, or one
  ahead of it because a landing has not been recorded yet, is refused
  until it and the server agree on the account's nonce. A proposal that
  names the state its summary was built on (`base_commitment`, sent by
  both SDKs from 0.19.0) is classified by that state like a delta, which
  also refuses a sibling state at the tail's nonce; one that names none is
  judged by its label alone, since a summary does not say which state it
  was built on. These checks read the tail before the write, so the
  storage admission checks the proposal's pin again under the account lock
  candidates are admitted under (`proposal_is_on_tail`): a candidate
  admitted meanwhile, or one that left the queue, moved the tail, and the
  proposal is refused with `409 conflict_pending_delta`. The tail read also
  says whether the queue would take a submission on it now
  (`accepts_submissions`: false while it is full, while its tail changes
  the signers or the guardian key, or while its newest candidate carries a
  label other than its nonce). The nonce rule, the named base and, at execution, the SDKs keep a
  proposal from executing anywhere but on the tail: both SDKs refuse to execute a proposal pinned
  to a state the client does not hold (TypeScript 0.18.0 and earlier
  pushed the pinned base regardless, and the Rust SDK through 0.18.3
  executed on its own state without the check; a switch proposal is
  checked while the pre-switch GUARDIAN serves it), and both push the state they
  executed on, which the delta gate refuses unless it is the tail. Only viable proposals (pinned to the tail at the next nonce; a
  proposal an earlier release recorded there under another label no
  longer executes) count toward the pending-proposal limit, which is
  checked before the tail replay. Promotion of the oldest candidate
  moves the canonical state *along* the chain, so the tail commitment —
  and every proposal pinned to it — stays valid while the queue drains.
  A queued payload that no longer replays (an upgrade changed delta
  application while it was queued) refuses admissions with `409
  conflict_pending_delta` until the queue drains. The pending-candidate
  flag is released only once no candidate remains queued.
- For each account with a pending candidate:
  - Pull candidate deltas (`pull_candidate_deltas`, a store-side status
    filter — canonical and discarded history rows never leave the store);
    process in nonce order, as a chain from the stored state: a candidate
    whose base is the stored state is verified; one whose base is the
    post-state of the candidate queued just before it, while that
    predecessor is still queued (deferred or retried), is waiting on it,
    so the account's pass stops there; one whose base is neither — or
    whose predecessor left the queue on this very pass (parked,
    discarded, or abandoned) — is an *orphan* and is parked as
    `retained` with reason `orphaned` (discarded when retention is off)
    without any chain observation, together with every candidate queued
    after it, until one chains from the stored state again. A client
    abandon intent on an orphan resolves as `client_abandoned` instead.
  - Apply delta locally to compute expected state and commitment.
  - Fetch the on-chain commitment and classify:
    - Matches the post-state of a candidate queued after this one: the
      chain landed *through* this candidate (its successors were admitted
      chained from its post-state), so canonicalize it with the recomputed
      state exactly as below — provided the recomputed commitment is still
      the post-state its successors chained from; the successors verify on
      their own turn as the stored base advances along the chain.
    - Matches the expected new commitment: canonicalize —
      persist new state (atomic with delta status update when possible),
      optionally update auth from the cosigner commitments `apply_delta`
      read off the new state, set delta
      status to `canonical`, and delete the matching Miden delta proposal
      identified via `delta_proposal_id(account_id, nonce, delta_payload)`.
      The persisted commitment is the recomputed one the verification
      proved on-chain; a client-supplied `new_commitment` that differs (or
      is absent) is logged and counted but never blocks promotion.
      Promotion is additionally gated on the stored state still sitting at
      the candidate's `prev_commitment` — if a concurrent write moved it,
      the promotion rolls back (`stale_base`) and the next tick
      re-verifies against the new base.
    - Matches the candidate's `prev_commitment` (its transaction has not
      landed yet), or the comparison itself failed (RPC error): defer within
      `submission_grace_period_seconds`, then consume retry budget on each
      full-pass tick. After `max_retries` the candidate is parked as
      `retained` with reason `retry_exhausted` (issue #345) — not deleted —
      the account's pending-candidate flag is cleared, and the matching
      proposal is deleted (the delta row carries everything reconciliation
      needs; a proposal left `pending` would be stranded forever the moment
      a resubmission supersedes the retained row).
    - Matches the candidate's `prev_commitment` AND the candidate carries a
      client abandon intent (`abandon_requested_at`, recorded by
      `POST /delta/candidate/abandon`): count the observation toward the
      abandon quarantine instead — this takes precedence over the grace
      deferral. After `abandon_quarantine_checks` consecutive at-base
      observations (default 2) AND `abandon_quarantine_seconds` since the
      request (default 15, so a late-landing transaction can surface),
      delete the matching proposal, transition the delta to
      `discarded` with reason `client_abandoned` (preserved as history),
      and clear the pending-candidate flag. A divergent observation resets
      the abandon-confirmation streak; a landed transaction always wins
      and canonicalizes normally.
    - Matches neither, and the network settles the candidate with the fee
      its landed transaction paid after the signed summary (Miden: the
      transaction from `prev_commitment` to the on-chain commitment, found
      with `SyncTransactions`, whose multisig fee log `GetTransactionLogs`
      serves): record the fee in the delta payload (`paid_fee`) and promote
      the candidate with the rebuilt state, whose commitment is the
      on-chain one. A failed read is no observation: grace/retry applies
      and the divergence streak is left untouched.
    - Matches neither — the account appears to have advanced past the
      candidate's base state: after `divergence_confirmations` consecutive
      such observations (default 2, to tolerate a single stale RPC read),
      bypass the grace period and park the candidate as `retained` with
      reason `diverged` (issue #345), clearing the account's
      pending-candidate flag so new proposals stop returning
      `409 conflict_pending_delta`. Retention (rather than deletion)
      matters because a diverged verdict is an observation, not proof —
      a lagging RPC node can produce one for a transaction that landed.
      With `retained_ttl_seconds = 0` the historical behavior applies:
      delete the delta and its matching proposal.
- Recoverable deltas — `retained` rows, plus
  `discarded { client_abandoned }` rows no older than
  `retained_ttl_seconds` (the abandon quarantine cannot fully rule out a
  late-landing transaction; one that lands after the abandon finalizes
  leaves stored state behind chain, and the preserved row holds
  everything needed to recover) — are swept by a dedicated reconcile
  pass, never by the full pass. It runs every
  `reconcile_interval_seconds` (default 60), visits at most
  `reconcile_page_size` accounts per pass under a rotation cursor
  (a backlog larger than one page drains breadth-first across passes),
  and stops admitting work at the next full-pass tick, so
  reconciliation can never delay ordinary candidate processing. Per
  visited account, in order:
  - Skip the account entirely while it has an in-flight candidate
    (reconciliation never runs under a pending candidate — promoting
    would move the stored base out from under a signed proposal).
  - Drop any retained delta older than `retained_ttl_seconds` before
    any network work. Expired client-abandoned rows are merely dropped
    from the scan — they are preserved history, never deleted.
  - Back off aged rows: for its first 15 minutes a recoverable row is
    reconsidered on every reconcile tick; after that the spacing doubles
    per 15 minutes of age, capped at 10 minutes. The schedule is derived
    purely from the row's age (no persisted cursor), so it survives
    restarts and lease failover and every replica computes the same
    answer.
  - Retry proposal cleanup for retained rows whose matching proposal
    could not be deleted at retain time.
  - Probe the chain once against the stored state commitment. A match
    (or an absent on-chain account) means nothing recoverable can have
    landed — the pass stops there, with no state reconstruction at all.
  - Only when the chain moved past the stored base: select the
    recoverable row whose submission-computed `new_commitment` equals
    the observed on-chain commitment (rows without a stored hint fall
    back to reconstruct-and-compare), reconstruct that path from the
    stored base — reconstruction remains mandatory, the hint alone never
    promotes — and require the recomputed commitment to equal the
    observed one before the same fenced promotion the candidate pass
    uses (auto-recovering an account whose stored state fell behind the
    chain). Recoverable rows may also form a chain (issue #17: a parked
    predecessor followed by its orphaned successors); when the stored
    hints link the stored base to the on-chain commitment through more
    than one row, that path is reconstructed hop by hop — every hop must
    reproduce its row's hint and the last the on-chain commitment — and
    promoted in order, base-first. Anything else waits for a later tick
    — the TTL is the only bound.
  - A new candidate submission at a retained or client-abandoned delta's
    nonce supersedes that row inside the submission transaction —
    without the supersede, the resubmission the abandon endpoint exists
    to enable would be refused forever at the nonce's unique
    constraint. Deltas are unique per `(account_id, nonce)` and
    admission requires chaining from the account's queue tail (the
    canonical head when nothing is queued), so same-nonce supersede is
    the only replacement path. The superseded row is moved to the
    `superseded_deltas` archive, not deleted (with retention disabled,
    `retained_ttl_seconds = 0`, nothing is reconciled and it is
    deleted): its transaction may still land, and the row is then the
    only record of that step. The reconcile pass treats archived rows as
    recoverable for the retention TTL, counted from the supersede, and
    prunes older ones; accounts holding archived rows are visited even
    when nothing else is recoverable. The recoverable-path walk backs
    out of a hop that leads nowhere, because an archived row and the row
    that replaced it share a nonce and a base and only the one that
    landed reaches the chain. Promoting an archived row writes it back
    as the canonical row at its nonce, in one locked, fenced write: only
    while the row now at that nonce is retained or client-abandoned
    (never over a candidate, which first diverges and is parked, or a
    canonical row), archiving the replaced row in turn, and gated on the
    stored state still sitting at its base. A retained row orphaned by
    an out-of-band base move (e.g. `configure`) can never promote — the
    base gate rules it out — and ages out through the TTL.

- Release on guardian switch, push path (issue #305): when a delta
  commits (optimistic mode) or canonicalizes (candidate mode) and the
  resulting state's guardian public key commitment differs from this
  server's ack key, the account is released (`released_at` set,
  `accounts.release` audit row with `detected_by: delta`). Switches that
  never reach the push path are covered by the release sweep, a separate
  background task described below.

EVM proposals are not processed by Miden canonicalization. They are stored in the EVM proposal store and deleted lazily when expired or when the configured EntryPoint nonce indicates finality.

#### Canonicalization worker (diagram)
```mermaid
sequenceDiagram
  autonumber
  participant T as Timer
  participant W as Worker
  participant M as Metadata
  participant ST as Storage
  participant N as Network
  T->>W: tick(full interval or fast promotion interval)
  alt full pass
    W->>M: list_with_pending_candidates()
    W->>ST: pull_candidate_deltas(account_id)\n(per account, nonce order)
  else promotion-only pass
    W->>ST: pull_recent_candidate_deltas(cutoff, cursor, page size)\n(oldest first, paginated until deadline)
  end
  loop selected candidates
    alt promotion-only pass
      W->>N: verify_commitment(account_id, stored new_commitment)
      alt claim matches on-chain
        W->>ST: pull_state(account_id)
        W->>N: apply_delta(prev_state, delta)\n(new_state, recomputed_commitment, nonce, auth bindings)
        alt recomputed commitment equals stored claim
          W->>ST: promote_candidate(new_state, canonical delta, new_auth?)\n(lease-fenced write)
        else reconstruction differs
          W->>W: leave candidate for full pass
        end
      else missing, wrong, or not landed
        W->>W: leave candidate for full pass
      end
    else full pass
      W->>ST: pull_state(account_id)
      W->>N: apply_delta(prev_state, delta)\n(new_state, expected_commitment, nonce, auth bindings)
      W->>N: verify_commitment(account_id, expected_commitment)
      alt on-chain matches expected commitment
        W->>ST: promote_candidate(new_state, canonical delta, new_auth?)\n(one lease-fenced write: state + delta status + auth + flag)
        ST-->>W: applied | stale_base | not_candidate | stale_lease\n(rejections leave no partial write)
      else on-chain still at prev_commitment (not landed)
        W->>W: defer (grace period), then consume retry budget
      else on-chain is the expected state plus the fee the transaction logged
        W->>N: settle_fee_from_chain(account_id, prev_commitment, delta, on_chain)
        W->>ST: promote_candidate(settled state, canonical delta with paid_fee, new_auth?)
      else diverged (matches neither)
        W->>ST: delete_delta + delete matching proposal\nclear pending-candidate flag (after confirmation)
      end
    end
  end
```

### State Machine
- candidate -> canonical | retained | discarded; retained -> canonical
  (reconciled) | superseded (archived by a new submission at its nonce) |
  dropped (TTL expiry); discarded{client_abandoned} -> canonical
  (late-landing reconcile, within the TTL) | superseded (new submission
  at its nonce); superseded -> canonical (late-landing reconcile, within
  the TTL from the supersede, replacing a retained or client-abandoned
  row at its nonce) | pruned (TTL expiry). Discarded and superseded
  deltas MUST NOT be returned by default APIs.

### Failure Handling
- Transient failures SHOULD be retried with backoff. Malformed candidates SHOULD be quarantined with logs/metrics.

### Concurrency
- Processing SHOULD be per-account sequential; multi-account processing MAY be parallel with bounded concurrency.
- The server processes accounts with bounded concurrency
  (`max_concurrent_accounts`, default 10); candidates within one account
  remain strictly sequential in nonce order, and every custody write is
  individually lease-fenced, so correctness does not depend on the bound.

## Guardian execution

A cosigner can hand a threshold-met, Guardian-executable proposal to Guardian, which proves,
submits and commits it. The request returns at once; everything from step 1 on runs in the
background under a per-account reservation held by a renewed, fenced lease.

### Refusals before anything is reserved
Guardian refuses synchronously, creating nothing, when the server offers no execution
(`GUARDIAN_PROVING_UNAVAILABLE`), the account is paused or released, the proposal is a guardian
switch, which only the client that registers the account at the new GUARDIAN and switches its
endpoint can execute (`GUARDIAN_PROPOSAL_EXECUTES_LOCALLY`, `meta.reason` `switch_guardian`),
the proposal stores no request (`GUARDIAN_PROPOSAL_MISSING_TRANSACTION_REQUEST`), another
execution holds the account
(`GUARDIAN_EXECUTION_CONFLICT`), a client candidate is pending, the proposal builds on a state other
than the account's current one (`commitment_mismatch`; the proposal can never execute),
the proposal's nonce is not the account's next nonce (`invalid_delta`, issue #518: the candidate
it would admit is labelled with that nonce, so only a proposal an earlier release recorded under
another label, such as a timestamp, meets this; create it again),
or the valid, distinct cosigner signatures fall short of the effective per-procedure threshold
(`GUARDIAN_PROPOSAL_NOT_READY`). The checks run in that order, so a proposal that must execute
locally is told so even while another execution holds the account. The worker holds the same rule
when it acknowledges the delta it reproduced: one that leaves the account at another nonce than the
proposal's fails as `GUARDIAN_EXECUTION_BINDING_MISMATCH` before the boundary.

A proposal is a guardian switch when it is labelled `switch_guardian` or when the
`TransactionSummary` the cosigners signed changes the guardian public key slot. The label is not
signed, so the signed summary decides: a switch labelled anything else is still refused.

A transaction that creates a private output note is executed like any other. Guardian already
holds the note: the stored request carries its recipient and the send script its assets. The
recipient learns the note from the note file a cosigner exports from the proposal
(`export_p2id_note_to_file` / `exportP2idNoteToFile`), whoever executed it. The proposal is
deleted once its delta is canonical, so the exporting cosigner keeps its copy from before
execution.

The execute payload is domain-separated from a signed status read of the same proposal (see
[Miden Request Signing](api.md#miden-request-signing)).

### The fourteen steps
1. Select the valid, distinct, currently registered cosigner signatures; invalid ones are
   ignored and counted.
2. Verify the stored envelope, decode the request, and check it is Guardian-executable: it
   declares the summary's bound block, carries its auth arguments with their preimage, the
   summary binds an approval expiration, and every consumed note is pinned. Stop if the chain
   tip is already at or past the approval expiration.
3. Check that the account's guardian slot holds the commitment of the key Guardian acknowledges
   with (`GUARDIAN_EXECUTION_ACCOUNT_INADMISSIBLE` otherwise: no number of cosigner signatures
   can authorize the transaction then).
   Take the chain tip as the reference block `R` and build the chain view at `R`, tracking the
   bound block and every authenticated note's creation block.
4. Reproduce the transaction unsigned at `R` and confirm it yields the signed summary.
5. Issue Guardian's acknowledgment through the internal path, which stores no candidate. On a
   server with policy modules the `before_transaction_approved` gate runs first, with the
   requester as submitter and the proposal's creator as proposer; a refusal fails the execution
   with `GUARDIAN_EXECUTION_MODULE_DENIED` or `GUARDIAN_EXECUTION_MODULE_UNAVAILABLE` and keeps
   the proposal.
6. Attach the cosigner signatures and the acknowledgment.
7. Execute the authorized transaction at `R`, loading public foreign accounts at `R`.
8. Re-check the executed notes against the summary and that the transaction has not expired.
9. Prove through the remote prover, retrying transient failures with capped backoff until
   the transaction's expiration.
10. Seal the transaction inputs to the validator encryption key after verifying its
    attestations.
11. Re-check that the account is still at the proposal's base, active, and guarded by this
    Guardian, and that the proven expiration is within the configured horizon. Read the tip
    again and refuse (`GUARDIAN_EXECUTION_EXPIRATION_REACHED`) unless at least 15 s of the
    transaction's window remain for the send, counted at the chain's block time measured from
    its own block timestamps, with 2 blocks below the expiration held in reserve.
12. **The no-retry boundary.** In one storage write, admit the candidate delta and record the
    submission evidence (transaction id, expected commitment, expiration block). The same write
    moves a parked (`retained` or client-abandoned) row at the candidate's nonce to the
    superseded-delta archive, from which reconciliation restores it if its transaction lands
    instead of Guardian's (the execution then resolves `GUARDIAN_EXECUTION_CANDIDATE_DISCARDED`);
    with retention disabled the row is deleted. Nothing after this point is proved or sent
    again.
13. Re-validate the fence; a worker that lost ownership sends nothing. A storage error here
    leaves ownership unknown, so the fenced claim is retried while the worker's lease is held
    and the send window is open. The window is checked before every claim and again after the
    one that succeeds, and the send uses whatever is left of it: the 15 s minimum gates crossing
    the boundary, not the send, since an attempt past the boundary that does not send loses its
    proposal while a late send can only land, be rejected or leave an outcome the chain settles.
14. Send the sealed, proven transaction once, waiting for the node's answer for up to 60 s and
    never past the window measured at step 11 (a node cut off mid-request drops the
    transaction). The worker keeps renewing its lease and reservation, recording `Sent`, while
    it waits, so reconciliation never takes over an attempt whose send is still in flight.

A failure before step 12 records a `failed` outcome with its code and releases the account;
the proposal stays executable. A definite rejection at step 14 deletes the candidate and the
proposal; no delta is kept with a `discarded` status. A refusal the node made before processing
the send (a rate limit that outlasted the client's retries, authentication, permission, an
unimplemented call, inputs sealed against an encryption key the validator no longer holds) is
`GUARDIAN_EXECUTION_SUBMISSION_NOT_PROCESSED`: the transaction cannot land,
so the candidate is deleted but the proposal is kept and can be executed again. An unknown outcome
leaves the execution `submitted`.

```mermaid
sequenceDiagram
    participant C as Cosigner
    participant G as Guardian
    participant P as Remote prover
    participant N as Miden node
    C->>G: POST /delta/proposal/execution
    G-->>C: 202 pending
    G->>N: chain tip, chain view at R
    G->>G: reproduce, acknowledge, execute at R
    G->>P: prove (retries while transient)
    G->>N: validator encryption key
    G->>G: step 12: candidate + submission evidence, atomically
    G->>N: submit once
    C->>G: GET /delta/proposal/execution
    G-->>C: submitted
    Note over G,N: canonicalization promotes the candidate once the chain agrees
    G-->>C: committed
```

### Reconciliation
Only promotion writes `committed`. When a worker's lease lapses, the reconciler takes the
reservation over by compare-and-set on its fence. Before the boundary it fails the attempt
(`GUARDIAN_EXECUTION_LEASE_EXPIRED`, or `GUARDIAN_EXECUTION_ABANDONED` on the first pass after a
restart). A storage outage longer than the lease, such as a database crash the Guardian process
survives, therefore reads `GUARDIAN_EXECUTION_LEASE_EXPIRED`; the two codes are retried the same
way. A process that is asked to stop (SIGTERM or Ctrl-C) refuses new executions as busy,
fails its own attempts short of the boundary with `GUARDIAN_EXECUTION_ABANDONED`, and gives
attempts past it up to 8 seconds to finish their send before exiting. An attempt still running
when that grace ends (one past the boundary still sending, or one whose local execution is on the
CPU and has not reached an await) is left to the lease and reconciliation, as after an
unplanned stop. After the boundary, reconciliation settles only from the chain:

- the account at the expected commitment: wait for promotion, write nothing;
- still at the base with the chain strictly past the expiration block: `GUARDIAN_EXECUTION_EXPIRED`;
- anywhere else, the account's transaction history from the reference block decides: a
  transaction reaching the expected commitment means it landed and the account moved on (a
  guardian switch needs no acknowledgment from this Guardian), so canonicalization promotes the
  candidate and the execution commits; a history covering the observed block without one is
  `GUARDIAN_EXECUTION_CANDIDATE_DISCARDED`; a history not yet covering it, or one that cannot be
  searched, waits;
- the chain unobservable: keep the reservation and try again next pass. Elapsed time never
  settles an execution.

A client `push_delta` is refused with `GUARDIAN_EXECUTION_CONFLICT` while a reservation is
active, and canonicalization never discards a candidate an execution owns. A promotion commits
the execution only when it brings the account to the execution's expected commitment; any
other delta promoted at the same nonce leaves the execution to reconciliation.

### Record retention
Once a day, starting a few minutes after startup, every replica that runs reconciliation deletes
the finished attempts (released, with an outcome) resolved more than
`GUARDIAN_EXECUTION_RECORD_RETENTION_DAYS` ago (default 30, `0` keeps them forever) whose proposal
is gone or that a newer attempt of the same proposal supersedes, with their submission evidence
and outcome, in bounded batches. An active attempt and the newest attempt of a proposal storage
still holds are never deleted, so the next attempt of a live proposal is still numbered one past
its newest and the latest execution of a live proposal stays readable. Only a deleted proposal
loses its last attempt, so a status read for a proposal whose records were deleted returns
`proposal_not_found`, as for any proposal storage no longer holds;
`GUARDIAN_EXECUTION_NOT_FOUND` is reserved for a proposal that exists and was never executed. The sweep is idempotent and needs no lease.

## Block watch

The part of the release sweep task (issue #585) that learns from the
chain which guarded accounts moved, instead of probing every account in
turn. It runs on the `release_sweep` lease holder, consumes the
configured node's committed blocks, and hands each guarded account that
moved to a state this server does not hold to the release sweep's
detectors as an **observation**. A commitment in a block is never
evidence of a switch by itself: the release still needs the detectors'
proof.

### Configuration
- Shipped defaults: `enabled = true`, `transport = auto`,
  `poll_seconds = 3`, `stall_seconds = 60`, `max_catchup_blocks =
  10000`, `ban_cooldown_seconds = 600`, `stream_retry_seconds = 600`,
  `max_attempts = 20`. Every value has a `GUARDIAN_BLOCK_WATCH_*` env
  override (see `docs/CONFIGURATION.md` for the bounds);
  `GUARDIAN_BLOCK_WATCH_ENABLED=false` is its kill switch; unset, it
  follows `GUARDIAN_RELEASE_SWEEP_ENABLED`. Observation
  visits share the release sweep's `max_rate_per_second`, and
  `recheck_seconds` is the base of their retry backoff.

### Behavior
- **Transports.** `BlockSubscription` (the node's server stream: it
  replays committed blocks from `block_from`, then streams each new one)
  over a channel of its own with no request deadline and HTTP/2
  keep-alive; or `GetBlockByNumber` for each block up to the tip, at most
  `poll_max_rate_per_second` while behind (a replay is spread out), the
  tip read every `poll_seconds` once caught up. In `auto` mode a stream the node
  does not serve to this caller (`UNIMPLEMENTED`, `PERMISSION_DENIED`,
  `UNAUTHENTICATED`) switches to polling for `stream_retry_seconds`; a
  stream closed for lag or refused for lack of a slot
  (`RESOURCE_EXHAUSTED`; the node then bans the caller for 10 minutes)
  switches to polling for `ban_cooldown_seconds`; any other failure
  reopens the stream after an exponential, jittered backoff (1 s
  doubling to 60 s), and five such failures in a row without a block
  switch to polling for `stream_retry_seconds`; the count outlives the
  cooldown, so a stream still failing when retried goes back to polling
  at its first failure. `stream` and `poll`
  modes never switch. The node must answer a subscription within
  `GUARDIAN_MIDEN_RPC_TIMEOUT_MS` or the open counts as a failure, and
  losing the lease stops an open still waiting. A task of its own drains
  the stream into a local queue of 64 blocks, so a briefly slow consumer
  never backs the node's per-subscriber buffer up.
- **Sequence.** Blocks are processed strictly in order from the cursor
  (`last processed block + 1`). A block out of sequence reopens the
  source from the cursor; no block is skipped or processed twice, but
  for one this server cannot decode: after five decode failures (on
  both transports in `auto` mode) it is skipped and one walk is
  requested to cover it.
  No block for `stall_seconds` while the chain tip is past the cursor
  reopens the source; an idle chain is not a stall. Block signatures,
  parent linkage and body commitments are not verified: the node is
  trusted for block contents as it is for `GetAccount` answers.
- **Per block**, with no chain RPC: the ids of the block's
  `updated_accounts` (private accounts included) go through one
  membership query (chunks of 1,000 ids) that sorts them like the
  rotation's filter: unreleased Miden accounts with no candidate in
  flight are sweepable; those with a candidate in flight are guarded
  too. One batched read compares them with their stored commitments:
  equal means this server's own transaction landed (nothing to do); for
  an account with a candidate in flight, the candidate's post-state
  means that candidate landed ahead of promotion (left to the push path;
  one more batched read, only when such an account moved); no stored
  state means an unfinished configuration (nothing to do); the
  post-state of one of the account's own canonical deltas means an old
  transaction of its own (a block replayed after downtime, or an
  optimistic commit ahead of the chain; one more batched read, only when
  something moved); anything else records an observation `(account_id,
  block_num, on_chain_commitment)`, idempotently, so a replayed block
  records nothing new. An entry the server cannot read (an account id or
  commitment of a newer protocol) is counted and requests one walk; the
  rest of the block is processed. Then the cursor moves to the block. A storage
  failure retries the same block; the cursor never moves past a block
  that was not fully processed.
- **Cursor policy.** With no cursor (the first start) or a cursor more
  than `max_catchup_blocks` behind the tip, block watch starts at the
  tip instead of replaying, and requests one walk of the rotation to
  cover the skipped blocks. So does a block the node no longer serves,
  and, on the filesystem backend, a restart (its observations were in
  memory). A requested walk starts no earlier than the request: at once
  when the rotation is idle, right after the current walk otherwise, and
  it runs even when the rotation is disabled. Requests are recorded
  (fenced, as a sequence number) until a walk that started after them
  completes, so a holder that gains the lease, or a restarted process,
  runs a walk its predecessor owed.
- **Chain resets.** The cursor records the genesis commitment the node
  reported. A node reporting another one (at start, or when a source is
  reopened), or reporting none on two reads where the cursor recorded
  one (the chains can no longer be told apart), means the cursor belongs
  to another chain; when the cursor recorded no genesis, so does a cursor
  more than 100 blocks past the tip (the node refuses to stream from it,
  `OUT_OF_RANGE`) or a tip that falls that far below the cursor while
  polling, and a genesis the node reports now is adopted. The cursor is
  then moved to the new tip (the one write that moves it back, fenced
  like the others) and one walk is requested. With the same genesis on
  both sides, a node far behind the cursor is waited for, up to an hour
  (a chain rebuilt from the same genesis looks the same), instead of
  rewinding the cursor to a lagging node's tip. A stream that fails with
  `INTERNAL` is asked about the next block directly: one at or below the
  tip the node no longer serves is skipped like an unavailable block. A
  poll that finds no block at or below the tip it read is asked about
  the same way. Either is skipped only once the node has not served the
  block for 30 s, asked again at each reopen: behind a load balancer the
  tip and the block can come from two replicas, one lagging the other,
  and an immediate second ask gets the same pair. A node far behind the
  cursor that catches up ends the wait: the next one starts its own
  hour.
- **Observation visits.** The release sweep's paced loop takes turns
  between due confirmation re-checks, due observations (the one due
  longest first, then the lowest block, so ones that keep coming back
  never hold a newer one back) and the rotation, never faster than `max_rate_per_second` in
  total. A visit re-reads the metadata row (a released or EVM row is
  done; one with a candidate in flight waits for the push path) and the
  stored commitment: equal to the observed one means
  the store caught up (only the stored state's own key is checked; the
  observation is history, so an open confirmation streak is left
  alone). Otherwise the observed commitment stands in for the
  head probe and the detectors run unchanged: the stored state's own
  key, the candidate match (a post-state equal to the observed
  commitment executed in the observed block, which is recorded as
  `switch_block_num`), then the storage read with its confirmations,
  later ones coming from re-checks as usual. A chain read from before
  the observed block (a node behind the feed) is no answer, and neither
  is a transaction history that ends before it. A checked observation is
  deleted. One that waits (a candidate of this server's in flight, or a
  foreign key awaiting confirmation, whose streak lives in the holder's
  memory) comes back after `recheck_seconds` and spends no attempt,
  however long the wait lasts (after about a day of blocks it is
  reported once, counted by `guardian_block_watch_observations_long_waiting`,
  and visited hourly). One whose visit could not check the
  account (a chain read failed or came from before the observed block,
  the store moved between two reads, or a release write found the
  stored state replaced) is retried after `recheck_seconds` doubling per
  attempt (at most 1 h), and after `max_attempts` dropped with a
  warning once one walk is recorded to cover the account. A requested
  walk that could not check every account stays owed: the accounts it
  could not check are visited again on their own, between the
  rotation's visits, after `recheck_seconds` doubling to 1 h, until each
  is checked, which completes the walk (a warning after five rounds).
  One that left more than 10,000 unchecked is walked again whole. Every
  walk request is counted by reason
  (`guardian_block_watch_walk_requests_total`).
- **Cluster state.** The cursor (`block_watch_cursor`, one row per
  network) and the observations (`block_watch_observations`) are shared
  Postgres tables. The cursor is written forward-only, in the same
  transaction as a check of the writer's `release_sweep` lease (the
  lease row held `FOR SHARE`); a refused write stops the holder, which
  gives the lease up. A successor resumes from the cursor and visits the
  observations its predecessor recorded. Guarded-account membership is
  the shared metadata table, so a `/configure` on any replica counts
  from the next block. Streaks, caches and the transport state stay in
  the holder's memory. The filesystem backend keeps the cursor in
  `<metadata dir>/block_watch/cursor.json` and the observations in
  memory.
- **Audit.** A release found from an observation carries `source:
  "block_watch"` and `observed_block_num` on its `accounts.release` row
  (also when a re-check of the streak the observation opened confirms
  it); rotation releases carry `source: "rotation"` and push-path ones
  `source: "push_path"`. `detected_by` is unchanged.

## Release sweep

A background task (issue #434), independent of the canonicalization
worker, that recognises guardian switches whose `SwitchGuardian` delta
never reached this server — the offline switch path, a failed
best-effort push, a client predating the push, a switch executed while
this server was unreachable — and releases the account exactly as the
push-path hook does. It also writes a push-path release whose own write
failed. Release detection is not latency-sensitive (an undetected switch
costs stale reads and dead pending proposals, never funds or custody),
so the sweep is deliberately slow and rate-bounded.

### Configuration
- Shipped defaults: `enabled = true`, `rotation_seconds = 21600` (6 h),
  `max_rate_per_second = 5`, `page_size = 100`, `recheck_seconds = 60`,
  `confirmations = 2`. Every value has a `GUARDIAN_RELEASE_SWEEP_*` env
  override (see `docs/CONFIGURATION.md` for the bounds).
  `GUARDIAN_RELEASE_SWEEP_ENABLED=false` turns the rotation off, and
  block watch with it unless `GUARDIAN_BLOCK_WATCH_ENABLED` is set. The
  task runs while block watch is enabled (it visits observations and
  walks the fleet when block watch asks for one walk). With both off,
  release detection relies on the push path alone.
- One replica holds the `release_sweep` lease (its own single-owner
  lease, renewed every 10 s with a 30 s TTL). A lost lease stops the
  loop; a panic in it stops the renewal too, so the lease expires and
  another replica takes over.

### Behavior
- **One paced loop.** The holder visits one account per turn: a due
  confirmation re-check, a due block watch observation, or the next
  account of the rotation. When several are due they take turns in that
  order, and two visits are never closer than `1 / max_rate_per_second`
  whatever their kind, so none can starve the others and together they
  never exceed the rate.
- **Rotation.** The walk covers every unreleased Miden account with no
  candidate in flight (the store filters both; the push path owns busy
  accounts) in `account_id` order, paced so it spreads over
  `rotation_seconds`: spacing = rotation / fleet size, recounted on every
  page refill, never below the rate floor. The cursor advances per
  visited account, so a slow node or a failed listing never skips
  accounts. A completed walk idles until `rotation_seconds` after it
  started; a fleet too large for one rotation at the rate bound simply
  takes longer. A rotation in which some accounts could not be checked
  (a failed visit, or a chain read deferred to a later visit) ends as
  `partial` rather than `completed`. Each visit reads the account's
  metadata row by id, never from the (possibly hours old) page.
- **Replica-local state.** The cursor, the confirmation streaks, the
  cached candidate post-states and history-search positions live in the
  lease holder's memory. A new holder (failover or restart) starts a
  fresh rotation and fresh streaks, which only delays a release.
- **Per visit**, cheapest first:
  1. Probe the chain once against the stored state commitment (the
     commitment alone is read from storage, without decrypting the
     state). An absent on-chain account has nothing to release.
  2. **The stored state itself**, whenever the account is on chain
     (parsed once per stored commitment). Its guardian key is this
     server's (as `/configure` validated) unless a promoted delta moved
     it and that delta's push-path release was never written, or this
     server's own ack key changed since. When it is not this server's,
     the newest canonical delta decides: if it produced the stored state
     and its ack signature verifies against this server's current key
     (the signature itself is checked, which every storage backend
     keeps), it was that switch, and the account is released with the
     evidence the push path would have written (`detected_by: delta`),
     however far the chain has moved since. Otherwise nothing is
     released: when the chain holds the stored state the account is
     reported as `own_key_mismatch`; when it moved on, the detectors
     below decide.
  3. **Chain moved past the stored base: candidate match.** The
     candidates are every pending proposal and every recoverable delta
     (`retained`, or `discarded { client_abandoned }` within
     `retained_ttl_seconds`) that chains from the stored base, directly
     or through other recoverable deltas. Their bases are the stored
     state and the end state of every recoverable delta chaining from
     it, each replayed with the same `apply_delta` canonicalization uses
     and required to reproduce the commitment the delta was admitted
     with: a switch delta parked behind another candidate (issue #504)
     starts from its predecessor's end state, and a proposal built on a
     state a retained delta reached by landing late starts from that
     delta's. A recoverable delta is applied to the base it was admitted
     on; a summary does not name its base, so a proposal is applied to
     every base (post-states computed once per candidate and base,
     failures included). A proposal counts whatever its label (the
     post-state's guardian key decides, not the client-written type) and
     whatever base it was recorded against: the candidate queue records
     a proposal against its tail, and with an empty queue against the
     stored state. The
     resulting commitment is looked for on chain: first at the head
     (free: the probe already read it), then — for post-states that move
     the guardian key away — in the account's transaction history
     (`SyncTransactions`, from genesis the first time, then resuming
     after the last searched block). Transaction headers are public for
     every account and never pruned, and only the **final** state
     commitment is compared (a new account's first transaction records
     an empty initial commitment). An exact commitment proves that
     candidate executed — a lagging node cannot invent it — so the
     account is released at once with `detected_by: proposal_match` (the
     proposal id) or `recoverable_delta` (the delta nonce) and, when
     found in the history, the block of the switch transaction. Once the
     release is persisted an executed proposal is finalized (deleted)
     like a proposal whose delta canonicalized; a failed write leaves it
     for the next visit. A recoverable delta row is left to the
     reconcile pass and its TTL. This needs no published storage, so it
     covers **private** accounts, including accounts that transacted
     again under the new guardian. If the history cannot be read the
     visit falls through to the storage read, and an account whose
     storage is private is deferred (`probe_failed`) rather than reported
     opaque.
  4. **Storage read**: the guardian public key map from the account's
     **published** on-chain storage (`GetAccount` with storage-map
     details), with the observed state's nonce and the block the node
     answered at. Private accounts publish no storage; for them the sweep
     records that it cannot tell (`storage_opaque`) rather than guessing.
     A storage read at the stored commitment contradicts the probe (one
     of the two reads lagged) and is no observation. A read of a state
     whose nonce is below the stored state's is not the chain moving on
     (the stored state has not landed yet, for example just re-onboarded
     after a switch back, or the node lags) and is never evidence
     (`chain_behind_stored`). A foreign key must be observed
     `confirmations` times, each at a strictly later block: the rotation
     visit is the first, and the account is re-checked every
     `recheck_seconds` until the key is confirmed or the streak closes.
     It is then released with `detected_by: chain_sweep` and the
     `on_chain_commitment` / `stored_commitment` pair.
  - **What counts as a switch.** A guardian key found on chain (or in an
    executed candidate's post-state) is foreign only when it is neither
    this server's current key nor the stored base's. In normal operation
    the two are the same key. A server whose own ack key changed (a new
    ack secret, or the ephemeral keys a non-prod server generates on
    every boot) sees its accounts still bound to the previous key:
    `own_key_mismatch`, a warning, never a release. A key equal to this
    server's is `still_bound` (the stored state lags the chain, issue
    #345 territory); no key at all is `no_binding`.
  - Every release write is conditional on the stored state still being
    the one the evidence was proved against, atomically with that check
    (Postgres: one transaction under the metadata row lock; filesystem:
    under the metadata store's lock). `/configure` clears a release the
    same way after storing a re-onboarded state the chain vouched for
    (the submitted state was checked to be the on-chain state), so such a
    re-onboarding racing a release never ends up released, while a release
    of a later state (a switch delta that replaced the re-onboarded one)
    stands. A configuration that skipped the chain read (a nonce-0 first
    state, or a stored cosigner re-registering the stored state of an
    account that was not released when the request started) clears a
    release written while it ran only once its state proves to be the chain
    head; otherwise the release stands and the request fails with
    `StateNotOnChain`, so its retry is held to the chain. The stored state itself is left as is;
    reads keep serving the last state this server verified.
  - The sweep ignores `paused_at` like the canonicalization passes:
    pause gates client mutations, the sweep records chain truth.
- The one transaction a guarded multisig executes without this server's
  signature is the guardian key rotation, so "chain moved past the
  stored base" is either that rotation or an acknowledged delta whose
  promotion never caught up; only the detectors above tell them apart,
  and the sweep never infers a switch from a commitment mismatch alone.
