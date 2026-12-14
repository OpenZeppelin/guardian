# Guardian

[![License: AGPL v3](https://img.shields.io/badge/License-AGPL_v3-blue.svg)](https://www.gnu.org/licenses/agpl-3.0)
[![CLA Assistant](https://github.com/OpenZeppelin/guardian/actions/workflows/cla.yml/badge.svg)](https://github.com/OpenZeppelin/guardian/actions/workflows/cla.yml)
[![OpenSSF Scorecard](https://api.securityscorecards.dev/projects/github.com/OpenZeppelin/guardian/badge)](https://api.securityscorecards.dev/projects/github.com/OpenZeppelin/guardian)
[![OpenSSF Best Practices](https://www.bestpractices.dev/projects/11427/badge)](https://www.bestpractices.dev/projects/11427)
[![Ask DeepWiki](https://deepwiki.com/badge.svg)](https://deepwiki.com/OpenZeppelin/guardian)

Warning: This is a work in progress.

> **Miden version baseline**: the Rust workspace tracks the unreleased Miden
> `next` line through git pins (`miden-protocol`, `miden-standards` and
> `miden-tx` at protocol `0a5cbc4`, `miden-client` at rust-sdk `ca8f4d7`, node
> protos at `629ddf2`). The TypeScript multisig SDK stays on `@miden-sdk/miden-sdk`
> 0.19.0 until a web SDK on that line ships, and does not interoperate with a
> server built from this workspace: the `next` line changes request auth
> hashing, Falcon keys, account encoding and procedure roots. Accounts and
> GUARDIAN stored data from earlier lines do not carry over; see
> [Troubleshooting](docs/TROUBLESHOOTING.md) and
> [Miden compatibility](docs/MIDEN_COMPATIBILITY.md#rust-on-the-miden-next-line-unreleased).

### Documentation

- [`docs/`](docs/README.md) — in-repo documentation hub. Start with
  [Concepts](docs/CONCEPTS.md) for the custody model and state/delta
  lifecycle, then [Quickstart](docs/QUICKSTART.md) (60-second hello)
  or [Local development](docs/LOCAL_DEV.md) (depth). Also covers
  [Production](docs/PRODUCTION.md) (supported production shape),
  [Configuration](docs/CONFIGURATION.md) (every env var),
  [Troubleshooting](docs/TROUBLESHOOTING.md), architecture (services
  and AWS deployment), the operator dashboard, the secrets runbook, and
  the multisig SDK guide.
- [`spec/`](spec/index.md) — protocol specification. Core concepts
  (State and Delta), components (API, Metadata, Auth, Acknowledger,
  Network, Storage), and key processes such as canonicalization. Start
  here to understand invariants, defaults, and extension points.

### Contributing

- [`CONTRIBUTING.md`](CONTRIBUTING.md) — picking work, branching, commit
  style, cross-layer change rules, testing, docs, CLA.
- [`AGENTS.md`](AGENTS.md) — operational guide and the mandatory
  contract-change workflow for changes touching the wire contract.
- [`SECURITY.md`](SECURITY.md) — private vulnerability disclosure.

### Project Structure

#### Rust Crates

- **[crates/server](crates/server/README.md)** - Server for managing private account states and deltas
  - Reproducible builds for binary verification and TEE deployment
- **[crates/client](crates/client/README.md)** - Client SDK for interacting with the GUARDIAN server
- **[crates/shared](crates/shared/README.md)** - Shared types and utilities
- **[crates/miden-rpc-client](crates/miden-rpc-client/README.md)** - Lightweight wrapper around Miden node RPC API - inspired in `miden-client` implementation.
- **[crates/miden-keystore](crates/miden-keystore/README.md)** - Keystore implementation for Miden cryptographic keys - inspired in `miden-client` implementation.

#### TypeScript Packages

- **[packages/guardian-client](packages/guardian-client/README.md)** - TypeScript HTTP client for GUARDIAN server
- **[packages/guardian-evm-client](packages/guardian-evm-client/README.md)** - TypeScript EVM client for GUARDIAN proposal workflows
- **[packages/guardian-operator-client](packages/guardian-operator-client/README.md)** - Lean TypeScript HTTP client for operator dashboard auth and account APIs
- **[packages/miden-multisig-client](packages/miden-multisig-client/README.md)** - TypeScript SDK for Miden multisig accounts with GUARDIAN integration

### Quick Start

See the [Server README](crates/server/README.md) for detailed API documentation and usage examples.

### Benchmarking

Server benchmark harness is in [crates/server/bench](crates/server/bench/README.md).
For env-driven benchmark network/canonicalization settings, apply the runtime code switch documented there.

### Configuration

#### Environment Variables

- `DATABASE_URL` - PostgreSQL connection URL (required only for explicit Postgres-backed runs)
- `GUARDIAN_KEYSTORE_PATH` - Keystore path for cryptographic keys (default: `/var/guardian/keystore`)
- `RUST_LOG` - Logging level (default: `info`)
  - Supports: `trace`, `debug`, `info`, `warn`, `error`
  - Module-specific: `RUST_LOG=server::jobs::canonicalization=debug`
- `GUARDIAN_RATE_LIMIT_ENABLED` - Enable or disable rate limiting on both transports (default: `true`)
- `GUARDIAN_RATE_BURST_PER_SEC` - Maximum requests per second (default: `10`)
- `GUARDIAN_RATE_PER_MIN` - Maximum requests per minute (default: `60`)
- `GUARDIAN_MAX_REQUEST_BYTES` - Maximum request body size in bytes (default: `1048576` = 1 MB)
- `GUARDIAN_MAX_PENDING_PROPOSALS_PER_ACCOUNT` - Maximum pending delta proposals per account (default: `20`)
- `GUARDIAN_EVM_RPC_URLS` - Comma-separated `chain_id=rpc_url` map for EVM proposal support
- `GUARDIAN_EVM_ENTRYPOINT_ADDRESS` - Shared EntryPoint address used for EVM proposal finality checks (single address across chains; defaults to EntryPoint v0.9 `0x433709009b8330fda32311df1c2afa402ed8d009`)

### Running

#### Running with Cargo

```bash
GUARDIAN_NETWORK_TYPE=MidenTestnet cargo run --bin server
```

`GUARDIAN_NETWORK_TYPE` (`MidenLocal`, `MidenDevnet`, `MidenTestnet`, `MidenCedar`, or `MidenMainnet`) is
required — the server refuses to start without it. A root `.env` file works
too; see [`docs/LOCAL_DEV.md`](docs/LOCAL_DEV.md#environment-file).

EVM proposal support is feature-gated. Default builds do not register EVM
routes. EVM-enabled servers use the domain-separated `/evm/auth/*`,
`/evm/accounts`, and `/evm/proposals*` routes.

```bash
GUARDIAN_NETWORK_TYPE=MidenTestnet \
GUARDIAN_EVM_RPC_URLS=31337=http://127.0.0.1:8545 \
GUARDIAN_EVM_ENTRYPOINT_ADDRESS=0x... \
cargo run -p guardian-server --features evm --bin server
```

#### Running with Docker Compose

The default compose file sets the container paths it needs, but you must
choose a network explicitly: `GUARDIAN_NETWORK_TYPE` has no default and the
server refuses to start without it. Set it in a root `.env` or export it in
your shell before starting:

```bash
echo "GUARDIAN_NETWORK_TYPE=MidenTestnet" > .env
docker compose up --build -d
```

For direct `cargo run` development, create a local `.env` as described in
[`docs/LOCAL_DEV.md`](docs/LOCAL_DEV.md#environment-file).

View logs:

```bash
docker compose logs -f
```

Stop services:

```bash
docker compose down
```

The HTTP server will be available at `http://localhost:3000`

The gRPC server will be available at `localhost:50051`

This default Compose flow uses the filesystem backend. If you need a local Postgres container for benchmark or explicit Postgres-backed runs, set `POSTGRES_PASSWORD` in `.env` and run with the [Postgres override](./docker-compose.postgres.yml):

```bash
docker compose -f docker-compose.yml -f docker-compose.postgres.yml up --build -d
```

### Testing

#### Rust Tests

Run the full workspace test suite:

```bash
cargo test --workspace
```

Feature-gated test groups:

```bash
# Run only integration tests
cargo test -p guardian-server --features integration

# Run only e2e tests
cargo test -p guardian-server --features e2e
```

Postgres-backed tests stay `#[ignore]` and need a live database, so they run
through their own script:

```bash
POSTGRES_PASSWORD=guardian docker compose -f docker-compose.postgres.yml up -d postgres
./scripts/test-postgres.sh
```

See [LOCAL_DEV.md](./docs/LOCAL_DEV.md#postgres-backed-tests) for the reset and
safety behaviour.

#### TypeScript Tests

```bash
cd packages
npm ci

npm test -w @openzeppelin/guardian-client
npm test -w @openzeppelin/guardian-evm-client
npm test -w @openzeppelin/guardian-operator-client
npm run build -w @openzeppelin/guardian-client
npm test -w @openzeppelin/miden-multisig-client
```
