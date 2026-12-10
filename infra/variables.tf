variable "aws_region" {
  description = "AWS region for deployment"
  type        = string
  default     = "us-east-1"
}

variable "cpu_architecture" {
  description = "CPU architecture for ECS tasks and the server image (X86_64 or ARM64)"
  type        = string
  default     = "X86_64"

  validation {
    condition     = contains(["X86_64", "ARM64"], var.cpu_architecture)
    error_message = "cpu_architecture must be X86_64 or ARM64."
  }
}

variable "stack_name" {
  description = "Base name for the deployment stack (e.g., guardian or psm)"
  type        = string
  default     = "guardian"
}

variable "deployment_stage" {
  description = "Deployment stage profile (dev or prod)"
  type        = string
  default     = "dev"

  validation {
    condition     = contains(["dev", "prod"], var.deployment_stage)
    error_message = "deployment_stage must be dev or prod."
  }
}

variable "server_image_uri" {
  description = "ECR image URI for guardian-server, including either a tag or an immutable digest"
  type        = string
}

variable "server_network_type" {
  description = "Miden network for the GUARDIAN server runtime (MidenLocal, MidenDevnet, MidenTestnet, MidenCedar, or MidenMainnet)"
  type        = string
  default     = "MidenTestnet"
}

variable "guardian_cors_allowed_origins" {
  description = "Comma-separated explicit HTTP origins allowed by Guardian CORS"
  type        = string
  default     = ""
}

variable "guardian_allowed_account_schemes" {
  description = "Comma-separated signature schemes new accounts may register with (falcon, ecdsa). Empty keeps the server default of every scheme; existing accounts are never affected"
  type        = string
  default     = ""
}

variable "vpc_id" {
  description = "VPC ID. If not specified, uses the default VPC"
  type        = string
  default     = ""
}

variable "subnet_ids" {
  description = "Subnet IDs for ECS tasks and ALB. If not specified, uses all subnets in the VPC"
  type        = list(string)
  default     = []
}

variable "rds_proxy_subnet_ids" {
  description = "Subnet IDs for RDS Proxy. If not specified, uses the shared subnet_ids after filtering region-specific unsupported RDS Proxy AZs"
  type        = list(string)
  default     = []
}

variable "postgres_db" {
  description = "Postgres database name"
  type        = string
  default     = ""
}

variable "postgres_user" {
  description = "Postgres username"
  type        = string
  default     = ""
}

variable "postgres_password" {
  description = "Postgres password"
  type        = string
  default     = ""
  sensitive   = true
}

variable "domain_name" {
  description = "Root domain name for the canonical HTTPS endpoint (e.g., example.com)"
  type        = string
  default     = "openzeppelin.com"
}

variable "subdomain" {
  description = "Subdomain for the canonical service hostname (e.g., guardian -> guardian.example.com). Empty uses the root domain."
  type        = string
  default     = "guardian"
}

variable "acm_certificate_arn" {
  description = "ACM certificate ARN for the canonical service hostname"
  type        = string
  default     = ""
}

variable "alias_subdomain" {
  description = "Migration-only legacy subdomain under domain_name pointing to the same ALB. Terraform manages its DNS record only when a DNS provider is configured; external DNS is supported. Leave empty for normal deployments."
  type        = string
  default     = ""
}

variable "alias_acm_certificate_arn" {
  description = "Migration-only ACM certificate ARN for the legacy hostname. When empty, acm_certificate_arn is reused and must cover both names."
  type        = string
  default     = ""
}

variable "route53_zone_id" {
  description = "Existing Route 53 hosted zone ID for the domain"
  type        = string
  default     = ""
}

variable "cloudflare_api_token" {
  description = "Cloudflare API token used to manage DNS"
  type        = string
  default     = ""
  sensitive   = true
}

variable "cloudflare_zone_id" {
  description = "Cloudflare zone ID for the domain"
  type        = string
  default     = ""
}

variable "cloudflare_proxied" {
  description = "Whether Cloudflare should proxy the DNS record"
  type        = bool
  default     = true
}

variable "alb_ingress_cidrs" {
  description = "CIDR blocks allowed to reach the ALB (used for ports 80/443)"
  type        = list(string)
  default     = ["0.0.0.0/0"]
}

variable "log_retention_days" {
  description = "CloudWatch log retention in days"
  type        = number
  default     = 7
}

variable "server_cpu" {
  description = "Optional override for the server task CPU units (default 2048 in prod, 512 otherwise)"
  type        = number
  default     = null
}

variable "server_memory" {
  description = "Optional override for the server task memory in MiB (default twice the CPU units: 4096 in prod, 1024 otherwise); must be a Fargate size for the CPU"
  type        = number
  default     = null
}

variable "server_desired_count" {
  description = "Optional override for the ECS service desired task count"
  type        = number
  default     = null
}

variable "server_autoscaling_enabled" {
  description = "Optional override to enable ECS service autoscaling"
  type        = bool
  default     = null
}

variable "server_autoscaling_min_capacity" {
  description = "Optional override for the ECS service autoscaling minimum task count"
  type        = number
  default     = null
}

variable "server_autoscaling_max_capacity" {
  description = "Optional override for the ECS service autoscaling maximum task count"
  type        = number
  default     = null
}

variable "server_autoscaling_cpu_target" {
  description = "Optional override for the ECS service CPU target-tracking percentage"
  type        = number
  default     = null
}

variable "server_autoscaling_memory_target" {
  description = "Optional override for the ECS service memory target-tracking percentage"
  type        = number
  default     = null
}

variable "rds_instance_class" {
  description = "Optional override for the RDS instance class for the managed PostgreSQL database"
  type        = string
  default     = ""
}

variable "rds_allocated_storage" {
  description = "Optional override for allocated RDS storage in GiB"
  type        = number
  default     = null
}

variable "rds_max_allocated_storage" {
  description = "Optional maximum allocated RDS storage in GiB for storage autoscaling"
  type        = number
  default     = null
}

variable "rds_engine_version" {
  description = "Optional PostgreSQL engine version override for RDS"
  type        = string
  default     = ""
}

variable "ca_initializer_image" {
  description = <<-EOT
    Minimal image used by the CA-bundle init container to write the Secrets
    Manager bundle into the shared volume. Defaults to Alpine from the public ECR
    mirror (avoids Docker Hub rate limits), digest-pinned for supply-chain
    consistency with the server Dockerfile. Refresh the digest with:
    `docker manifest inspect public.ecr.aws/docker/library/alpine:3.20`.
  EOT
  type        = string
  default     = "public.ecr.aws/docker/library/alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc"
}

variable "rds_ca_bundle_secret_arn" {
  description = <<-EOT
    ARN of a Secrets Manager secret whose SecretString is a PEM CA bundle the
    server trusts when connecting to Postgres. When set, an init container writes
    the bundle into a shared in-task volume and the server DATABASE_URL uses
    sslmode=verify-full&sslrootcert=<mounted path> (authenticated TLS); when empty
    the server falls back to sslmode=require (encrypted, unverified).

    The published image ships no CA bundle (it stays provider-neutral); the bundle
    is delivered at deploy time via the init container, so nothing is baked into
    the image and the app never fetches it. For RDS the secret MUST contain BOTH
    the Amazon RDS CA roots AND the Amazon Trust Services roots (concatenated),
    because the RDS Proxy endpoint (prod default) presents an ACM certificate
    chaining to Amazon Trust Services while a direct instance chains to the RDS CA
    roots. Verification fails closed at startup if the bundle is missing or
    malformed.
  EOT
  type        = string
  default     = ""

  validation {
    condition = (
      var.rds_ca_bundle_secret_arn == "" ||
      can(regex("^arn:aws[a-z-]*:secretsmanager:[a-z0-9-]+:[0-9]{12}:secret:.+$", trimspace(var.rds_ca_bundle_secret_arn)))
    )
    error_message = "rds_ca_bundle_secret_arn must be empty or a valid Secrets Manager secret ARN."
  }
}

variable "rds_backup_retention_days" {
  description = "Backup retention in days for RDS"
  type        = number
  default     = 7
}

variable "rds_deletion_protection" {
  description = "Optional override for RDS deletion protection; defaults to true in prod, false otherwise"
  type        = bool
  default     = null
}

variable "rds_skip_final_snapshot" {
  description = "Optional override for skipping the final snapshot when destroying RDS; defaults to false in prod, true otherwise"
  type        = bool
  default     = null
}

variable "rds_multi_az" {
  description = "Optional override for Multi-AZ deployment. Defaults to true in prod workspaces."
  type        = bool
  default     = null
}

variable "rds_publicly_accessible" {
  description = "Whether the RDS instance should be publicly accessible"
  type        = bool
  default     = false
}

variable "rds_proxy_enabled" {
  description = "Optional override to enable RDS Proxy"
  type        = bool
  default     = null
}

variable "rds_proxy_route_database_url" {
  description = "Optional override to route the server DATABASE_URL secret through the RDS Proxy endpoint when the proxy exists"
  type        = bool
  default     = null
}

variable "guardian_rate_burst_per_sec" {
  description = "Optional override for the Guardian burst rate limit (HTTP and gRPC)"
  type        = number
  default     = null
}

variable "guardian_rate_per_min" {
  description = "Optional override for the Guardian sustained rate limit (HTTP and gRPC)"
  type        = number
  default     = null
}

variable "guardian_dashboard_commitment_rate_burst_per_sec" {
  description = "Optional override for the fleet-wide dashboard per-commitment burst rate limit"
  type        = number
  default     = null

  validation {
    condition = (
      var.guardian_dashboard_commitment_rate_burst_per_sec == null ||
      (
        var.guardian_dashboard_commitment_rate_burst_per_sec >= 1 &&
        var.guardian_dashboard_commitment_rate_burst_per_sec <= 4294967295 &&
        floor(var.guardian_dashboard_commitment_rate_burst_per_sec) == var.guardian_dashboard_commitment_rate_burst_per_sec
      )
    )
    error_message = "guardian_dashboard_commitment_rate_burst_per_sec must be an integer between 1 and 4294967295 when set."
  }
}

variable "guardian_dashboard_commitment_rate_per_min" {
  description = "Optional override for the fleet-wide dashboard per-commitment sustained rate limit"
  type        = number
  default     = null

  validation {
    condition = (
      var.guardian_dashboard_commitment_rate_per_min == null ||
      (
        var.guardian_dashboard_commitment_rate_per_min >= 1 &&
        var.guardian_dashboard_commitment_rate_per_min <= 4294967295 &&
        floor(var.guardian_dashboard_commitment_rate_per_min) == var.guardian_dashboard_commitment_rate_per_min
      )
    )
    error_message = "guardian_dashboard_commitment_rate_per_min must be an integer between 1 and 4294967295 when set."
  }
}

variable "guardian_max_replicas" {
  description = <<-EOT
    Optional override for GUARDIAN_MAX_REPLICAS, the maximum replica capacity the
    server divides rate limits by. Defaults to the greater of desired count and
    autoscaling maximum when autoscaling is enabled, or the desired count
    otherwise. Drives rate-limit partitioning only (coordination mode is
    backend-derived). An explicit override is clamped up to that steady-state
    capacity. Rolling deployments may temporarily allow up to
    deployment_maximum_percent / 100 times the configured fleet-wide limit.
  EOT
  type        = number
  default     = null

  validation {
    condition = (
      var.guardian_max_replicas == null ||
      (var.guardian_max_replicas >= 1 && floor(var.guardian_max_replicas) == var.guardian_max_replicas)
    )
    error_message = "guardian_max_replicas must be an integer >= 1 when set."
  }
}

variable "server_deployment_maximum_percent" {
  description = <<-EOT
    ECS deployment_maximum_percent for the server service: the ceiling, as a
    percentage of desired count, on tasks that may run concurrently during a
    rolling deploy. Because GUARDIAN_MAX_REPLICAS uses steady-state capacity,
    the fleet-wide rate allowance may temporarily scale by this percentage
    during a rollout. Must exceed 100 and, after ECS rounds the resulting task
    count down, allow at least one task above the minimum positive desired
    capacity (including autoscaling minimum capacity). The ECS service
    precondition enforces this because deployment_minimum_healthy_percent is
    100.
  EOT
  type        = number
  default     = 200

  validation {
    condition = (
      var.server_deployment_maximum_percent > 100 &&
      var.server_deployment_maximum_percent <= 200 &&
      floor(var.server_deployment_maximum_percent) == var.server_deployment_maximum_percent
    )
    error_message = "server_deployment_maximum_percent must be an integer in (100, 200]."
  }
}

variable "guardian_rate_limit_enabled" {
  description = "Optional override to enable or disable Guardian rate limiting (HTTP and gRPC)"
  type        = bool
  default     = null
}

variable "guardian_operator_public_keys_secret_arn" {
  description = "Secrets Manager secret ARN containing a JSON array of serialized Falcon public keys allowed to authenticate as dashboard operators"
  type        = string
  default     = ""
}

variable "guardian_evm_allowed_chain_ids_secret_arn" {
  description = "Secrets Manager secret ARN containing comma-separated EVM chain IDs allowed by the server"
  type        = string
  default     = ""
}

variable "guardian_ack_ecdsa_kms_key_arn" {
  description = "KMS key ARN for the hosted ECDSA ACK signer backend. When set, the ECS task is granted kms:Sign and kms:GetPublicKey on this key, and the ECDSA ACK secret in Secrets Manager is no longer required."
  type        = string
  default     = ""
}

variable "guardian_evm_allowed_chain_ids" {
  description = "Comma-separated EVM chain IDs allowed by the server; when set, Terraform creates a Secrets Manager secret containing this value"
  type        = string
  default     = ""
  sensitive   = true

  validation {
    condition     = var.guardian_evm_allowed_chain_ids == "" || can(regex("^\\s*[0-9]+(\\s*,\\s*[0-9]+)*\\s*$", var.guardian_evm_allowed_chain_ids))
    error_message = "guardian_evm_allowed_chain_ids must be a comma-separated list of numeric chain IDs."
  }
}

variable "guardian_evm_rpc_urls_secret_arn" {
  description = "Secrets Manager secret ARN containing comma-separated chain_id=url EVM RPC entries"
  type        = string
  default     = ""
}

variable "guardian_ack_falcon_secret_name" {
  description = "Secrets Manager secret name holding the Falcon ACK signing key (prod only). Defaults to $${stack_name}/server/ack-falcon-secret-key when empty; override to pin a stack at a pre-existing legacy secret name."
  type        = string
  default     = ""
}

variable "guardian_ack_ecdsa_secret_name" {
  description = "Secrets Manager secret name holding the ECDSA ACK signing key (prod only). Defaults to $${stack_name}/server/ack-ecdsa-secret-key when empty; override to pin a stack at a pre-existing legacy secret name."
  type        = string
  default     = ""
}

variable "guardian_storage_encryption_secret_name" {
  description = "Secrets Manager secret name holding the storage encryption key document ({active, keys}). When set (prod only), the ECS task is granted secretsmanager:GetSecretValue on it and GUARDIAN_STORAGE_ENCRYPTION_KEY_SECRET_ID is injected, enabling encryption at rest. Empty leaves storage in plaintext at rest."
  type        = string
  default     = ""
}

variable "guardian_dashboard_cursor_secret_name" {
  description = "Secrets Manager secret name holding the 64-hex dashboard pagination cursor secret (prod only). Defaults to $${stack_name}/server/dashboard-cursor-secret when empty. The secret must exist before planning or deploying prod."
  type        = string
  default     = ""
}

variable "guardian_evm_rpc_urls" {
  description = "Comma-separated chain_id=url EVM RPC entries; when set, Terraform creates a Secrets Manager secret containing this value"
  type        = string
  default     = ""
  sensitive   = true
}

variable "guardian_evm_entrypoint_address" {
  description = "Shared EVM EntryPoint address used for every configured EVM chain"
  type        = string
  default     = ""

  validation {
    condition     = var.guardian_evm_entrypoint_address == "" || can(regex("^0x[0-9a-fA-F]{40}$", var.guardian_evm_entrypoint_address))
    error_message = "guardian_evm_entrypoint_address must be a 20-byte 0x-prefixed hex address."
  }
}

variable "guardian_operator_public_keys" {
  description = "Serialized Falcon public keys allowed to authenticate as dashboard operators; when set, Terraform creates a Secrets Manager secret containing this JSON array"
  type        = list(string)
  default     = []
}

variable "guardian_db_pool_max_size" {
  description = "Optional override for the Guardian storage DB pool maximum size"
  type        = number
  default     = null
}

variable "guardian_metadata_db_pool_max_size" {
  description = "Optional override for the Guardian metadata DB pool maximum size"
  type        = number
  default     = null
}

variable "guardian_canonicalization_max_concurrent_accounts" {
  description = <<-EOT
    Optional override for GUARDIAN_CANONICALIZATION_MAX_CONCURRENT_ACCOUNTS, how many
    accounts one canonicalization pass processes in parallel (1 = fully sequential).
    Defaults to 50 in prod (which runs behind RDS Proxy), 10 otherwise. Most
    of each account's wall clock is a chain RPC that holds no DB connection,
    so this may exceed guardian_db_pool_max_size; write bursts queue briefly
    at the pool instead of failing.
  EOT
  type        = number
  default     = null
  validation {
    condition = var.guardian_canonicalization_max_concurrent_accounts == null ? true : (
      var.guardian_canonicalization_max_concurrent_accounts >= 1 &&
      floor(var.guardian_canonicalization_max_concurrent_accounts) ==
      var.guardian_canonicalization_max_concurrent_accounts
    )
    error_message = "guardian_canonicalization_max_concurrent_accounts must be a positive integer when provided."
  }
}

variable "guardian_canonicalization_fast_promotion_enabled" {
  description = "Whether ECS enables the recent-candidate fast promotion pass"
  type        = bool
  default     = true
}

variable "guardian_max_pending_candidates_per_account" {
  description = <<-EOT
    Optional override for GUARDIAN_MAX_PENDING_CANDIDATES_PER_ACCOUNT, how many
    chained candidate deltas one account may hold in flight (issue #17). Unset
    keeps the server default, 1: one in-flight candidate per account, so a
    client waits for each transaction to canonicalize before pushing the next.
    2 to 16 opts in to queueing, which lets a wallet submit back-to-back
    transactions without that wait.
  EOT
  type        = number
  default     = null
  validation {
    condition = var.guardian_max_pending_candidates_per_account == null ? true : (
      var.guardian_max_pending_candidates_per_account >= 1 &&
      var.guardian_max_pending_candidates_per_account <= 16 &&
      floor(var.guardian_max_pending_candidates_per_account) == var.guardian_max_pending_candidates_per_account
    )
    error_message = "guardian_max_pending_candidates_per_account must be an integer between 1 and 16 when provided."
  }
}

variable "guardian_release_sweep_enabled" {
  description = <<-EOT
    Whether the release sweep rotation walks the fleet
    (GUARDIAN_RELEASE_SWEEP_ENABLED). false turns the walk off, and block
    watch with it unless guardian_block_watch_enabled is set; with both off,
    release detection relies on the push path alone.
  EOT
  type        = bool
  default     = true
}

variable "guardian_startup_account_recovery" {
  description = <<-EOT
    Whether the server checks its account records before it opens its
    listeners (GUARDIAN_STARTUP_ACCOUNT_RECOVERY): off, dry-run (reports what
    it would change and writes nothing) or apply. Any value but off also
    lengthens the container health check start period and the load balancer
    grace period, so a task is not replaced while the check keeps the
    listeners closed. For apply the operator arranges the rest: the server
    skips the check unless it runs as a single task, and the deploy must not
    overlap an older task. Before the deploy that turns this on, apply
    server_autoscaling_enabled = false with server_desired_count = 0 and wait
    for the tasks to stop, then deploy with server_desired_count = 1. Set it
    back to off once the check has completed.
  EOT
  type        = string
  default     = "off"

  validation {
    condition     = contains(["off", "dry-run", "apply"], var.guardian_startup_account_recovery)
    error_message = "guardian_startup_account_recovery must be off, dry-run or apply."
  }
}

variable "guardian_block_watch_enabled" {
  description = <<-EOT
    Whether block watch runs (GUARDIAN_BLOCK_WATCH_ENABLED): the committed-block
    feed that detects guardian switches at block cadence. false leaves
    detection to the push path and the release sweep rotation. Unset (null)
    follows guardian_release_sweep_enabled, so a stack that turned the
    release sweep off does not start block watch by upgrading.
  EOT
  type        = bool
  default     = null
}

variable "guardian_block_watch_transport" {
  description = "GUARDIAN_BLOCK_WATCH_TRANSPORT: auto (the node's block stream, polling when it is unavailable), stream, or poll"
  type        = string
  default     = "auto"
  validation {
    condition     = contains(["auto", "stream", "poll"], var.guardian_block_watch_transport)
    error_message = "guardian_block_watch_transport must be auto, stream, or poll."
  }
}

variable "guardian_release_sweep_rotation_seconds" {
  description = "Optional override for GUARDIAN_RELEASE_SWEEP_ROTATION_SECONDS, the target time for one walk of the fleet (server default 21600)"
  type        = number
  default     = null
  validation {
    condition = var.guardian_release_sweep_rotation_seconds == null ? true : (
      var.guardian_release_sweep_rotation_seconds >= 1 &&
      var.guardian_release_sweep_rotation_seconds <= 2592000 &&
      floor(var.guardian_release_sweep_rotation_seconds) == var.guardian_release_sweep_rotation_seconds
    )
    error_message = "guardian_release_sweep_rotation_seconds must be an integer between 1 and 2592000 when provided."
  }
}

variable "guardian_release_sweep_max_rate_per_second" {
  description = "Optional override for GUARDIAN_RELEASE_SWEEP_MAX_RATE_PER_SECOND, the cap on sweep account visits per second, i.e. its share of chain-node RPC capacity (server default 10)"
  type        = number
  default     = null
  validation {
    condition = var.guardian_release_sweep_max_rate_per_second == null ? true : (
      var.guardian_release_sweep_max_rate_per_second >= 1 &&
      var.guardian_release_sweep_max_rate_per_second <= 1000 &&
      floor(var.guardian_release_sweep_max_rate_per_second) == var.guardian_release_sweep_max_rate_per_second
    )
    error_message = "guardian_release_sweep_max_rate_per_second must be an integer between 1 and 1000 when provided."
  }
}

variable "guardian_log_format" {
  description = "Log output format for GUARDIAN_LOG_FORMAT (text, json, compact). json enables flattened JSON for CloudWatch Logs Insights"
  type        = string
  default     = "json"

  validation {
    condition     = contains(["text", "json", "compact"], lower(trimspace(var.guardian_log_format)))
    error_message = "guardian_log_format must be text, json, or compact."
  }
}

variable "guardian_metrics_enabled" {
  description = <<-EOT
    Whether the Guardian server exposes its Prometheus metrics endpoint inside
    the ECS task. The endpoint binds loopback inside the task's network
    namespace and is never reachable via the ALB or security groups; an
    externally scraped setup would additionally require an explicit bind
    address, restricted security-group access, and a bearer token — none of
    which this module configures. Disabling also disables the CloudWatch
    export pipeline (there is nothing to scrape).
  EOT
  type        = bool
  default     = true
}

variable "cloudwatch_metrics_enabled" {
  description = <<-EOT
    Whether the deployment ships the metrics endpoint's data to CloudWatch:
    runs the ADOT Collector sidecar that scrapes it and exports EMF metrics,
    and creates the EMF log group, IAM policy, CloudWatch dashboard, and
    alarms. Effective only while guardian_metrics_enabled is true — the
    export pipeline cascades off with the endpoint, so disabling the
    endpoint alone turns everything off. Disable just this flag to keep the
    (loopback-only) endpoint without publishing CloudWatch custom metrics —
    useful only for an alternative in-task collector unless the module is
    customized with a routable bind address, security-group access, and a
    bearer token.
  EOT
  type        = bool
  default     = true
}

variable "adot_image" {
  description = <<-EOT
    AWS Distro for OpenTelemetry Collector image for the metrics sidecar,
    digest-pinned for supply-chain consistency with the server Dockerfile.
    Refresh the digest with:
    `docker manifest inspect public.ecr.aws/aws-observability/aws-otel-collector:<tag>`.
    When bumping, verify metric-name normalization stays off (the
    receiver config pins `trim_metric_suffixes = false`; check the gate
    has not been renamed or force-enabled): with normalization on,
    counters lose their `_total` suffix and stop matching the awsemf
    declarations, silently blanking counter widgets and starving every
    notBreaching alarm — while `guardian_build_info` (a gauge, no
    suffix) keeps the metrics-missing heartbeat green. Verify with
    `aws cloudwatch list-metrics` after any image bump; metrics-missing
    does NOT catch partial selection drift.
  EOT
  type        = string
  default     = "public.ecr.aws/aws-observability/aws-otel-collector:v0.49.0@sha256:d2bdfff2c377c3d71d78bd5d9ce9862fd535b12134a5739d87a07801297cf9fd"
}

variable "metrics_namespace" {
  description = "CloudWatch namespace for Guardian application metrics. Defaults to <Title(stack_name)>/Server (e.g. Guardian/Server), keeping stacks in the same account separate."
  type        = string
  default     = ""
}

variable "alarm_actions" {
  description = "ARNs (e.g. SNS topics) notified when a Guardian CloudWatch alarm transitions to ALARM or back to OK. Appended to the Terraform-managed topic when alarm_notifications_enabled is true; with neither, alarms are visible in the console only."
  type        = list(string)
  default     = []
}

variable "alarm_notifications_enabled" {
  description = <<-EOT
    Whether Terraform provisions an SNS topic (<stack_name>-alarms) and routes
    every Guardian CloudWatch alarm's ALARM and OK transitions to it, in
    addition to any alarm_actions ARNs. Effective only while the metrics
    pipeline (cloudwatch_metrics_enabled) is on, since that is what creates
    the alarms. Set alarm_slack_workspace_id and alarm_slack_channel_id to
    deliver the topic to a Slack channel.
  EOT
  type        = bool
  default     = false
}

variable "alarm_slack_workspace_id" {
  description = <<-EOT
    Slack workspace (team) ID, e.g. T0123456789, that Amazon Q Developer in
    chat applications has been authorized for in this AWS account (a one-time
    console step; the ID is shown on the workspace details page). Together
    with alarm_slack_channel_id, creates a channel configuration subscribed
    to the managed alarm topic; requires alarm_notifications_enabled.
  EOT
  type        = string
  default     = ""

  validation {
    condition     = var.alarm_slack_workspace_id == "" || can(regex("^[A-Z0-9]+$", var.alarm_slack_workspace_id))
    error_message = "alarm_slack_workspace_id must be a Slack workspace ID (e.g. T0123456789), not a name or URL."
  }
}

variable "alarm_slack_channel_id" {
  description = <<-EOT
    Slack channel ID, e.g. C0123456789, that receives this stack's alarm
    notifications (public or private; the Amazon Q app must be invited to
    the channel). Use one channel per environment so the destination itself
    carries the environment context.
  EOT
  type        = string
  default     = ""

  validation {
    condition     = var.alarm_slack_channel_id == "" || can(regex("^[A-Z0-9]+$", var.alarm_slack_channel_id))
    error_message = "alarm_slack_channel_id must be a Slack channel ID (e.g. C0123456789), not a channel name."
  }
}

variable "alarm_error_rate_threshold_percent" {
  description = "Error-rate percentage above which the HTTP 5xx and gRPC error alarms fire"
  type        = number
  default     = 5

  validation {
    condition     = var.alarm_error_rate_threshold_percent > 0 && var.alarm_error_rate_threshold_percent <= 100
    error_message = "alarm_error_rate_threshold_percent must be in (0, 100]."
  }
}

variable "alarm_p99_latency_threshold_seconds" {
  description = "ALB p99 target response time in seconds above which the p99 latency alarm fires"
  type        = number
  default     = 2

  validation {
    condition     = var.alarm_p99_latency_threshold_seconds > 0
    error_message = "alarm_p99_latency_threshold_seconds must be positive."
  }
}

variable "alarm_latency_threshold_seconds" {
  description = "Average HTTP request latency in seconds above which the latency alarm fires"
  type        = number
  default     = 1

  validation {
    condition     = var.alarm_latency_threshold_seconds > 0
    error_message = "alarm_latency_threshold_seconds must be positive."
  }
}

variable "alarm_cpu_threshold_percent" {
  description = "ECS service average CPU utilization percentage above which the saturation alarm fires. Keep above the autoscaling CPU target so scaling reacts first."
  type        = number
  default     = 85

  validation {
    condition     = var.alarm_cpu_threshold_percent > 0 && var.alarm_cpu_threshold_percent <= 100
    error_message = "alarm_cpu_threshold_percent must be in (0, 100]."
  }
}

variable "alarm_memory_threshold_percent" {
  description = "ECS service average memory utilization percentage above which the saturation alarm fires. Keep above the autoscaling memory target so scaling reacts first."
  type        = number
  default     = 90

  validation {
    condition     = var.alarm_memory_threshold_percent > 0 && var.alarm_memory_threshold_percent <= 100
    error_message = "alarm_memory_threshold_percent must be in (0, 100]."
  }
}

variable "alarm_module_fail_open_threshold" {
  description = "Policy module evaluations skipped because the module failed and its instance has on_error = allow (dry-run checks included), per 5-minute period, above which the module-fail-open alarm fires. 0 fires on any. Only created when guardian_modules_config is set."
  type        = number
  default     = 0

  validation {
    condition     = var.alarm_module_fail_open_threshold >= 0
    error_message = "alarm_module_fail_open_threshold must be zero or positive."
  }
}

variable "alarm_execution_failures_threshold" {
  description = "Operator-side Guardian execution failures (PROVING_FAILED, NODE_UNAVAILABLE, CHAIN_INCONSISTENT, SEALING_FAILED, ACKNOWLEDGEMENT_FAILED) per 5-minute period above which the execution-failures alarm fires. 0 fires on any such failure."
  type        = number
  default     = 1

  validation {
    condition     = var.alarm_execution_failures_threshold >= 0
    error_message = "alarm_execution_failures_threshold must not be negative."
  }
}

variable "alarm_execution_observation_outage_threshold_seconds" {
  description = "Seconds Guardian may be unable to observe the chain for a submitted execution before the execution-observation-outage alarm fires"
  type        = number
  default     = 300

  validation {
    condition     = var.alarm_execution_observation_outage_threshold_seconds > 0
    error_message = "alarm_execution_observation_outage_threshold_seconds must be positive."
  }
}

variable "alarm_execution_reservation_age_threshold_seconds" {
  description = "Age in seconds of the oldest active execution reservation above which the execution-reservation-age alarm fires. The default sits above 256 blocks of block time plus the execution lease, so a normal submitted execution settles first; raise it with guardian_execution_lease_secs or guardian_execution_expiration_horizon_blocks."
  type        = number
  default     = 1800

  validation {
    condition     = var.alarm_execution_reservation_age_threshold_seconds > 0
    error_message = "alarm_execution_reservation_age_threshold_seconds must be positive."
  }
}

variable "cloudwatch_log_alarms_enabled" {
  description = <<-EOT
    Whether CloudWatch Logs metric filters count the server's ERROR (and,
    with the dashboard, WARN) log lines under <metrics_namespace>/Logs and
    an alarm fires on sustained ERROR output. Independent of the metrics
    pipeline. Requires
    guardian_log_format = json (plan-time check); set to false to run text
    or compact logs. See docs/SERVER_AWS_DEPLOY.md#log-level-alarms.
  EOT
  type        = bool
  default     = true
}

variable "alarm_log_error_threshold" {
  description = "ERROR-level server log lines per 5-minute period above which the log-errors alarm fires when exceeded in two consecutive periods. 0 fires on any sustained ERROR output."
  type        = number
  default     = 0

  validation {
    condition     = var.alarm_log_error_threshold >= 0 && floor(var.alarm_log_error_threshold) == var.alarm_log_error_threshold
    error_message = "alarm_log_error_threshold must be a non-negative integer."
  }
}

# Resource naming
variable "cluster_name" {
  description = "ECS cluster name"
  type        = string
  default     = ""
}

variable "server_service_name" {
  description = "Server ECS service name"
  type        = string
  default     = ""
}

variable "alb_name" {
  description = "ALB name"
  type        = string
  default     = ""
}

variable "target_group_name" {
  description = "ALB target group name for the server"
  type        = string
  default     = ""
}

variable "alb_security_group_name" {
  description = "Security group name for the ALB"
  type        = string
  default     = ""
}

variable "server_security_group_name" {
  description = "Security group name for the server service"
  type        = string
  default     = ""
}

variable "postgres_security_group_name" {
  description = "Security group name for the managed PostgreSQL database"
  type        = string
  default     = ""
}

variable "task_execution_role_name" {
  description = "IAM role name for ECS task execution"
  type        = string
  default     = ""
}

variable "task_role_name" {
  description = "IAM role name for ECS task runtime"
  type        = string
  default     = ""
}

variable "server_task_family" {
  description = "Task definition family name for the server"
  type        = string
  default     = ""
}

variable "server_container_name" {
  description = "Container name for the server task definition"
  type        = string
  default     = ""
}

variable "server_log_group_name" {
  description = "CloudWatch log group name for the server"
  type        = string
  default     = ""
}

variable "github_oidc_enabled" {
  description = "Manage the GitHub Actions OIDC roles used by .github/workflows/aws-deploy.yml. The roles are shared by every stack in the account, so enable this on exactly one stack"
  type        = bool
  default     = false
}

variable "github_oidc_provider_arn" {
  description = "ARN of the GitHub Actions OIDC identity provider in the root account (arn:aws:iam::<root-account>:oidc-provider/token.actions.githubusercontent.com). Required when github_oidc_enabled is true"
  type        = string
  default     = ""
}

variable "github_oidc_root_account_role_arn" {
  description = "Role assumed in the root account to manage the OIDC bootstrap role. When github_oidc_enabled is true, set this or github_oidc_root_account_profile"
  type        = string
  default     = ""
}

variable "github_oidc_root_account_profile" {
  description = "Named AWS CLI profile that already resolves to root-account credentials, used instead of github_oidc_root_account_role_arn when the stack credentials cannot assume a root-account role"
  type        = string
  default     = ""
}

variable "github_oidc_role_name" {
  description = "Name of the OIDC bootstrap role in the root account"
  type        = string
  default     = "github-actions-solutions-account-guardian-oidc-role"
}

variable "github_deploy_role_name" {
  description = "Name of the deploy role in this account that the bootstrap role chains into"
  type        = string
  default     = "GithubOIDCGuardianRole"
}

variable "github_oidc_subjects" {
  description = "GitHub OIDC subject claims allowed to assume the bootstrap role, matched exactly; one per GitHub environment of the AWS Deploy workflow"
  type        = list(string)
  default = [
    "repo:OpenZeppelin/guardian:environment:devnet",
    "repo:OpenZeppelin/guardian:environment:testnet",
  ]
}

variable "github_deploy_stack_names" {
  description = "Stacks (stack_name values) the AWS Deploy workflow may roll out; scopes the deploy role to their ECR repositories, ECS services, task definitions, and task roles under the default resource naming"
  type        = list(string)
  default     = ["guardian", "guardian-prod"]
}

variable "guardian_execution_enabled" {
  description = "Whether Guardian execution is on. true fails the plan unless guardian_tx_prover_url or guardian_tx_prover_url_secret_arn is set, so a deploy that lost the prover URL cannot quietly ship execution off. false turns execution off on purpose and refuses a configured prover. Unset infers it from whether a prover is configured, but fails the plan rather than delete the stack's existing managed prover URL secret."
  type        = bool
  default     = null
}

variable "guardian_tx_prover_url" {
  description = "Remote transaction prover URL (GUARDIAN_TX_PROVER_URL): an http or https URL with a host and no userinfo, query or fragment, which the server refuses at startup. When set, Terraform creates a Secrets Manager secret holding it, since a private prover's hostname can be sensitive. Setting a prover is what turns Guardian execution on. Empty leaves execution off unless guardian_tx_prover_url_secret_arn is set."
  type        = string
  default     = ""
  sensitive   = true
}

variable "guardian_tx_prover_url_secret_arn" {
  description = "Secrets Manager secret ARN holding the remote transaction prover URL, used instead of guardian_tx_prover_url. When the secret is encrypted with a customer-managed KMS key, the task execution role is also granted kms:Decrypt on that key. The task reads the secret's AWSCURRENT version at start, so after rotating it force a new deployment (aws ecs update-service --force-new-deployment)"
  type        = string
  default     = ""
}

variable "guardian_proving_enabled" {
  description = "Optional override for GUARDIAN_PROVING_ENABLED. false is the kill switch: execution requests are refused while executions already in flight are still settled. Unset leaves the server default (on whenever a prover is configured)."
  type        = bool
  default     = null
}

variable "guardian_tx_prover_timeout_secs" {
  description = "Optional override for GUARDIAN_TX_PROVER_TIMEOUT_SECS, the per-proof prover deadline (server default 300)"
  type        = number
  default     = null
  validation {
    condition = var.guardian_tx_prover_timeout_secs == null ? true : (
      var.guardian_tx_prover_timeout_secs >= 1 &&
      var.guardian_tx_prover_timeout_secs <= 3600 &&
      floor(var.guardian_tx_prover_timeout_secs) == var.guardian_tx_prover_timeout_secs
    )
    error_message = "guardian_tx_prover_timeout_secs must be a whole number between 1 and 3600."
  }
}

variable "guardian_modules_config" {
  description = "Path of the policy module catalog inside the server image, injected as GUARDIAN_MODULES_CONFIG. Empty runs without policy modules, except that a prod-stage server whose database holds module state then refuses to start unless guardian_modules_disabled is true. The published image carries no catalog: build an image FROM it that copies yours in, and deploy that image. The catalog is deploy configuration, so a change to it is a new image and a new task definition."
  type        = string
  default     = ""
  validation {
    condition     = var.guardian_modules_config == "" || startswith(var.guardian_modules_config, "/")
    error_message = "guardian_modules_config must be an absolute path inside the image."
  }
}

variable "guardian_modules_disabled" {
  description = "Sets GUARDIAN_MODULES_DISABLED=true: lets a prod-stage server start without guardian_modules_config although its database holds policy module state, running no module on purpose (retiring modules). Without it that start is refused, so a lost catalog setting cannot silently run every account without its policies."
  type        = bool
  default     = false
}

variable "guardian_module_secret_names" {
  description = "Secrets Manager secret names the policy module catalog references (auth.token_secret, tls.client_cert_secret, tls.client_key_secret and $secret params). The ECS task runtime role is granted secretsmanager:GetSecretValue on each, and kms:Decrypt on the customer-managed KMS key of any that has one (each secret must exist at plan time), and GUARDIAN_MODULE_SECRET_PROVIDER is set to aws so the dev stage reads them the same way as prod. The secrets themselves are created and rotated by the operator."
  type        = list(string)
  default     = []
  validation {
    condition = alltrue([
      for name in var.guardian_module_secret_names : can(regex("^[A-Za-z0-9/_+=.@-]{1,512}$", name))
    ])
    error_message = "Each guardian_module_secret_names entry is a secret name of 1 to 512 letters, digits and /_+=.@- characters, not an ARN."
  }
  validation {
    condition     = length(var.guardian_module_secret_names) == 0 || var.guardian_modules_config != ""
    error_message = "guardian_module_secret_names needs guardian_modules_config: without a catalog nothing reads the secrets."
  }
}

variable "guardian_execution_lease_secs" {
  description = "Optional override for GUARDIAN_EXECUTION_LEASE_SECS, the execution lease length (server default 120, at most 3600)"
  type        = number
  default     = null
  validation {
    condition = var.guardian_execution_lease_secs == null ? true : (
      var.guardian_execution_lease_secs >= 1 &&
      var.guardian_execution_lease_secs <= 3600 &&
      floor(var.guardian_execution_lease_secs) == var.guardian_execution_lease_secs
    )
    error_message = "guardian_execution_lease_secs must be a whole number between 1 and 3600."
  }
}

variable "guardian_execution_reconcile_interval_secs" {
  description = "Optional override for GUARDIAN_EXECUTION_RECONCILE_INTERVAL_SECS (server default 30); the server requires it below the execution lease"
  type        = number
  default     = null
  validation {
    condition = var.guardian_execution_reconcile_interval_secs == null ? true : (
      var.guardian_execution_reconcile_interval_secs >= 1 &&
      var.guardian_execution_reconcile_interval_secs <= 3599 &&
      floor(var.guardian_execution_reconcile_interval_secs) == var.guardian_execution_reconcile_interval_secs
    )
    error_message = "guardian_execution_reconcile_interval_secs must be a whole number between 1 and 3599."
  }
  validation {
    condition = (
      coalesce(var.guardian_execution_reconcile_interval_secs, 30) <
      coalesce(var.guardian_execution_lease_secs, 120)
    )
    error_message = "The execution reconcile interval must be below the execution lease, counting server defaults (interval 30, lease 120) for whichever is unset; the server refuses to start otherwise."
  }
}

variable "guardian_execution_expiration_horizon_blocks" {
  description = "Optional override for GUARDIAN_EXECUTION_EXPIRATION_HORIZON_BLOCKS (server default 512, at least 256)"
  type        = number
  default     = null
  validation {
    condition = var.guardian_execution_expiration_horizon_blocks == null ? true : (
      var.guardian_execution_expiration_horizon_blocks >= 256 &&
      var.guardian_execution_expiration_horizon_blocks <= 65535 &&
      floor(var.guardian_execution_expiration_horizon_blocks) == var.guardian_execution_expiration_horizon_blocks
    )
    error_message = "guardian_execution_expiration_horizon_blocks must be a whole number between 256 and 65535."
  }
}

variable "guardian_execution_max_concurrent" {
  description = "Optional override for GUARDIAN_EXECUTION_MAX_CONCURRENT, a memory safety bound on the executions one task holds at once (server default 64, a positive integer); raise it only with the task's memory"
  type        = number
  default     = null
  validation {
    condition = var.guardian_execution_max_concurrent == null ? true : (
      var.guardian_execution_max_concurrent >= 1 &&
      floor(var.guardian_execution_max_concurrent) == var.guardian_execution_max_concurrent
    )
    error_message = "guardian_execution_max_concurrent must be a whole number of at least 1."
  }
}

variable "guardian_execution_record_retention_days" {
  description = "Optional override for GUARDIAN_EXECUTION_RECORD_RETENTION_DAYS, how long finished execution attempts are kept before the daily retention sweep deletes them (server default 30; 0 keeps them forever, otherwise at least 2)"
  type        = number
  default     = null
  validation {
    condition = var.guardian_execution_record_retention_days == null ? true : (
      (var.guardian_execution_record_retention_days == 0 || var.guardian_execution_record_retention_days >= 2) &&
      floor(var.guardian_execution_record_retention_days) == var.guardian_execution_record_retention_days
    )
    error_message = "guardian_execution_record_retention_days must be 0 (keep forever) or a whole number of at least 2."
  }
}

variable "guardian_tx_prover_max_concurrent" {
  description = "Optional override for GUARDIAN_TX_PROVER_MAX_CONCURRENT, an optional limit on proofs one task has at the prover at once (unset by default, a positive integer when set). Set it for a shared or small prover; the prover sees this times the task count."
  type        = number
  default     = null
  validation {
    condition = var.guardian_tx_prover_max_concurrent == null ? true : (
      var.guardian_tx_prover_max_concurrent >= 1 &&
      floor(var.guardian_tx_prover_max_concurrent) == var.guardian_tx_prover_max_concurrent
    )
    error_message = "guardian_tx_prover_max_concurrent must be a whole number of at least 1."
  }
}

variable "guardian_execution_max_txs_per_batch" {
  description = "Optional override for GUARDIAN_EXECUTION_MAX_TXS_PER_BATCH, the most Guardian-proved transactions of different accounts one submission carries as a proven batch (server default 1, which sends each alone; at most 4, the node's own max_txs_per_batch by default on node 0.18). Experimental: batching buys no fee or latency on the pinned protocol."
  type        = number
  default     = null
  validation {
    condition = var.guardian_execution_max_txs_per_batch == null ? true : (
      var.guardian_execution_max_txs_per_batch >= 1 &&
      var.guardian_execution_max_txs_per_batch <= 4 &&
      floor(var.guardian_execution_max_txs_per_batch) == var.guardian_execution_max_txs_per_batch
    )
    error_message = "guardian_execution_max_txs_per_batch must be a whole number from 1 to 4."
  }
}

variable "guardian_execution_batch_window_ms" {
  description = "Optional override for GUARDIAN_EXECUTION_BATCH_WINDOW_MS, how long the first transaction of a batch waits for others before the batch is sent (server default 1000, at most 5000). Used only when guardian_execution_max_txs_per_batch is above 1."
  type        = number
  default     = null
  validation {
    condition = var.guardian_execution_batch_window_ms == null ? true : (
      var.guardian_execution_batch_window_ms >= 1 &&
      var.guardian_execution_batch_window_ms <= 5000 &&
      floor(var.guardian_execution_batch_window_ms) == var.guardian_execution_batch_window_ms
    )
    error_message = "guardian_execution_batch_window_ms must be a whole number from 1 to 5000."
  }
}
