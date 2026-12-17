# Components

## API

The API exposes a simple interface for operating states, deltas, and proposal coordination over HTTP and gRPC. Miden, the only supported network today, uses the state/delta paths and the delta proposal workflow. Per-account network configuration keeps room for other networks to be added later.

The operator dashboard surface is HTTP-only and lives under `/dashboard/*`. Authentication is established by the `/auth/*` challenge/sign flow, which sets a `guardian_operator_session` cookie. Read-only dashboard endpoints include the inventory/health summary (`GET /dashboard/info`), the always-paginated account list, the single-account detail and snapshot endpoints (`/dashboard/accounts/{id}` and `/dashboard/accounts/{id}/snapshot`), the per-account delta and proposal feeds, and the global cross-account delta and proposal feeds. Paginated endpoints use a cursor envelope `{ items, next_cursor }`. The dashboard error taxonomy is stable: `401 authentication_failed`, `404 account_not_found`, `400 invalid_cursor` / `invalid_limit` / `invalid_status_filter`, `503 data_unavailable` for transient read failures across the paginated endpoints, plus `400 unsupported_for_network` (an account whose network does not support the endpoint) and `503 account_data_unavailable` (missing or undecodable state) emitted specifically by the snapshot endpoint. The breaking changes in feature `005-operator-dashboard-metrics` (always-paginated `/dashboard/accounts`, removal of `total_count`, bare `DashboardAccountDetail` response without the `success`/`account` wrapper) are captured in `spec/api.md`.

## Metadata

- Stores per-account configuration required to authorise requests, dispatch network-specific behavior, and route to storage.
- Records: `account_id`, authentication policy, `network_config`, storage backend type, and timestamps. Replay-protection timestamps live in a dedicated `account_auth_state` store keyed by `(account_id, signer_commitment)` so the per-request CAS never rewrites account metadata. Stores migrated from account-scoped replay state retain a reserved account-level floor consulted for every first-seen signer.
- `network_config` is the durable source for account network identity.
- Miden account metadata is created by `/configure` with initial state and acknowledgement binding.
- Offers CRUD operations for metadata and a simple list operation to iterate accounts.
- Supports reverse lookup by Miden cosigner commitment (`find_by_cosigner_commitment`) so a recovering wallet holding only a signing key can resolve the account ID(s) it authorizes (see the `GET /state/lookup` endpoint). The Postgres backend serves this via a GIN index over `auth -> '<scheme>' -> 'cosigner_commitments'` (`jsonb_path_ops`); the filesystem backend serves it as a scan.

## Auth

- Miden request authentication is configured per account.
- Supported policies:
  - Miden Falcon RPO with an allowlist of `cosigner_commitments`.
  - Miden ECDSA with an allowlist of `cosigner_commitments`.
- Requests carry `x-pubkey`, `x-signature`, and `x-timestamp`.
- Miden verification derives a commitment from the supplied public key, checks it is authorised, and verifies the signature over `(account_id, timestamp, request_payload_digest)`.
- Replay protection: the signed timestamp is validated against a 300-second skew window and must be strictly greater than the `last_auth_timestamp` recorded for the same `(account, signer commitment)`. A CAS loss is surfaced as the retryable stable code `authentication_replay`; every other authentication failure is the terminal `authentication_failed`.
- The account-less lookup endpoint (`GET /state/lookup`, gRPC `GetAccountByKeyCommitment`) uses a dedicated signing primitive `LookupAuthMessage` whose digest is **domain-separated by construction** from the per-account `AuthRequestMessage` (a fixed RPO domain tag is prepended to the lookup digest input, and the array shapes differ in length and leading felts). A signature crafted under one shape cannot validate against the other in either direction. Lookup auth derives identity from the signature itself — Falcon signatures embed the public key, ECDSA signatures recover it via the recovery byte — and then enforces `commitment_of(derived_pk) == queried_key_commitment`. The `x-pubkey` header is sent for wire-format parity with per-account requests but not consulted on this path, so wallet signers that only expose a 32-byte commitment work without weakening proof-of-possession (the signature is what proves possession). New endpoints (including this one) emit failures via the structured `GuardianError` → `IntoResponse` envelope, NOT the legacy `get_state`-style 404-shaped body.

## Acknowledger

- Produces tamper-evident acknowledgements for accepted deltas.
- Current policy: sign the digest of `new_commitment` and return the signature in `ack_sig`.
- A public discovery endpoint exposes the server’s acknowledgement key (as a commitment) for clients to cache.

## Network

- Computes commitments, validates/executes deltas against the target network’s rules, and merges multiple deltas into a single snapshot payload.
- Dispatches behavior by account `network_config`.
- Miden is the only network kind today and owns the canonical state/delta path. `network_config` stays a tagged enum so other networks can be added later.
- Validates account identifiers and request credentials against network-owned state when applicable.
- Surfaces suggested auth updates (e.g., rotated cosigner commitments) so metadata remains aligned with the network.

## Observability

- Native Prometheus integration, opt-in via `GUARDIAN_METRICS_ENABLED`.
- A process-global metrics recorder collects counters, gauges, and histograms from instrumentation across the server: an HTTP middleware on the API router (request rate/latency/in-flight with route-template labels), a tower layer on the gRPC server (per-method counts, latency, and in-flight depth with the status code read from HTTP/2 trailers), a transparent decorator around the storage backend (per-operation latency and outcomes), outbound Miden chain-node RPC counters/latency, DB connection-pool saturation gauges for both the storage and metadata pools (labeled `pool`; postgres builds), and lifecycle counters in the canonicalization worker, proposal services, account creation, operator auth handlers, and the rate limiter.
- The text exposition is served from a dedicated listener (`GUARDIAN_METRICS_ADDR`, loopback by default) on a configurable path, outside the API router and its rate limiting/CORS. Optional shared-secret bearer-token guard (constant-time compare, `401` otherwise); TLS and network reachability are deployment concerns (reverse proxy / private network).
- Slow cross-account aggregates are published as gauges by a background refresher on a fixed interval; scrapes never read storage. A staleness timestamp gauge and a refresh-failure counter make degraded refresh observable.
- Label cardinality is strictly bounded by a declared taxonomy (`crates/server/src/metrics/names.rs`) with an enforced label-key allowlist; unbounded identifiers (account IDs, nonces, raw paths, IPs) never become labels.
- The metrics surface is operator-only and additive — not part of the client SDK contract. See `spec/api.md` (“Metrics Endpoint”) for the endpoint contract and full taxonomy.

## Storage

- Persists account snapshots and deltas.
- Provides efficient retrieval by account and nonce, plus range queries for canonicalisation.
- Stores pending Miden delta proposals in a per-account namespace keyed by proposal commitment.
- Miden proposals are deleted once their corresponding delta becomes canonical.
- Backends are pluggable (e.g., filesystem, database) without altering API semantics.
