# ECS Cluster
resource "aws_ecs_cluster" "main" {
  name = local.cluster_name

  setting {
    name  = "containerInsights"
    value = "enabled"
  }

  configuration {
    execute_command_configuration {
      logging = "OVERRIDE"
      log_configuration {
        cloud_watch_log_group_name = aws_cloudwatch_log_group.cluster.name
      }
    }
  }
}

resource "aws_ecs_cluster_capacity_providers" "main" {
  cluster_name = aws_ecs_cluster.main.name

  capacity_providers = ["FARGATE", "FARGATE_SPOT"]

  default_capacity_provider_strategy {
    capacity_provider = "FARGATE"
    weight            = 1
  }
}

# Server task definition
resource "aws_ecs_task_definition" "server" {
  family                   = local.server_task_family
  network_mode             = "awsvpc"
  requires_compatibilities = ["FARGATE"]
  cpu                      = local.effective_server_cpu
  memory                   = local.effective_server_memory
  execution_role_arn       = aws_iam_role.ecs_task_execution.arn
  task_role_arn            = aws_iam_role.ecs_task.arn

  runtime_platform {
    cpu_architecture        = var.cpu_architecture
    operating_system_family = "LINUX"
  }

  lifecycle {
    precondition {
      condition     = local.server_task_size_supported
      error_message = "server_cpu = ${local.effective_server_cpu} with server_memory = ${local.effective_server_memory} MiB is not a Fargate task size. Set both together (for example 512 / 1024, 1024 / 2048, 2048 / 4096, 4096 / 8192); leaving server_cpu unset uses the stage default (2048 in prod, 512 otherwise) and server_memory defaults to twice the CPU units."
    }

    precondition {
      condition     = var.guardian_execution_enabled != true || local.tx_prover_configured
      error_message = "guardian_execution_enabled = true needs a prover: set GUARDIAN_TX_PROVER_URL (guardian_tx_prover_url) or GUARDIAN_TX_PROVER_URL_SECRET_ARN (guardian_tx_prover_url_secret_arn)."
    }

    precondition {
      condition     = var.guardian_execution_enabled != false || !local.tx_prover_configured
      error_message = "guardian_execution_enabled = false contradicts the configured prover: unset guardian_tx_prover_url and guardian_tx_prover_url_secret_arn, or drop guardian_execution_enabled = false."
    }

    precondition {
      condition     = var.guardian_execution_enabled != null || local.tx_prover_configured || !local.managed_tx_prover_url_secret_exists
      error_message = "This plan would delete the stack's managed prover URL secret and turn Guardian execution off, usually because GUARDIAN_TX_PROVER_URL is missing from this shell. Pass the prover URL again, or set guardian_execution_enabled = false to turn execution off on purpose."
    }
  }

  dynamic "volume" {
    for_each = local.ca_bundle_enabled ? [1] : []
    content {
      name = local.ca_bundle_volume_name
    }
  }

  container_definitions = jsonencode(concat(
    local.ca_bundle_enabled ? [
      {
        name      = "rds-ca-initializer"
        image     = var.ca_initializer_image
        essential = false
        command = [
          "sh", "-c",
          "printf '%s' \"$CA_BUNDLE\" > ${local.ca_bundle_container_path} && chmod 444 ${local.ca_bundle_container_path}"
        ]
        secrets = [
          {
            name      = "CA_BUNDLE"
            valueFrom = var.rds_ca_bundle_secret_arn
          }
        ]
        mountPoints = [
          {
            sourceVolume  = local.ca_bundle_volume_name
            containerPath = local.ca_bundle_mount_dir
            readOnly      = false
          }
        ]
        logConfiguration = {
          logDriver = "awslogs"
          options = {
            "awslogs-group"         = aws_cloudwatch_log_group.server.name
            "awslogs-region"        = var.aws_region
            "awslogs-stream-prefix" = "ca-init"
          }
        }
      }
    ] : [],
    [
      {
        name      = local.server_container_name
        image     = var.server_image_uri
        essential = true

        mountPoints = local.ca_bundle_enabled ? [
          {
            sourceVolume  = local.ca_bundle_volume_name
            containerPath = local.ca_bundle_mount_dir
            readOnly      = true
          }
        ] : []

        dependsOn = local.ca_bundle_enabled ? [
          {
            containerName = "rds-ca-initializer"
            condition     = "SUCCESS"
          }
        ] : []

        portMappings = [
          {
            containerPort = 3000
            protocol      = "tcp"
          },
          {
            containerPort = 50051
            protocol      = "tcp"
          }
        ]

        environment = concat([
          {
            name  = "RUST_LOG"
            value = "info"
          },
          {
            name  = "GUARDIAN_LOG_FORMAT"
            value = local.effective_guardian_log_format
          },
          {
            name  = "GUARDIAN_NETWORK_TYPE"
            value = var.server_network_type
          },
          {
            name  = "GUARDIAN_ENV"
            value = var.deployment_stage
          },
          {
            name  = "AWS_REGION"
            value = var.aws_region
          },
          {
            name  = "GUARDIAN_RATE_LIMIT_ENABLED"
            value = tostring(local.effective_guardian_rate_limit_enabled)
          },
          {
            name  = "GUARDIAN_RATE_BURST_PER_SEC"
            value = tostring(local.effective_guardian_rate_burst_per_sec)
          },
          {
            name  = "GUARDIAN_RATE_PER_MIN"
            value = tostring(local.effective_guardian_rate_per_min)
          },
          {
            name  = "GUARDIAN_MAX_REPLICAS"
            value = tostring(local.effective_guardian_max_replicas)
          },
          {
            name  = "GUARDIAN_DASHBOARD_COMMITMENT_RATE_BURST_PER_SEC"
            value = tostring(local.dashboard_rate_burst_per_sec)
          },
          {
            name  = "GUARDIAN_DASHBOARD_COMMITMENT_RATE_PER_MIN"
            value = tostring(local.dashboard_rate_per_min)
          },
          {
            name  = "GUARDIAN_DB_POOL_MAX_SIZE"
            value = tostring(local.effective_guardian_db_pool_max_size)
          },
          {
            name  = "GUARDIAN_METADATA_DB_POOL_MAX_SIZE"
            value = tostring(local.effective_guardian_metadata_db_pool_max_size)
          },
          {
            name  = "GUARDIAN_CANONICALIZATION_MAX_CONCURRENT_ACCOUNTS"
            value = tostring(local.effective_guardian_canonicalization_max_concurrent_accounts)
          },
          {
            name  = "GUARDIAN_CANONICALIZATION_FAST_PROMOTION_ENABLED"
            value = tostring(var.guardian_canonicalization_fast_promotion_enabled)
          },
          {
            name  = "GUARDIAN_RELEASE_SWEEP_ENABLED"
            value = tostring(var.guardian_release_sweep_enabled)
          },
          {
            name  = "GUARDIAN_STARTUP_ACCOUNT_RECOVERY"
            value = var.guardian_startup_account_recovery
          },
          {
            name  = "GUARDIAN_BLOCK_WATCH_TRANSPORT"
            value = var.guardian_block_watch_transport
          },
          {
            name  = "GUARDIAN_OPERATOR_PUBLIC_KEYS_SECRET_ID"
            value = local.operator_public_keys_secret_arn
          },
          {
            name  = "GUARDIAN_ACK_FALCON_SECRET_ID"
            value = local.ack_falcon_secret_name
          },
          {
            name  = "GUARDIAN_ACK_ECDSA_SECRET_ID"
            value = local.ack_ecdsa_secret_name
          }
          ],
          var.guardian_metrics_enabled ? [
            {
              name  = "GUARDIAN_METRICS_ENABLED"
              value = "true"
            },
            {
              # Loopback on purpose: Fargate awsvpc containers share one
              # network namespace, so the ADOT sidecar scrapes 127.0.0.1
              # while nothing outside the task can reach the endpoint.
              name  = "GUARDIAN_METRICS_ADDR"
              value = local.metrics_bind_addr
            },
            {
              name  = "GUARDIAN_METRICS_PATH"
              value = local.metrics_path
            }
          ] : [],
          var.guardian_max_pending_candidates_per_account != null ? [
            {
              name  = "GUARDIAN_MAX_PENDING_CANDIDATES_PER_ACCOUNT"
              value = tostring(var.guardian_max_pending_candidates_per_account)
            }
          ] : [],
          var.guardian_block_watch_enabled != null ? [
            {
              name  = "GUARDIAN_BLOCK_WATCH_ENABLED"
              value = tostring(var.guardian_block_watch_enabled)
            }
          ] : [],
          var.guardian_release_sweep_rotation_seconds != null ? [
            {
              name  = "GUARDIAN_RELEASE_SWEEP_ROTATION_SECONDS"
              value = tostring(var.guardian_release_sweep_rotation_seconds)
            }
          ] : [],
          var.guardian_release_sweep_max_rate_per_second != null ? [
            {
              name  = "GUARDIAN_RELEASE_SWEEP_MAX_RATE_PER_SECOND"
              value = tostring(var.guardian_release_sweep_max_rate_per_second)
            }
          ] : [],
          var.guardian_cors_allowed_origins != "" ? [
            {
              name  = "GUARDIAN_CORS_ALLOWED_ORIGINS"
              value = var.guardian_cors_allowed_origins
            }
          ] : [],
          var.guardian_allowed_account_schemes != "" ? [
            {
              name  = "GUARDIAN_ALLOWED_ACCOUNT_SCHEMES"
              value = var.guardian_allowed_account_schemes
            }
          ] : [],
          var.guardian_evm_entrypoint_address != "" ? [
            {
              name  = "GUARDIAN_EVM_ENTRYPOINT_ADDRESS"
              value = var.guardian_evm_entrypoint_address
            }
          ] : [],
          var.guardian_ack_ecdsa_kms_key_arn != "" ? [
            {
              name  = "GUARDIAN_ACK_ECDSA_BACKEND"
              value = "aws-kms"
            },
            {
              name  = "GUARDIAN_ACK_ECDSA_KMS_KEY_ID"
              value = var.guardian_ack_ecdsa_kms_key_arn
            }
          ] : [],
          local.storage_encryption_secret_name != "" ? [
            {
              name  = "GUARDIAN_STORAGE_ENCRYPTION_KEY_SECRET_ID"
              value = local.storage_encryption_secret_name
            }
          ] : [],
          var.guardian_proving_enabled != null ? [
            {
              name  = "GUARDIAN_PROVING_ENABLED"
              value = tostring(var.guardian_proving_enabled)
            }
          ] : [],
          var.guardian_tx_prover_timeout_secs != null ? [
            {
              name  = "GUARDIAN_TX_PROVER_TIMEOUT_SECS"
              value = tostring(var.guardian_tx_prover_timeout_secs)
            }
          ] : [],
          var.guardian_execution_lease_secs != null ? [
            {
              name  = "GUARDIAN_EXECUTION_LEASE_SECS"
              value = tostring(var.guardian_execution_lease_secs)
            }
          ] : [],
          var.guardian_modules_config != "" ? [
            {
              name  = "GUARDIAN_MODULES_CONFIG"
              value = var.guardian_modules_config
            }
          ] : [],
          var.guardian_modules_disabled ? [
            {
              name  = "GUARDIAN_MODULES_DISABLED"
              value = "true"
            }
          ] : [],
          length(var.guardian_module_secret_names) > 0 ? [
            {
              name  = "GUARDIAN_MODULE_SECRET_PROVIDER"
              value = "aws"
            }
          ] : [],
          var.guardian_execution_reconcile_interval_secs != null ? [
            {
              name  = "GUARDIAN_EXECUTION_RECONCILE_INTERVAL_SECS"
              value = tostring(var.guardian_execution_reconcile_interval_secs)
            }
          ] : [],
          var.guardian_execution_expiration_horizon_blocks != null ? [
            {
              name  = "GUARDIAN_EXECUTION_EXPIRATION_HORIZON_BLOCKS"
              value = tostring(var.guardian_execution_expiration_horizon_blocks)
            }
          ] : [],
          var.guardian_execution_max_concurrent != null ? [
            {
              name  = "GUARDIAN_EXECUTION_MAX_CONCURRENT"
              value = tostring(var.guardian_execution_max_concurrent)
            }
          ] : [],
          var.guardian_execution_record_retention_days != null ? [
            {
              name  = "GUARDIAN_EXECUTION_RECORD_RETENTION_DAYS"
              value = tostring(var.guardian_execution_record_retention_days)
            }
          ] : [],
          var.guardian_tx_prover_max_concurrent != null ? [
            {
              name  = "GUARDIAN_TX_PROVER_MAX_CONCURRENT"
              value = tostring(var.guardian_tx_prover_max_concurrent)
            }
          ] : [],
          var.guardian_execution_max_txs_per_batch != null ? [
            {
              name  = "GUARDIAN_EXECUTION_MAX_TXS_PER_BATCH"
              value = tostring(var.guardian_execution_max_txs_per_batch)
            }
          ] : [],
          var.guardian_execution_batch_window_ms != null ? [
            {
              name  = "GUARDIAN_EXECUTION_BATCH_WINDOW_MS"
              value = tostring(var.guardian_execution_batch_window_ms)
            }
          ] : []
        )

        secrets = concat([
          {
            name      = "DATABASE_URL"
            valueFrom = aws_secretsmanager_secret.database_url.arn
          }
          ],
          local.evm_allowed_chain_ids_secret_arn != "" ? [
            {
              name      = "GUARDIAN_EVM_ALLOWED_CHAIN_IDS"
              valueFrom = local.evm_allowed_chain_ids_secret_arn
            }
          ] : [],
          local.evm_rpc_urls_secret_arn != "" ? [
            {
              name      = "GUARDIAN_EVM_RPC_URLS"
              valueFrom = local.evm_rpc_urls_secret_arn
            }
          ] : [],
          # The managed prover URL secret is pinned to its version, so a new URL changes the
          # task definition and rolls the service; an operator-supplied one is read at
          # AWSCURRENT and needs a forced deployment after rotation.
          local.tx_prover_url_secret_arn != "" ? [
            {
              name      = "GUARDIAN_TX_PROVER_URL"
              valueFrom = local.tx_prover_url_secret_value_from
            }
          ] : [],
          local.is_prod ? [
            {
              name      = "GUARDIAN_DASHBOARD_CURSOR_SECRET"
              valueFrom = data.aws_secretsmanager_secret.dashboard_cursor[0].arn
            }
          ] : []
        )

        logConfiguration = {
          logDriver = "awslogs"
          options = {
            "awslogs-group"         = aws_cloudwatch_log_group.server.name
            "awslogs-region"        = var.aws_region
            "awslogs-stream-prefix" = "ecs"
          }
        }
      }
    ],
    local.cloudwatch_metrics_enabled ? [
      {
        name  = local.adot_container_name
        image = var.adot_image
        # Non-essential: the collector exiting must not stop the task.
        # The metrics-missing alarm catches a dead pipeline instead.
        essential = false
        # Bounds the collector's worst-case share of the shared task
        # memory envelope at 256 MiB (a leak is OOM-killed at this cap).
        # This is a bound, not isolation: both containers still draw
        # from the task's total, so size server_memory with this
        # headroom in mind.
        memoryReservation = 64
        memory            = 256

        environment = [
          {
            name  = "AOT_CONFIG_CONTENT"
            value = local.adot_config
          },
          {
            # The awsemf exporter needs an explicit region; Fargate does
            # not inject one into the container environment.
            name  = "AWS_REGION"
            value = var.aws_region
          }
        ]

        healthCheck = {
          command     = ["CMD", "/healthcheck"]
          interval    = 30
          timeout     = 5
          retries     = local.server_health_check_retries
          startPeriod = local.server_health_check_start_period_seconds
        }

        logConfiguration = {
          logDriver = "awslogs"
          options = {
            "awslogs-group"         = aws_cloudwatch_log_group.server.name
            "awslogs-region"        = var.aws_region
            "awslogs-stream-prefix" = "adot"
          }
        }
      }
    ] : []
  ))
}

# Server ECS service
resource "aws_ecs_service" "server" {
  name                               = local.server_service_name
  cluster                            = aws_ecs_cluster.main.id
  task_definition                    = aws_ecs_task_definition.server.arn
  desired_count                      = local.effective_server_desired_count
  deployment_maximum_percent         = var.server_deployment_maximum_percent
  deployment_minimum_healthy_percent = 100
  launch_type                        = "FARGATE"
  platform_version                   = "LATEST"
  enable_execute_command             = true

  lifecycle {
    precondition {
      condition = (
        floor(local.effective_server_minimum_positive_capacity * var.server_deployment_maximum_percent / 100) >
        local.effective_server_minimum_positive_capacity
      )
      error_message = "server_deployment_maximum_percent must allow at least one surge task at the minimum positive desired capacity because deployment_minimum_healthy_percent is 100."
    }
  }

  health_check_grace_period_seconds = local.server_health_check_grace_period_seconds

  network_configuration {
    subnets          = local.subnet_ids
    security_groups  = [aws_security_group.server.id]
    assign_public_ip = true
  }

  load_balancer {
    target_group_arn = aws_lb_target_group.server.arn
    container_name   = local.server_container_name
    container_port   = 3000
  }

  dynamic "load_balancer" {
    for_each = local.acm_certificate_arn != "" ? [1] : []

    content {
      target_group_arn = aws_lb_target_group.server_grpc[0].arn
      container_name   = local.server_container_name
      container_port   = 50051
    }
  }

  enable_ecs_managed_tags = true
  propagate_tags          = "SERVICE"

  depends_on = [
    aws_lb_listener.http,
    aws_lb_listener.https,
    aws_lb_listener_rule.https_grpc,
    aws_secretsmanager_secret_version.database_url,
    aws_secretsmanager_secret_version.evm_allowed_chain_ids,
    aws_secretsmanager_secret_version.evm_rpc_urls,
    aws_secretsmanager_secret_version.tx_prover_url,
    aws_secretsmanager_secret_version.operator_public_keys
  ]
}
