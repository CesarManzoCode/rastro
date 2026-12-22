locals {
  host = "127.0.0.1"

  images = {
    kafka      = "apache/kafka:4.4.0"
    clickhouse = "clickhouse/clickhouse-server:26.8.58.3"
    prometheus = "prom/prometheus:v3.16.0"
    grafana    = "grafana/grafana:13.2.7"
    rastro     = "rastro:local"
  }

  clickhouse_config_dir = "${var.repo_root}/deploy/clickhouse/config.d"
}

resource "docker_network" "rastro" {
  name = "rastro"
}

# Single-node KRaft broker. Clients inside the network use INTERNAL (rastro-kafka:29092); the
# host uses EXTERNAL (127.0.0.1:19092). The image builds its configuration from these variables
# only, so every value it needs is set here. CLUSTER_ID is the URL-safe base64 of the UUID v5 of
# "rastro-kafka" in the URL namespace.
resource "docker_container" "kafka" {
  name    = "rastro-kafka"
  image   = local.images.kafka
  restart = "no"

  env = [
    "CLUSTER_ID=e3eGXsvQXjyX8gYuhi804g",
    "KAFKA_NODE_ID=1",
    "KAFKA_PROCESS_ROLES=broker,controller",
    "KAFKA_LISTENERS=INTERNAL://:29092,EXTERNAL://:9092,CONTROLLER://:9093",
    "KAFKA_ADVERTISED_LISTENERS=INTERNAL://rastro-kafka:29092,EXTERNAL://127.0.0.1:19092",
    "KAFKA_LISTENER_SECURITY_PROTOCOL_MAP=INTERNAL:PLAINTEXT,EXTERNAL:PLAINTEXT,CONTROLLER:PLAINTEXT",
    "KAFKA_CONTROLLER_LISTENER_NAMES=CONTROLLER",
    "KAFKA_INTER_BROKER_LISTENER_NAME=INTERNAL",
    "KAFKA_CONTROLLER_QUORUM_VOTERS=1@rastro-kafka:9093",
    "KAFKA_OFFSETS_TOPIC_REPLICATION_FACTOR=1",
    "KAFKA_TRANSACTION_STATE_LOG_REPLICATION_FACTOR=1",
    "KAFKA_TRANSACTION_STATE_LOG_MIN_ISR=1",
    "KAFKA_SHARE_COORDINATOR_STATE_TOPIC_REPLICATION_FACTOR=1",
    "KAFKA_SHARE_COORDINATOR_STATE_TOPIC_MIN_ISR=1",
    "KAFKA_GROUP_INITIAL_REBALANCE_DELAY_MS=0",
    "KAFKA_AUTO_CREATE_TOPICS_ENABLE=false",
    "KAFKA_LOG_DIRS=/tmp/kraft-combined-logs",
    "KAFKA_HEAP_OPTS=-Xmx1G -Xms1G",
  ]

  ports {
    internal = 9092
    external = 19092
    ip       = local.host
  }

  networks_advanced {
    name = docker_network.rastro.name
  }
}

# Every file of deploy/clickhouse/config.d is mounted on its own: mounting the directory would
# hide the image's own config.d files (among them the one that listens on every interface).
resource "docker_container" "clickhouse" {
  name    = "rastro-clickhouse"
  image   = local.images.clickhouse
  restart = "no"

  env = [
    "CLICKHOUSE_DB=rastro",
    "CLICKHOUSE_USER=rastro",
    "CLICKHOUSE_PASSWORD=rastro",
  ]

  dynamic "mounts" {
    for_each = fileset(local.clickhouse_config_dir, "*.xml")
    content {
      type      = "bind"
      source    = "${local.clickhouse_config_dir}/${mounts.value}"
      target    = "/etc/clickhouse-server/config.d/${mounts.value}"
      read_only = true
    }
  }

  ports {
    internal = 8123
    external = 18123
    ip       = local.host
  }

  networks_advanced {
    name = docker_network.rastro.name
  }
}

resource "docker_container" "prometheus" {
  name    = "rastro-prometheus"
  image   = local.images.prometheus
  restart = "no"

  mounts {
    type      = "bind"
    source    = "${var.repo_root}/deploy/prometheus/prometheus.yml"
    target    = "/etc/prometheus/prometheus.yml"
    read_only = true
  }

  ports {
    internal = 9090
    external = 19090
    ip       = local.host
  }

  networks_advanced {
    name = docker_network.rastro.name
  }
}

resource "docker_container" "grafana" {
  name    = "rastro-grafana"
  image   = local.images.grafana
  restart = "no"

  env = [
    "GF_AUTH_ANONYMOUS_ENABLED=true",
    "GF_AUTH_ANONYMOUS_ORG_ROLE=Viewer",
  ]

  mounts {
    type      = "bind"
    source    = "${var.repo_root}/deploy/grafana/provisioning"
    target    = "/etc/grafana/provisioning"
    read_only = true
  }

  mounts {
    type      = "bind"
    source    = "${var.repo_root}/deploy/grafana/dashboards"
    target    = "/etc/grafana/dashboards"
    read_only = true
  }

  ports {
    internal = 3000
    external = 13000
    ip       = local.host
  }

  networks_advanced {
    name = docker_network.rastro.name
  }

  depends_on = [docker_container.prometheus]
}

# rastro serve as PID 1 (ENTRYPOINT of deploy/rastro.Dockerfile), configured as §7.6. Without a
# restart policy: the resilience run kills it and starts it again itself.
resource "docker_container" "rastro" {
  name    = "rastro"
  image   = local.images.rastro
  restart = "no"

  env = [
    "RASTRO_KAFKA_BROKERS=rastro-kafka:29092",
    "RASTRO_KAFKA_TOPIC=exceptions",
    "RASTRO_CLICKHOUSE_URL=http://rastro-clickhouse:8123",
    "RASTRO_CLICKHOUSE_USER=rastro",
    "RASTRO_CLICKHOUSE_PASSWORD=rastro",
    "RASTRO_SYMBOL_DIR=/var/lib/rastro/symbols",
    "RASTRO_SYMBOL_CACHE_BYTES=${format("%d", var.symbol_cache_bytes)}",
    "RASTRO_RULES_PATH=/opt/rastro/fixtures/grouping/rules.json",
    "RASTRO_SPIKES_CONFIG=/opt/rastro/fixtures/spikes/config.json",
    "RASTRO_NOTIFY_PATH=/var/lib/rastro/notify/notifications.jsonl",
    "RASTRO_HTTP_ADDR=0.0.0.0:13010",
    "RASTRO_METRICS_ADDR=0.0.0.0:13011",
  ]

  mounts {
    type      = "bind"
    source    = "${var.repo_root}/build/symbols"
    target    = "/var/lib/rastro/symbols"
    read_only = true
  }

  mounts {
    type      = "bind"
    source    = "${var.repo_root}/fixtures"
    target    = "/opt/rastro/fixtures"
    read_only = true
  }

  mounts {
    type      = "bind"
    source    = "${var.repo_root}/build/notify"
    target    = "/var/lib/rastro/notify"
    read_only = false
  }

  ports {
    internal = 13010
    external = 13010
    ip       = local.host
  }

  ports {
    internal = 13011
    external = 13011
    ip       = local.host
  }

  networks_advanced {
    name = docker_network.rastro.name
  }

  depends_on = [docker_container.kafka, docker_container.clickhouse]
}
