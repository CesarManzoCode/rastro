# Investigación de rastro

Consultado y verificado el 7 de diciembre de 2026. Cada fuente lleva su revisión fijada (versión, commit, etiqueta o fecha de consulta). «Verificado aquí» significa ejecutado en la máquina de referencia (Arch Linux, Ryzen 5 5600G, Docker 29.10.1, Rust 1.98.1, Node 26.13.0, npm 12.2.3, OpenJDK 17.0.21, Python 3.14.10, GNU Make 4.4.1, glibc 2.44).

## Especificaciones

| Fuente | Revisión | Qué fija |
| --- | --- | --- |
| ECMA-426, borrador vivo — https://tc39.es/ecma426/ | «Draft ECMA-426 / November 30, 2026» | segmentos de 1, 4 o 5 campos; VLQ de 32 bits; errores opcionales y su efecto; mapas indexados (`sections`, `offset`, orden y no solape); columnas en unidades UTF-16; `sourceRoot`, `ignoreList`; búsqueda por la última posición generada menor o igual (§12.1) |
| tc39/source-map-tests — https://github.com/tc39/source-map-tests | commit `5bd68a1af9d62ec1c269e03264fecedc5c0b4d86` (6 dic 2026, `git ls-remote` verificado aquí) | `source-map-spec-tests.json`: 101 pruebas (69 de mapas inválidos), acciones `checkMapping`, `checkMappingTransitive`, `checkIgnoreList`; líneas y columnas base 0 (`npm-package/types/types.d.ts`); licencia BSD de Ecma International |
| Formato de mapeo de R8 — https://r8.googlesource.com/r8/+/main/doc/retrace.md | rama `main`, consultada 7 dic 2026 | metadatos JSON (`com.android.tools.r8.mapping`, `sourceFile`, `com.android.tools.r8.synthesized`, `rewriteFrame`, `outlineCallsite`), marcos en línea por rangos repetidos, aviso ante versiones mayores |
| Retrace — https://developer.android.com/tools/retrace | consultada 7 dic 2026 | `retrace <mapeo> [pila]` escribe la pila retrazada en stdout |

## Formato de entrada y semántica de PostHog

| Fuente | Revisión | Qué fija |
| --- | --- | --- |
| https://posthog.com/docs/error-tracking/issues-and-exceptions.md | consultada 7 dic 2026 | propiedades `$exception_list`, `$exception_fingerprint`, `$issue_name`, `$issue_description` (255 caracteres), `$exception_level` |
| https://posthog.com/docs/error-tracking/installation/manual.md | consultada 7 dic 2026 | forma de cada excepción (`type`, `value`, `mechanism`, `module`, `stacktrace` con `type` y `frames`) y de un marco (`platform`, `lang`, `function`, `filename`, `lineno`, `colno`, `module`, `resolved`, `in_app`) |
| https://posthog.com/docs/api/capture.md | consultada 7 dic 2026 | `POST /i/v0/e/`, `/batch/`; `api_key`, `distinct_id`, `event`, `properties`, `timestamp` |
| https://posthog.com/docs/error-tracking/fingerprints.md y https://posthog.com/docs/error-tracking/grouping-issues.md | consultadas 7 dic 2026 | prioridad cliente → reglas → generada; algoritmo iterativo de la huella generada (tipo; mensaje si no hay pila resuelta; primer marco si no hay marcos in-app; marcos in-app resueltos) |
| https://posthog.com/docs/error-tracking/spikes.md | consultada 7 dic 2026 | cubetas de 5 min, línea base de la última hora, ceros y exclusiones, respaldo para issues nuevos, umbral mínimo, multiplicador, silencio; sin valores por defecto publicados |
| https://posthog.com/docs/error-tracking/upload-source-maps/web.md | consultada 7 dic 2026 | `//# chunkId=<uuid>` inyectado para enlazar marcos con su source map |
| PostHog/posthog `rust/cymbal/src/core/types/` (solo lectura de formato) | commit `eb3d92bf41906c4a9349e695b7b3e57036ce46b3` | `RawFrame` con etiqueta `platform` (`web:javascript`, `node:javascript`, `javascript`, `java`, `custom`, …); `RawJSFrame` (`filename`, `function`, `lineno`, `colno` base 1, `chunk_id`/`chunkId`); `RawJavaFrame` (`module`, `function`, `filename`, `lineno`, `map_id`, `method_synthetic`); `Mechanism` (`handled`, `type`, `source`, `synthetic`, `exception_id`, `parent_id`); `in_app` por defecto `true`; `stacktrace` con `type` `raw`/`resolved` |
| PostHog/posthog PR 28456, 100507, 115022 | estado al 7 dic 2026 | Cymbal usa transacciones de Kafka, cola de muertos para excepciones demasiado grandes, sobre-división por nombres minificados |

## Herramientas de verificación

| Herramienta | Revisión | Verificado aquí |
| --- | --- | --- |
| esbuild | 0.28.2 (npm, MIT) | `--bundle --minify --sourcemap --platform=node --format --charset=utf8 --outfile`; funciona sin su script `postinstall` (npm 12 lo bloquea por defecto) |
| terser | 5.51.4 (npm, BSD-2-Clause) | `-c -m --source-map "content='…',includeSources,url='…'"`, `--keep-fnames` existe y no se usa |
| source-map (Mozilla) | 0.8.0 (npm, BSD-3-Clause) | `await new SourceMapConsumer(raw)` devuelve `IndexedSourceMapConsumer` para mapas con `sections`; `originalPositionFor({line, column})` con línea base 1 y columna base 0; `destroy()` |
| R8 / retrace | 9.5.34, `https://dl.google.com/android/maven2/com/android/tools/r8/9.5.34/r8-9.5.34.jar`, sha256 `4707833a0187bc2715a0f7da0193954a27e411bfdf2f4ebdd320d35fdb630a35`, licencias BSD-3-Clause y Apache-2.0 (POM) | `java -cp r8.jar com.android.tools.r8.R8 --classfile --release --lib <JAVA_HOME> --pg-conf <reglas> --pg-map-output <mapeo> --output <jar> <entrada>`; `java -cp r8.jar com.android.tools.r8.retrace.Retrace <mapeo> <pila>`; con JDK 17 produce mapeo versión `2.2`, `# pg_map_id`, marcos en línea y archivos `r8-map-id-<hex>` en las pilas |
| Node.js | 26.13.0 (sistema) | API CallSite (`Error.prepareStackTrace`) |
| OpenJDK | 17.0.21 (sistema), `JAVA_HOME=/usr/lib/jvm/java-17-openjdk` | `javac --release 17 -g` |
| OpenTofu | 1.13.11, `https://github.com/opentofu/opentofu/releases/download/v1.13.11/tofu_1.13.11_linux_amd64.tar.gz`, sha256 `a1a6709a90d0e83a8ad8108df9a1aeec7e9d33127670e5a4ccbe244125a79e44` (coincide con `tofu_1.13.11_SHA256SUMS`) | `tofu init`, `validate`, `plan -input=false -lock=false` con `kreuzwerker/docker` 4.7.0 sin nube; atributos de `docker_container` usados: `name`, `image`, `env`, `command`, `mounts`, `ports`, `networks_advanced`, `restart`, `must_run`, `memory` |
| kreuzwerker/docker | 4.7.0 (registry.opentofu.org, última al 7 dic 2026) | instalado por `tofu init` |
| tc39/source-map-tests | commit arriba | `git clone` + `git checkout <commit>` |

## Servicios

| Fuente | Revisión | Qué fija |
| --- | --- | --- |
| Imagen `apache/kafka` — https://hub.docker.com/r/apache/kafka y `docker/examples` del repo de Kafka | etiqueta `4.4.0` | KRaft de un nodo con `KAFKA_NODE_ID`, `KAFKA_PROCESS_ROLES`, `KAFKA_LISTENERS`, `KAFKA_ADVERTISED_LISTENERS`, `KAFKA_CONTROLLER_LISTENER_NAMES`, `KAFKA_CONTROLLER_QUORUM_VOTERS`, `KAFKA_LISTENER_SECURITY_PROTOCOL_MAP`, factores de replicación 1; si se sobreescribe una variable no se usa ningún valor por defecto; `kafka-topics.sh` en `/opt/kafka/bin` |
| `bin/kafka-server-start.sh` de Kafka | etiqueta `4.4.0` | `KAFKA_HEAP_OPTS` por defecto `-Xmx1G -Xms1G` |
| Imagen `clickhouse/clickhouse-server` — https://github.com/ClickHouse/ClickHouse/blob/master/docker/server/README.md | etiqueta `26.8.58.3` (LTS 26.8) | `config.d/*.xml`, `users.d/*.xml`, `CLICKHOUSE_USER`, `CLICKHOUSE_PASSWORD`, `CLICKHOUSE_DB`; el usuario `default` sin contraseña no tiene acceso de red |
| ClickHouse, transacciones — https://clickhouse.com/docs/concepts/features/operations/insert/transactions.md | consultada 7 dic 2026 | un `INSERT` en una tabla MergeTree y una partición es atómico si entra como un solo bloque (menos de `max_insert_block_size` filas; con parsing paralelo, menos de `min_chunk_bytes_for_parallel_parsing`, 10 MB) |
| ClickHouse, deduplicación — https://clickhouse.com/docs/guides/developer/deduplicating-inserts-on-retries | consultada 7 dic 2026 | `non_replicated_deduplication_window` por defecto 0 (no se usa en rastro) |
| ClickHouse, memoria — `max_server_memory_usage` | consultada 7 dic 2026 | bytes; 0 = sin límite salvo la proporción de 0.9 de la RAM |
| ClickHouse, `system.processes` — https://clickhouse.com/docs/operations/system-tables/processes | consultada 18 dic 2026 | columnas `query_id` y `query` (en un `INSERT`, sin los datos) |
| ClickHouse, interfaz HTTP — https://clickhouse.com/docs/interfaces/http | consultada 18 dic 2026 | parámetro opcional `query_id` de la URL (cualquier cadena) |
| librdkafka `CONFIGURATION.md`, `src/rdkafka_subscription.c`, `src/rdkafka_partition.c` y `src/rdkafka_queue.c` (copia de `rdkafka-sys` 4.11.1+2.16.0 en esta máquina) | 2.16.0 | `group.id`, `enable.auto.commit`, `enable.auto.offset.store`, `enable.partition.eof`, `auto.offset.reset` (`earliest`), `queued.max.messages.kbytes` (por partición cuando se separan colas); `rd_kafka_assign` exige `group.id` (`__UNKNOWN_GROUP`); `rd_kafka_queue_forward(q, NULL)` marca la cola con `RD_KAFKA_Q_F_FWD_APP` y `rd_kafka_toppar_op_fetch_start` no redirige una cola con esa marca; `rd_kafka_queue_get_partition` crea la partición si no existe |
| Imagen `prom/prometheus` | etiqueta `v3.16.0` | `global.scrape_interval`, `scrape_configs[].job_name`, `static_configs` |
| Formato de exposición — https://prometheus.io/docs/instrumenting/exposition_formats/ | consultada 7 dic 2026 | `# TYPE`, contadores con sufijo `_total`, histogramas `_bucket{le}`, `_sum`, `_count` |
| Imagen `grafana/grafana` y aprovisionamiento — https://grafana.com/docs/grafana/latest/administration/provisioning/ | etiqueta `13.2.7` | `apiVersion: 1`, `datasources` (`type: prometheus`, verificado en `devenv/datasources.yaml` de v13.2.7), `providers` con `options.path`; `/etc/grafana/provisioning`; `[auth.anonymous] enabled = false` por defecto en `conf/defaults.ini` de v13.2.7; `GET /api/health` (`database: ok`), `GET /api/search?query=` |
| `rust:1.98.1-slim-trixie`, `debian:trixie-20261123-slim` | etiquetas en Docker Hub al 7 dic 2026 | imágenes de compilación y ejecución de rastro |

## Crates de Rust

Versiones estables al 7 de diciembre de 2026 (crates.io). Verificado aquí: `rdkafka` 0.40 (librdkafka 2.16.0 compilada con las features por defecto `libz` y `tokio`), `clickhouse` 0.15.3 (features `uuid`, `inserter`; `with_option` está obsoleto en favor de `with_setting`), `axum` 0.8.9, `tokio` 1.54.1, `prometheus-client` 0.26.0, `serde` 1.0.229, `serde_json` 1.0.157, `sha2` 0.11.3, `uuid` 1.29.3, `moka` 0.12.16, `clap` 4.6.10 compilan juntos con Rust 1.98.1. También: `anyhow` 1.0.105, `thiserror` 2.0.21, `regex` 1.13.2, `tracing` 0.1.44, `tracing-subscriber` 0.3.23.

`rdkafka` 0.40.0 (código del crate en esta máquina): `StreamConsumer::split_partition_queue` (sobre `Arc<StreamConsumer>`), `StreamPartitionQueue::recv`, `Consumer::assign`, `fetch_metadata` y `fetch_watermarks`, `TopicPartitionList::add_partition_offset` con `Offset::Offset` u `Offset::Beginning`; la cola principal debe seguir atendiéndose con `StreamConsumer::recv`. `Cargo.lock` resuelve `rdkafka` 0.40.0, `rdkafka-sys` 4.11.1+2.16.0 y `tracing-subscriber` 0.3.24. `clickhouse` 0.15.3: `Insert::with_setting("query_id", …)` pasa el id como parámetro de la URL, igual que el propio crate con su `settings::QUERY_ID`.

`axum` 0.8.9, `axum-core` 0.5.6 y `prometheus-client` 0.26.0 (código de los crates en esta máquina, resueltos en `Cargo.lock`): `axum::serve` sobre `tokio::net::TcpListener` (feature `tokio`), `DefaultBodyLimit::max`, el extractor `Bytes` lee el cuerpo por `http_body_util::Limited` y responde 413 al pasar el tope; `Registry::register` sin `_total` (el codificador lo agrega a los contadores), `Family`, `Counter::inc_by`, `Gauge::set` (i64), `Histogram::new(buckets)`, `#[derive(EncodeLabelSet)]`, `encoding::text::encode` (OpenMetrics, termina en `# EOF`). Productor de librdkafka 2.16.0 (`CONFIGURATION.md` de `rdkafka-sys` 4.11.1+2.16.0): `enable.idempotence`, `acks` (`all` = -1), `message.max.bytes` (mínimo 1000, por defecto 1000000), `message.timeout.ms`; `FutureProducer::send_result` encola sin esperar y devuelve un `DeliveryFuture`.

## Agrupación y evaluación

| Fuente | Qué fija |
| --- | --- |
| Amigó et al., «A comparison of extrinsic clustering evaluation metrics based on formal constraints», doi:10.1007/S10791-008-9066-8 | BCubed: precisión y recuerdo por elemento, únicas que cumplen las cuatro restricciones formales |
| https://docs.sentry.io/concepts/data-management/event-grouping/ | agrupación por pila con marcos in-app, parámetros fuera del mensaje |
| https://prometheus.io/docs/alerting/alertmanager/ | agrupación de notificaciones como control de cardinalidad |

## Vacante

https://posthog.com/careers/backend-engineer-error-tracking y https://builtin.com/job/backend-engineer-error-tracking/8122994 (consultadas 7 dic 2026; la copia de Built In la marca retirada el 27 ene 2026). Requisitos V1 a V11 tal como los lista `00-meta-y-contexto.md` de la investigación de la idea: V1 pipeline en Rust de millones de eventos por minuto; V2 excepciones de los SDKs; V3 minificación, source maps y símbolos; V4 picos; V5 cardinalidad de alertas por umbral; V6 agrupación; V7 observabilidad; V8 resiliencia; V9 Kafka y ClickHouse; V10 Grafana y Terraform; V11 trabajo proactivo de product engineer.
