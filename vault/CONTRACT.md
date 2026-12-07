# Contrato de rastro

Fecha: 7 de diciembre de 2026. Fuente única de qué debe hacer el sistema y de las decisiones cerradas. Las fuentes y versiones verificadas están en `vault/RESEARCH.md`; los límites, solo en `LIMITATIONS.md`.

## 1. Qué es

rastro es un pipeline de ingestión de excepciones propio, en Rust, de una sola máquina. Recibe excepciones con la forma del evento `$exception` de PostHog por HTTP y por Kafka, simboliza marcos de JavaScript minificado con source maps (ECMA-426) y marcos de JVM ofuscados con mapeos de R8, agrupa las excepciones en issues, detecta picos por issue con control de cardinalidad de alertas y escribe eventos, issues y alertas a ClickHouse local. Todo se mide contra verdad conocida en la máquina de referencia (Arch Linux, Ryzen 5 5600G de 6 núcleos y 12 hilos, 14 GiB de RAM útiles para el proyecto).

Fuera de alcance: símbolos nativos (DWARF, dSYM, PDB, minidumps), mapas de Hermes, agrupación con IA, interfaz de usuario, multi-tenencia, despliegue en nube y cualquier motor de consultas. ClickHouse es solo destino de escritura.

Reglas de producto:

- Simbolización, agrupación y detección de picos son código propio. El workspace no depende de `symbolic*`, `sourcemap`, `proguard`, `swc_sourcemap`, `oxc_sourcemap` ni de código de Cymbal o Symbolicator.
- La biblioteca `source-map` de Mozilla y R8 retrace solo se usan en scripts de verificación, nunca dentro de rastro.
- Ninguna app de ejemplo ni suite de terceros se parchea para que pase. Lo que no pasa cuenta como falla o se excluye con motivo publicado.
- Una verificación que requiere una herramienta ausente, Docker inaccesible o sudo sale con código 77.

## 2. Arquitectura

Workspace de Cargo con dos crates, Rust 1.98.1 fijado en `rust-toolchain.toml` (componentes `rustfmt` y `clippy`), edición 2024, `Cargo.lock` versionado.

| Crate | Tipo | Contenido | Dependencias permitidas |
| --- | --- | --- | --- |
| `crates/rastro-core` (`rastro-core`) | biblioteca | modelo del evento, decodificador ECMA-426, mapeos R8, simbolización con almacén y caché, normalización y huella, reglas, picos, alertas, runner de conformidad | `serde`, `serde_json`, `sha2`, `uuid`, `thiserror`, `moka` (sync), `regex`. Prohibido: `tokio`, `rdkafka`, `clickhouse`, `axum`, `hyper`, `reqwest`, `prometheus-client` |
| `crates/rastro` (`rastro`) | binario | CLI, servidor HTTP, consumidor y productor Kafka, escritor ClickHouse, métricas, generador de carga | `rastro-core`, `tokio`, `axum`, `rdkafka`, `clickhouse`, `prometheus-client`, `clap`, `anyhow`, `tracing`, `tracing-subscriber`, `serde`, `serde_json`, `uuid` |

El comando único de chequeo es `make check`: `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`, la frontera de dependencias de `rastro-core`, la compilación de los scripts de Python y sus pruebas unitarias (`verify/test_*.py`, sin servicios ni herramientas externas; el código común de los scripts vive en el paquete `verify/lib/`). El CI corre el mismo comando. `make check` no necesita Docker, Node, JDK ni red más allá de descargar crates.

Subcomandos del binario `rastro` (interfaz estable que usan los scripts de verificación):

| Subcomando | Entrada | Salida |
| --- | --- | --- |
| `rastro symbolicate --symbols DIR` | JSONL de eventos por stdin | JSONL por stdout, un evento por línea de entrada, en el mismo orden, con cada `stacktrace` reemplazada por `{"type":"resolved","frames":[...]}` (§4.4) |
| `rastro group --symbols DIR --rules FILE` | JSONL de eventos por stdin | JSONL `{"uuid","issue_id","fingerprint","fingerprint_source"}` por línea de entrada, en orden (§5) |
| `rastro spikes --config FILE` | JSONL `{"ts":<unix ms>,"issue_id":"<str>"}` ordenado por `ts` | JSONL de objetos `spike`, `alert` y `notification` (§6) |
| `rastro ecma426 --suite DIR --exclusions FILE --report FILE` | checkout de tc39/source-map-tests | línea `ECMA426 ...` y reporte JSON (§9) |
| `rastro serve` | configuración por variables de entorno (§7.6) | pipeline completo |
| `rastro loadgen ...` | corpus o archivo de eventos | eventos en Kafka y reporte JSON (§7.7) |

Estructura del repositorio de producto: `crates/`, `fixtures/` (apps de ejemplo, eventos, reglas, casos), `verify/` (scripts de verificación, Python 3 de la biblioteca estándar y scripts de Node o Java donde haga falta), `scripts/` (`fetch.py`, `env.py`, `readme.py`), `deploy/` (OpenTofu, ClickHouse, Prometheus, Grafana, Dockerfile), `reports/` (reportes publicados), `Makefile`. Se ignoran `target/`, `build/` (artefactos y reportes de cada corrida) y `.cache/` (herramientas y suites descargadas).

`scripts/fetch.py` (`make fetch`) descarga con versión fijada y, cuando hay suma publicada o fijada aquí, verifica sha256: el jar de R8, la suite tc39/source-map-tests en su commit, las dependencias de Node con `npm ci` en `fixtures/js/`, OpenTofu y su proveedor, y las imágenes de Docker. Después de `make fetch` y `cargo build --release --locked`, toda la verificación sin servicios corre sin red.

## 3. Entrada: evento `$exception`

Forma compatible con la API de captura de PostHog y con los tipos de entrada de Cymbal (leídos solo como referencia de formato):

- Sobre: `event` (debe ser `$exception`), `distinct_id` (en la raíz o en `properties.distinct_id`), `properties`, `timestamp` opcional (ISO 8601), `uuid` opcional (si falta, la captura HTTP asigna un UUID v4), `api_key` o `token` opcionales e ignorados.
- `properties.$exception_list`: lista no vacía de excepciones. Cada una: `type` (string), `value` (string, por defecto vacío), `mechanism` opcional (`handled`, `synthetic`, `type`, `source`, `exception_id`, `parent_id`), `module` opcional, `thread_id` opcional, `stacktrace` opcional con `type` igual a `raw` o `resolved` y `frames`.
- Cadenas encadenadas: la lista conserva el orden recibido; la huella se calcula sobre la cadena completa.
- Orden de marcos: del más externo al más interno; el último marco es donde se lanzó la excepción (convención de Sentry y PostHog).
- Marcos JavaScript: `platform` igual a `web:javascript`, `node:javascript` o `javascript`; campos `filename`, `function`, `lineno` y `colno` (ambos base 1; las columnas cuentan unidades UTF-16, como las reporta V8), `chunk_id` (alias `chunkId`) opcional, `in_app` (por defecto `true`) y `synthetic` (por defecto `false`).
- Marcos Java: `platform` igual a `java`; campos `module` (clase), `function` (método), `filename`, `lineno`, `map_id` opcional, `method_synthetic`, `in_app`, `synthetic`. Si falta `map_id` y `filename` tiene la forma `r8-map-id-<hex>`, ese hex es el `map_id` (R8 9.x lo escribe así en el atributo SourceFile).
- Otras plataformas, incluida `custom`, pasan sin simbolizar con `resolved` según su origen.
- Propiedades usadas en agrupación: `$exception_fingerprint` (string; una lista de strings se une con `:`), `$exception_level`, `$exception_handled` derivado de `mechanism.handled` de la primera excepción.
- Propiedades de medición que rastro conserva sin interpretar: `$rastro_run_id`, `$rastro_seq`, `$rastro_sent_at` (unix ms).

Un evento es inválido (y va a la cola de mensajes muertos, §7.3) si no es JSON, si `event` no es `$exception`, si falta `$exception_list` o está vacía, o si una excepción no tiene `type`.

## 4. Simbolización

### 4.1 Almacén de símbolos

Directorio en disco (`RASTRO_SYMBOL_DIR`, o `--symbols`):

- `js/<id>.map`: source map (normal o indexado) y `js/<id>.min.js`: el archivo minificado correspondiente. `<id>` es el `chunk_id` del marco; si no hay `chunk_id`, es el sha256 hexadecimal (32 primeros caracteres) del `filename` sin query ni fragmento.
- `jvm/<map_id>.txt`: mapeo de R8.

Un símbolo ausente deja el marco sin resolver (`resolve_failure: "missing_symbol_set"`) y el evento se ingiere. Un símbolo presente que no se puede parsear vuelve el evento muerto con motivo `corrupt_symbol_set`: se guarda para reprocesarlo cuando se corrija, en lugar de crear un issue con una huella sin resolver.

Caché: `moka` sincrónica con peso en bytes estimados de la estructura ya parseada; capacidad `RASTRO_SYMBOL_CACHE_BYTES` (por defecto 1 GiB; `0` desactiva la caché y cada consulta lee y parsea del disco). Caché negativa de ausentes con TTL de 60 s.

### 4.2 Source maps (ECMA-426)

Decodificador propio según el borrador vigente de ECMA-426 (30 de noviembre de 2026):

- `version` debe ser 3. Campos desconocidos se ignoran.
- `mappings`: VLQ base64 con segmentos de 1, 4 o 5 campos; segmentos de 2 o 3 campos son inválidos; valores fuera de 32 bits son error; índice de fuente fuera de rango o línea o columna original negativas dejan la posición original nula; índice de nombre fuera de rango deja el nombre nulo; columna generada negativa salta el segmento.
- `sources` con `sourceRoot` (si no termina en `/` se le agrega), `sourcesContent`, `names`, `ignoreList` (y `x_google_ignoreList` si falta `ignoreList`).
- Mapas indexados: `sections` con `offset` (`line`, `column`) y `map`; secciones ordenadas y sin solaparse; una sección no puede ser otro mapa indexado; el `offset.column` solo aplica a la primera línea de la sección.
- Búsqueda: se toma el último mapping cuya posición generada (línea, columna) es menor o igual a la consultada, comparando primero línea y después columna, y se devuelven todas sus posiciones originales; rastro usa la primera.
- Columnas en unidades UTF-16. Toda lectura de texto fuente (minificado u original) indexa por unidades UTF-16.

Resolución de un marco JS: (`lineno`−1, `colno`−1) se busca en el mapa; el resultado da `source`, `line` y `column` originales en base 1. El nombre de función original se obtiene con este método propio: en el archivo minificado se recorren los mappings anteriores a la posición del marco, de atrás hacia adelante, hasta el primero cuyo texto minificado en esa posición es igual a `function` del marco (sin prefijos como `Object.` ni `async `), y se usa el nombre original de ese mapping; si no hay coincidencia, el nombre del mapping en la posición del marco; si tampoco, el nombre minificado. `context_line` es la línea original desde `sourcesContent`. `in_app` es falso si el `source` resuelto contiene `node_modules/` o si su índice está en `ignoreList`.

### 4.3 Mapeos de R8

Parser propio del formato de R8 (versión de mapeo hasta 2.2, la que emite R8 9.5.34):

- Cabeceras `# compiler`, `# compiler_version`, `# pg_map_id`, `# pg_map_hash` y metadatos JSON en comentarios: `com.android.tools.r8.mapping` (versión; una versión mayor a la soportada se acepta con aviso y se ignora lo que no se entiende), `sourceFile`, `com.android.tools.r8.synthesized`, `com.android.tools.r8.rewriteFrame` (condiciones `throws(...)` y acciones `removeInnerFrames(n)`), `com.android.tools.r8.outlineCallsite`, `com.android.tools.r8.residualsignature`.
- Líneas de clase `original -> ofuscada:` y de miembro con rangos `a:b:tipo metodo(args):c:d -> nombre` y sus formas sin rango o con línea original única.
- Marcos en línea: varias líneas consecutivas con el mismo rango ofuscado y el mismo nombre ofuscado forman una pila de inlining; la primera es la más interna.
- Resolución de un marco Java: con `map_id`, clase y método ofuscados y línea, se eligen los miembros cuyo rango contiene la línea y se expande la pila de inlining en orden externo→interno dentro de la lista de salida. Marcos de clases sintetizadas sin línea original se descartan como lo hace retrace. Si quedan alternativas ambiguas, se toma la primera del archivo y se marca `resolve_failure: "ambiguous"` en los marcos expandidos.

### 4.4 Marco resuelto (salida)

`{"raw_index":int, "lang":"javascript"|"java"|"unknown", "resolved":bool, "resolve_failure":str|null, "in_app":bool, "mangled_name":str, "resolved_name":str|null, "source":str|null, "line":int|null, "column":int|null, "module":str|null, "context_line":str|null, "synthetic":bool}`. Para JS, `source` es la ruta resuelta y `column` va en base 1; para Java, `source` es el nombre de archivo (p. ej. `Main.java`), `module` la clase original y `column` es nulo. Orden externo→interno; una expansión en línea ocupa varias posiciones consecutivas con el mismo `raw_index`.

## 5. Agrupación

Prioridad (documentada por PostHog): 1) huella del cliente `$exception_fingerprint` → `fingerprint_source: "client"`, huella igual al valor; 2) primera regla que coincide, en orden → `"rule"`, huella `rule:<id>`; 3) huella generada → `"generated"`, huella `v1:<sha256 hex>`.

Reglas (`RASTRO_RULES_PATH` o `--rules`): JSON `{"rules":[{"id","filters":{...}}]}`; filtros combinados con Y: `exception_types` (lista; coincide si algún tipo de la cadena está), `exception_values_regex` (expresión regular sobre cualquier `value`), `exception_sources_contains` (subcadena en algún `source` resuelto), `exception_level`, `exception_handled` (bool). Las expresiones regulares usan el crate `regex`. Un filtro desconocido hace fallar la carga de reglas.

Huella generada (por cada excepción de la cadena, en orden, se agregan componentes al hash):

1. El `type`.
2. Si la excepción tiene marcos resueltos `in_app`: el marco `in_app` resuelto más interno normalizado. JS: `source` normalizado (sin origen de URL, sin query, sin prefijos `webpack://`, `file://` ni `./`, y con segmentos de hash `[.-][0-9a-f]{8,}` quitados del nombre de archivo), `resolved_name` y `context_line` normalizada (espacios colapsados). Java: `module` sin sufijos sintéticos (`$$ExternalSynthetic...`, `$$Lambda...`, `$<n>` de clases anónimas) y `resolved_name` sin el sufijo numérico de lambdas (`lambda$foo$0` → `lambda$foo`). Sin números de línea ni columna.
3. Si hay marcos pero ninguno `in_app` resuelto: el marco más interno sin resolver (`filename` normalizado y `function`).
4. Si no hay marcos: el `value` normalizado (UUID → `<uuid>`, hexadecimal `0x…` o de 8 o más dígitos → `<hex>`, correos → `<email>`, URL → `<url>`, fechas ISO → `<date>`, cadenas entre comillas → `<str>`, números → `<n>`).

Sin etapa de similitud. Issue: `issue_id` = UUID v5 (espacio `6ba7b811-9dad-11d1-80b4-00c04fd430c8`, nombre = huella). Una huella apunta a exactamente un issue; la fusión manual queda fuera de alcance.

## 6. Picos y alertas

Detector por issue con la semántica documentada por PostHog:

- Cubetas de 5 minutos alineadas a la época Unix. Una cubeta se cierra cuando llega un evento de una cubeta posterior o al terminar la entrada; se evalúa cada cubeta al cerrarse (PostHog evalúa cada hora; rastro evalúa en cada cierre).
- Línea base: promedio del issue en las 12 cubetas anteriores (una hora). Una cubeta sin eventos del issue pero con eventos del proyecto cuenta como 0; se excluyen las cubetas anteriores al primer evento del issue y las cubetas sin ningún evento del proyecto.
- Issue nuevo o con menos de 3 cubetas de historia: la línea base es el promedio, sobre los demás issues con historia, de su promedio por cubeta en la última hora; si no hay otros issues, 0.
- Pico si `count >= min_threshold` y `count > multiplier × baseline`. Tras un pico, el issue queda en silencio `snooze_minutes`: no emite picos.
- Valores por defecto (`fixtures/spikes/config.json` y `RASTRO_SPIKES_CONFIG`): `bucket_seconds: 300`, `baseline_buckets: 12`, `min_history_buckets: 3`, `multiplier: 3.0`, `min_threshold: 20`, `snooze_minutes: 60`.

Control de cardinalidad: cada pico dispara exactamente una alerta. Por ventana de 300 s (`alerts.window_seconds`), como máximo `alerts.max_notifications_per_window` = 10 notificaciones: las primeras 9 alertas salen como notificaciones individuales; si llegan más, todas las siguientes quedan `suppressed` y al cerrar la ventana sale una notificación resumen (`digest: true`) que lista sus issues. Ninguna alerta se pierde: toda alerta queda registrada con su estado.

Salida de `rastro spikes` (JSONL): `{"kind":"spike","issue_id","bucket_start"(unix s),"count","baseline"}`, `{"kind":"alert","issue_id","bucket_start","window_start","status":"emitted"|"suppressed"}`, `{"kind":"notification","window_start","issue_ids":[...],"digest":bool}`.

Canal local de notificaciones del pipeline: archivo JSONL (`RASTRO_NOTIFY_PATH`) con los objetos `notification`, y tabla `rastro.alerts` con cada alerta y su estado.

## 7. Pipeline

### 7.1 Flujo

HTTP (`POST /i/v0/e/` con un evento, `POST /batch/` con `{"batch":[...]}`) → productor Kafka idempotente (`enable.idempotence=true`, `acks=all`) al tópico `exceptions` (12 particiones, clave `distinct_id`, `max.message.bytes` 4 MiB). La respuesta HTTP es 200 `{"status":1}` solo después del ack de Kafka; 400 si el cuerpo no es JSON o un evento no es `$exception`; 413 si el cuerpo pasa de 4 MiB; 503 si Kafka no confirma.

Consumidor: asignación manual de las 12 particiones (sin grupo de consumidores); al arrancar, cada partición empieza en `max(kafka_offset)+1` leído de `rastro.events` (o en el inicio si no hay filas). Una tarea por partición: lote → validar → simbolizar → agrupar → picos y alertas → un `INSERT` a `rastro.events` → siguiente lote. Un lote contiene solo filas de su partición y se cierra a las 20 000 filas, a los 8 MiB o a los 500 ms.

### 7.2 ClickHouse

Protocolo HTTP (puerto 8123 en el contenedor) con el crate `clickhouse` y formato RowBinary. Cada `INSERT` va con `input_format_parallel_parsing=0` y respeta los topes del lote, de modo que entra como un solo bloque en una tabla sin `PARTITION BY`: según la documentación de ClickHouse, ese insert es atómico. Base `rastro`, usuario `rastro`, contraseña `rastro` (solo escucha en 127.0.0.1).

```sql
CREATE TABLE rastro.events (
  uuid UUID,
  status Enum8('ok' = 1, 'dead' = 2),
  dead_reason LowCardinality(String),
  timestamp DateTime64(3, 'UTC'),
  inserted_at DateTime64(3, 'UTC') DEFAULT now64(3),
  distinct_id String,
  issue_id UUID,
  fingerprint String,
  fingerprint_source LowCardinality(String),
  exception_types Array(String),
  exception_values Array(String),
  exception_list String,
  properties String,
  raw String,
  kafka_partition UInt16,
  kafka_offset UInt64
) ENGINE = MergeTree ORDER BY (issue_id, timestamp);

CREATE TABLE rastro.issues (
  issue_id UUID, fingerprint String, fingerprint_source LowCardinality(String),
  name String, description String, first_seen DateTime64(3, 'UTC'), version UInt64
) ENGINE = ReplacingMergeTree(version) ORDER BY issue_id;

CREATE TABLE rastro.alerts (
  issue_id UUID, bucket_start DateTime('UTC'), window_start DateTime('UTC'),
  count UInt32, baseline Float64, status LowCardinality(String),
  inserted_at DateTime64(3, 'UTC') DEFAULT now64(3)
) ENGINE = MergeTree ORDER BY (window_start, issue_id);

CREATE VIEW rastro.dead_letters AS
  SELECT uuid, dead_reason, raw, kafka_partition, kafka_offset, inserted_at
  FROM rastro.events WHERE status = 'dead';
```

`exception_list` guarda la lista resuelta en JSON; `properties` guarda las demás propiedades en JSON; `raw` solo se llena en filas muertas (payload truncado a 64 KiB). En filas muertas sin `uuid` válido, `uuid` es UUID v5 del texto `<partición>:<offset>`. `name` y `description` del issue salen de `$issue_name` y `$issue_description` del primer evento (truncados a 255) o, si faltan, del tipo y el mensaje.

### 7.3 Cola de mensajes muertos

Las filas `status = 'dead'` de `rastro.events` (vista `rastro.dead_letters`) son la cola de mensajes muertos: se escriben en el mismo `INSERT` que los eventos válidos de su lote, así que quedan exactamente una vez. Motivos: `invalid_json`, `invalid_schema`, `oversized` (payload de más de 1 MiB), `corrupt_symbol_set`. Un evento muerto nunca detiene el lote.

### 7.4 Entrega frente a reinicios

Exactamente una fila por mensaje de Kafka: el offset vive en la misma fila que el dato y cada lote es un insert atómico, así que tras matar rastro o reiniciar Kafka se reanuda desde `max(kafka_offset)+1` sin pérdidas ni duplicados. No se usan transacciones de Kafka (dan exactamente-una-vez solo de Kafka a Kafka). Los productores son idempotentes, así que un reinicio de Kafka no duplica mensajes en el tópico. `issues` admite reescrituras (`ReplacingMergeTree`); `alerts` puede repetir una alerta de un lote reprocesado tras un `kill -9` (al menos una vez).

### 7.5 Concurrencia

Runtime `tokio` multihilo con tantos workers como `available_parallelism` (12). Una tarea asíncrona por partición; el trabajo de CPU de cada lote corre en `tokio::task::spawn_blocking`; un solo insert en vuelo por partición; HTTP y métricas en el mismo runtime. El detector de picos es un estado compartido protegido por `Mutex`, alimentado con `(issue_id, hora de recepción)`; al arrancar se reconstruye con los conteos de la última hora en `rastro.events`.

### 7.6 Configuración de `rastro serve`

Variables de entorno: `RASTRO_KAFKA_BROKERS`, `RASTRO_KAFKA_TOPIC` (`exceptions`), `RASTRO_CLICKHOUSE_URL`, `RASTRO_CLICKHOUSE_USER`, `RASTRO_CLICKHOUSE_PASSWORD`, `RASTRO_SYMBOL_DIR`, `RASTRO_SYMBOL_CACHE_BYTES`, `RASTRO_RULES_PATH`, `RASTRO_SPIKES_CONFIG`, `RASTRO_NOTIFY_PATH`, `RASTRO_HTTP_ADDR` (`0.0.0.0:13010`), `RASTRO_METRICS_ADDR` (`0.0.0.0:13011`).

### 7.7 Generador de carga

`rastro loadgen --brokers B --topic T --run-id ID --report FILE` y una de dos fuentes: `--file F` (produce cada línea de F una vez, en orden) o `--corpus F --rate R --duration S` (recorre el corpus en ciclo a R eventos/s durante S s). Cada línea que es un objeto JSON recibe `$rastro_run_id`, `$rastro_seq` (0..N−1, por línea) y `$rastro_sent_at` (unix ms al entregarla al productor); con `--corpus` también recibe un `uuid` nuevo, con `--file` conserva el suyo (o recibe uno si no tiene). Una línea que no es un objeto JSON se envía sin cambios. Productor idempotente, `acks=all`, `compression.type=lz4`, `message.timeout.ms=0`. Reporte: `{"run_id","acked","failed","rate","duration_s","first_sent_ms","last_sent_ms"}`.

### 7.8 Métricas

Formato de exposición de Prometheus con `prometheus-client` en `GET /metrics` del puerto 13011. Nombres fijos: `rastro_events_received_total{source="http"}`, `rastro_events_consumed_total`, `rastro_events_written_total` (filas `ok` insertadas), `rastro_events_dead_total{reason}` (filas `dead` insertadas), `rastro_frames_total{lang,outcome}`, `rastro_issues_created_total`, `rastro_spikes_total`, `rastro_alerts_total{status}`, `rastro_symbol_cache_hits_total`, `rastro_symbol_cache_misses_total`, `rastro_symbol_cache_bytes`, `rastro_consumer_lag{partition}`, `rastro_insert_seconds` (histograma) y `rastro_event_latency_seconds` (histograma de `inserted` menos `$rastro_sent_at` cuando existe). Los contadores de filas se incrementan solo después de que ClickHouse confirma el insert.

## 8. Entorno local

Docker (el usuario pertenece al grupo `docker`), red `rastro` y puertos publicados solo en 127.0.0.1. Declarado en `deploy/tofu/` con OpenTofu 1.13.11 y el proveedor `kreuzwerker/docker` 4.7.0, sin recursos `docker_image`: los contenedores referencian imágenes por etiqueta, y `scripts/env.py up` las descarga o construye antes de `tofu apply`.

| Contenedor | Imagen | Puertos en el host | Notas |
| --- | --- | --- | --- |
| `rastro-kafka` | `apache/kafka:4.4.0` | 19092 | KRaft de un nodo; listeners `INTERNAL://:29092` (anunciado `rastro-kafka:29092`), `EXTERNAL://:9092` (anunciado `127.0.0.1:19092`), `CONTROLLER://:9093`; factores de replicación 1; heap por defecto de 1 GiB (`KAFKA_HEAP_OPTS`) |
| `rastro-clickhouse` | `clickhouse/clickhouse-server:26.8.58.3` | 18123 | `config.d` con `max_server_memory_usage` de 4 GiB; usuario `rastro` |
| `rastro-prometheus` | `prom/prometheus:v3.16.0` | 19090 | raspa `rastro:13011` cada 5 s |
| `rastro-grafana` | `grafana/grafana:13.2.7` | 13000 | acceso anónimo de solo lectura (`GF_AUTH_ANONYMOUS_ENABLED=true`, `GF_AUTH_ANONYMOUS_ORG_ROLE=Viewer`); datasource `prometheus` (uid `prometheus`) y tablero `rastro` (uid `rastro`) aprovisionados desde `deploy/grafana/` |
| `rastro` | `rastro:local` (construida con `deploy/rastro.Dockerfile`: `rust:1.98.1-slim-trixie` para compilar, `debian:trixie-20261123-slim` para correr) | 13010, 13011 | monta `build/symbols` y `fixtures/` de solo lectura; corre `rastro serve` como PID 1 |

`scripts/env.py`: `up` (imágenes, `tofu init` y `apply`, tópico `exceptions`, esquema SQL), `reset` (vacía las tablas, borra el archivo de notificaciones y recrea el contenedor `rastro` para que sus contadores empiecen en cero), `down` (`tofu destroy`). El tablero muestra: eventos recibidos y escritos por segundo, muertos por motivo, proporción de marcos resueltos por lenguaje, aciertos y bytes de la caché, retraso por partición, p99 de insert y de latencia de extremo a extremo, issues creados, picos y alertas emitidas y suprimidas.

Presupuesto de memoria: Kafka 1 GiB de heap, ClickHouse 4 GiB, caché de símbolos 1 GiB; la suma de picos de RSS se mide (§9).

## 9. Verificación

Cada script de `verify/` imprime sus líneas resumen exactamente con el formato de la tabla, sale con 0 (pasa), 1 (falla) o 77 (falta herramienta o permiso), y escribe `build/reports/<nombre>.json` con al menos `{"lines":[...líneas impresas...],"exit_code":n,"generated_at":"<ISO 8601>"}` más los datos por elemento indicados. Las fracciones se imprimen con 4 decimales. Las corridas que necesitan servicios llaman primero a `scripts/env.py reset`.

| Script | Líneas | Pasa si | Datos del reporte |
| --- | --- | --- | --- |
| `rastro ecma426 --suite .cache/source-map-tests --exclusions fixtures/ecma426/exclusions.json --report build/reports/ecma426.json` | `ECMA426 total=N pass=P fail=F` | toda falla está en `exclusions.json` (`[{"name","reason"}]`, motivo no vacío) | `results: [{"name","pass","detail"}]` |
| `verify/symb_js.py` | `SYMB-JS total=N ok=K exactitud=X` y `SYMB-JS-BORDES indexados_ok=0\|1 utf16_ok=0\|1` | X ≥ 0.90 y ambos bordes en 1 | `frames` y `edges.indexed.frames`, `edges.utf16.frames` (abajo) |
| `verify/ref_js.py` | `REF-JS total=N iguales=I distintos=D sin_explicar=U` | U = 0 | `positions: [{"uuid","frame","truth","mozilla","rastro"}]` con `source`, `line`, `column` (base 1) |
| `verify/symb_jvm.py` | `SYMB-JVM total=N ok=K exactitud=X` | X ≥ 0.95 | `frames`, `mapping_file` |
| `verify/ref_jvm.py` | `REF-JVM total=N iguales=I distintos=D sin_explicar=U` | U = 0 | `frames: [{"uuid","frame","truth","retrace","rastro"}]` con `module`, `function`, `source`, `line` |
| `verify/grouping.py` | `GROUPING eventos=E grupos=G issues=I bcubed_p=x bcubed_r=y bcubed_f1=z`, `GROUPING-VERSIONES bugs=B mismo_issue=M`, `GROUPING-SEPARACION pares=P fusionados=F`, `PRIORIDAD casos=N correctos=C` | x ≥ 0.98, y ≥ 0.95, M = B, F = 0, C = N | entradas en `build/grouping/` (abajo) |
| `verify/spikes.py` | `SPIKES inyectados=N detectados=D falsos=F` y `SPIKES-CASOS total=N correctos=C` | D/N ≥ 0.95, F ≤ 0.05·N, C = N | entradas en `build/spikes/` |
| `verify/alerts.py` | `ALERTS disparadas=T emitidas=E suprimidas=S max_por_ventana=M` | E+S = T, M ≤ 10 | entrada en `build/alerts/storm.jsonl` |
| `verify/ingest_http.py` | `INGEST-HTTP total=N aceptados=A rechazados=R` | A = N | `events: [{"file","uuid","status"}]` |
| `verify/ingest_kafka.py` | `INGEST-KAFKA total=N filas=F` | F = N | `run_id`, `uuids` |
| `verify/dlq.py` | `DLQ validos=V escritos=W muertos=M esperados_muertos=X` | W = V y M = X | `run_id`; manifiesto `build/dlq/manifest.json` (`{"run_id","valid":[uuid…],"dead":[{"seq","reason"}]}`) |
| `verify/perf.py --mode warm` | `THROUGHPUT enviados=N filas=F duplicados=D eventos_min=R p99_ms=L`, `METRICS dif=X`, `MEM rss_max_total_mib=Y limite_mib=14336` | F = N, D = 0, R ≥ 1 000 000, L ≤ 5000, X = 0, Y < 14336 | `run_id`, `acked`, `mem` |
| `verify/perf.py --mode cold` | `THROUGHPUT-FRIO eventos_min=R` | R ≥ 100 000 | `run_id`, `acked` |
| `verify/resilience.py` | `RESILIENCE enviados=N filas=F duplicados=D reinicios=K` | F = N, D = 0, K ≥ 2 | `run_id`, `acked`, `restarts` |
| `verify/grafana.py` | `GRAFANA salud=ok tablero_rastro=1` | ambas | respuestas |
| `verify/iac.py` | `IAC validate=0 plan=0` | ambos 0 | salidas |
| `verify/reqs.py` | `REQS total=11 cubiertos=C` | C = 11 | filas |

Formato de los datos por elemento:

- Marco de simbolización: `{"app","version","variant","case","uuid","frame","minified":{"file","lineno","colno"},"truth":{...},"rastro":{...}}`. `frame` es el índice en los marcos resueltos de `$exception_list[0]` del evento `uuid` en la salida de `rastro symbolicate`. JS: `variant` es el minificador (`esbuild` o `terser`) y `truth`/`rastro` tienen `source` (relativo a `fixtures/js/apps/<app>/<version>/`), `line`, `column` (base 1) y `function`. JVM: `variant` es `r8`, `truth`/`rastro` tienen `module`, `function`, `source` (archivo) y `line`; el fuente está en `fixtures/jvm/<app>/<version>/src/` más la ruta del paquete. En `rastro`, `function` es el `resolved_name` del marco resuelto (§4.4), `module` su `module` y `source` su `source` normalizado. `minified.file` es la ruta, relativa al repositorio, del archivo minificado u ofuscado que corrió. Los marcos de `edges.*` traen además `map_file`.
- Verdad JS: pila estructurada (`Error.prepareStackTrace`, API CallSite de V8) de la misma app corriendo desde sus fuentes originales con Node; verdad JVM: `Throwable.getStackTrace()` de la app sin ofuscar. Solo marcos de la app, del más externo al más interno, alineados desde el más interno. Si la pila minificada tiene menos marcos (inlining del minificador), los marcos que no alinean cuentan como fallas.
- Normalización de `source` (verdad y rastro): se toma lo que sigue a la última aparición de `/<app>/<version>/`; si no aparece, se quita `./` inicial.
- Artefactos que deben quedar al terminar los scripts: `build/symbols/` (almacén, §4.1), `build/js/events.jsonl`, `build/js/edge/events.jsonl` (eventos de los bordes de SYMB-JS), `build/jvm/events.jsonl`, `build/grouping/events.jsonl` (sin etiquetas) y `build/grouping/labels.json` (`{"groups":{uuid:grupo},"versions":[{"bug","uuids_v1","uuids_v2"}],"separation":[{"bug_a","bug_b","uuids_a","uuids_b"}],"priority":[{"case","uuid","expected_source","expected_fingerprint"}]}`, donde `expected_fingerprint` es nulo para `generated`), `build/spikes/series.jsonl` con `build/spikes/injected.json` (`[{"issue_id","from","to"}]`, inicios de cubeta en unix s, inclusivos) y `build/spikes/cases/<nombre>.jsonl` por cada caso de `fixtures/spikes/cases.json` (`[{"name","events"|"counts","expect":[{"issue_id","bucket_start"}]}]`, con nombres que empiezan por `new_issue`, `ramp`, `below_min`, `no_data` y `snooze`), y `build/alerts/storm.jsonl` (al menos 100 issues en pico a la vez). En `ingest`, `dlq`, `perf` y `resilience`, `scripts/env.py reset` deja las tablas vacías al empezar, así que todas las filas de la tabla son de la corrida; además se distinguen por `uuid` o por `$rastro_run_id`.
- Rendimiento: R = filas / ((max(`inserted_at`) − min(`$rastro_sent_at`)) en minutos) de la corrida; L = p99 de `inserted_at − $rastro_sent_at` en ms; duplicados = filas − valores distintos de `$rastro_seq`. Caliente: 20 000 eventos/s durante 300 s con caché de 1 GiB; frío: 2 500 eventos/s durante 120 s con `RASTRO_SYMBOL_CACHE_BYTES=0`. Resiliencia: 10 000 eventos/s durante 180 s, `docker restart rastro-kafka` a los 45 s y `docker kill --signal=KILL rastro` a los 105 s seguido de `docker start rastro` 5 s después; se espera hasta 600 s a que se vacíe. `METRICS dif` es la suma de |`rastro_events_written_total` − filas `ok`| y |`rastro_events_dead_total` − filas `dead`|. `MEM` suma los VmHWM de todos los procesos de cada contenedor (rastro, Kafka, ClickHouse, Prometheus, Grafana) y el pico de RSS del generador; el reporte trae `mem.components` con los MiB de cada uno.
- Sin red: todo lo que no necesita servicios (ECMA426, SYMB-JS, REF-JS, SYMB-JVM, REF-JVM, agrupación, picos y alertas) corre dentro de `unshare -rn` después de `make fetch` y `cargo build --release --locked`; si el kernel no permite namespaces sin privilegios, sale 77.

Publicación: `reports/` versiona copias de los reportes de una corrida verificada y `scripts/readme.py` regenera las tablas del README entre `<!-- rastro:results:start -->`/`<!-- rastro:results:end -->` y `<!-- rastro:reqs:start -->`/`<!-- rastro:reqs:end -->`. La tabla de requisitos tiene una fila por requisito de la vacante (`| V1 | requisito | etiquetas |` … `V11`), y cada fila enlaza al menos una etiqueta de la tabla anterior (p. ej. `THROUGHPUT`). V11 (trabajo proactivo) se cubre con el propio reporte y el README; la claridad del README se juzga por persona.

## 10. Fases

| K | Objetivo | Cierra cuando |
| --- | --- | --- |
| K1 | Motor sin servicios: entrada, ECMA-426, simbolización JS y JVM, referencias, agrupación, picos y alertas | pasan ECMA426, SYMB-JS, SYMB-JS-BORDES, REF-JS, SYMB-JVM, REF-JVM, GROUPING, GROUPING-VERSIONES, GROUPING-SEPARACION, PRIORIDAD, SPIKES, SPIKES-CASOS y ALERTS, todo sin red, y el código propio respeta sus fronteras |
| K2 | Pipeline con servicios: ClickHouse, Kafka, HTTP, cola de muertos, métricas, entorno declarado, rendimiento y resiliencia | pasan INGEST-HTTP, INGEST-KAFKA, DLQ, THROUGHPUT (con latencia), THROUGHPUT-FRIO, RESILIENCE, METRICS, MEM, GRAFANA e IAC |
| K3 | Publicación: reportes versionados, README regenerable, tabla de requisitos, límites | README regenerable sin diferencias, REQS 11/11 y todo publicado en el remoto |

## 11. Decisiones cerradas

Formato: **Dnn** decisión. *Razón.*

### Delegadas por la idea

- **D01** Bibliotecas: `tokio` 1.54, `axum` 0.8, `serde` 1 y `serde_json` 1, `rdkafka` 0.40 (librdkafka 2.16.0 compilada desde el crate con sus features por defecto), `clickhouse` 0.15 (feature `uuid`; usar `with_setting`, `with_option` está obsoleto), `prometheus-client` 0.26, `moka` 0.12 (`sync`), `sha2` 0.11, `uuid` 1 (`v4`, `v5`, `serde`), `clap` 4 (`derive`), `anyhow` 1, `thiserror` 2, `regex` 1.13, `tracing` 0.1 y `tracing-subscriber` 0.3. Nada de crates de source maps, ProGuard ni de error tracking.
  *Razón: son los clientes mantenidos de cada sistema y se verificó que compilan juntos con Rust 1.98.1 en esta máquina; lo que la idea exige propio queda en `rastro-core` sin ellos.*
- **D02** ClickHouse por HTTP con RowBinary; tablas de §7.2 (`events` MergeTree sin particiones, `issues` ReplacingMergeTree, `alerts` MergeTree, vista `dead_letters`); sin deduplicación en destino: inserts atómicos de un solo bloque por lote de una partición.
  *Razón: un insert de un bloque en una partición es atómico según la documentación de ClickHouse, y guardar el offset en la fila hace innecesaria la deduplicación posterior y deja `duplicados=0` medible en crudo.*
- **D03** Entrega: exactamente una fila por mensaje con offsets guardados en ClickHouse y reanudación desde `max(kafka_offset)+1`; productores idempotentes; sin transacciones de Kafka ni commits de grupo.
  *Razón: el destino no es Kafka, así que las transacciones no cubren el tramo a ClickHouse; el offset en la misma escritura sí.*
- **D04** Huella de §5: tipo + marco `in_app` resuelto más interno normalizado (o marco sin resolver, o mensaje normalizado), por cada excepción de la cadena, SHA-256; sin números de línea; sin etapa de similitud.
  *Razón: el marco interno con función y línea de contexto es estable entre versiones y entre rutas de llamada y separa sitios distintos; una etapa de similitud solo se justificaría si BCubed falla, y agrega riesgo de fusión.*
- **D05** Picos: cubetas de 5 min, línea base de 12 cubetas, respaldo con el promedio de otros issues si hay menos de 3 cubetas de historia, multiplicador 3.0, mínimo 20 por cubeta, silencio 60 min, evaluación en cada cierre de cubeta.
  *Razón: sigue la semántica documentada por PostHog; sus valores por defecto no son públicos, y 3×/20 dejan los falsos positivos con ruido de Poisson en un orden despreciable a las tasas del corpus.*
- **D06** Cardinalidad: tope de 10 notificaciones por ventana de 300 s (9 individuales + 1 resumen con todas las suprimidas), silencio por issue de D05, registro de toda alerta en `rastro.alerts` y canal local en archivo JSONL.
  *Razón: es el patrón de agrupación de Alertmanager con un tope duro, y el registro con estado hace verificable que ninguna alerta se pierde.*
- **D07** Almacén de símbolos en disco (§4.1) y caché `moka` acotada por bytes, 1 GiB por defecto, desactivable con 0.
  *Razón: Symbolicator usa 5 GiB solo para ProGuard; 1 GiB cabe con Kafka y ClickHouse en 14 GiB y basta para el corpus.*
- **D08** Herramientas: esbuild 0.28.2 (empaqueta y minifica) y terser 5.51.4 (minifica el paquete de esbuild componiendo el mapa de entrada), Node 26.13.0 local, `source-map` 0.8.0 de Mozilla como referencia, R8 9.5.34 (jar de Google Maven, sha256 `4707833a0187bc2715a0f7da0193954a27e411bfdf2f4ebdd320d35fdb630a35`) con retrace del mismo jar, JDK 17.0.21 local con `javac --release 17`. Sin ProGuard.
  *Razón: dos minificadores reales distintos y la composición de mapas son el caso real; R8 es el ofuscador por defecto de Android y su formato es un superconjunto del de ProGuard, que agregaría una herramienta GPL sin rasgos de formato nuevos.*
- **D09** Apps y corpus: dos apps JS (`shop` y `notes`), cada una en `v1` y `v2` (líneas desplazadas y nombres minificados distintos), con al menos 15 sitios de lanzamiento cada una; una app JVM (`ledger`, `v1`) con al menos 20 sitios, incluidos métodos que R8 pone en línea, lambdas (clases sintetizadas) y clases internas. Corpus de agrupación generado desde las pilas reales de esas apps: por bug, variantes de mensaje con parámetros, al menos dos rutas de llamada, ambos minificadores y ambas versiones; al menos 5 pares de bugs distintos con el mismo tipo y mensaje; al menos 6 casos de prioridad. Sin datasets públicos.
  *Razón: con apps propias la verdad es exacta; las licencias de los datasets académicos no se pudieron verificar.*
- **D10** Umbrales: SYMB-JS ≥ 0.90; SYMB-JVM ≥ 0.95; BCubed precisión ≥ 0.98 y recuerdo ≥ 0.95; picos D/N ≥ 0.95 y F ≤ 0.05·N; latencia p99 ≤ 5000 ms a 20 000 eventos/s; rendimiento en frío ≥ 100 000 eventos/min; rendimiento caliente ≥ 1 000 000 eventos/min (fijado por la idea).
  *Razón: la exactitud JS depende también de la granularidad de los mapas y del inlining de los minificadores (lo que REF-JS separa de los errores de rastro); los mapeos de R8 son exactos por línea; el corpus es propio y la precisión pesa más que el recuerdo porque fusionar bugs esconde fallas.*
- **D11** Concurrencia de §7.5: tokio con 12 workers, una tarea por partición (12), CPU en `spawn_blocking`, un insert en vuelo por partición.
  *Razón: una partición por hilo usa los 12 hilos sin coordinación entre tareas y conserva el orden por partición que exige D03.*
- **D12** Docker con imágenes fijadas (§8), red propia y puertos solo en 127.0.0.1; rastro también en contenedor.
  *Razón: el usuario ya tiene acceso a Docker sin sudo; los binarios nativos de Kafka, ClickHouse y Grafana no están instalados y no se instala nada del sistema.*
- **D13** OpenTofu 1.13.11 (MPL 2.0; tarball de GitHub con sha256 `a1a6709a90d0e83a8ad8108df9a1aeec7e9d33127670e5a4ccbe244125a79e44`) en `.cache/tools/`, proveedor `kreuzwerker/docker` 4.7.0 contra el demonio local.
  *Razón: licencia abierta frente a la BUSL de Terraform ≥ 1.6; se verificó aquí que `validate` y `plan` funcionan sin nube con ese proveedor.*
- **D14** Métricas en formato de exposición de Prometheus (§7.8), Prometheus v3.16.0 raspando cada 5 s, tablero `rastro` aprovisionado (§8).
  *Razón: Grafana no raspa `/metrics` por sí mismo; Prometheus es su fuente nativa (`type: prometheus`).*
- **D15** Python 3 solo con biblioteca estándar para orquestar y medir; Node (`.mjs`) para construir apps JS, capturar su verdad y correr la referencia de Mozilla; Java para la app JVM y su verdad; Rust para el runner ECMA-426 y el generador de carga.
  *Razón: cada oráculo corre en el entorno que produce su verdad; Python sin dependencias no sostiene 20 000 eventos/s con un productor idempotente.*
- **D16** Ventanas y reporte de §9: caliente 20 000/s × 300 s, frío 2 500/s × 120 s, resiliencia 10 000/s × 180 s; reportes JSON en `build/reports/` con `lines`, `exit_code`, `generated_at` y los datos por elemento; `reports/` publica copias de una corrida verificada.
  *Razón: 300 s a 1.2 M/min son 6 M de eventos, suficientes para un p99 estable y dentro del disco y la memoria; los datos por elemento permiten recalcular cada cifra fuera del script.*

### Abiertas por el diseño

- **D17** Tres fases: K1 sin servicios, K2 con servicios, K3 publicación.
  *Razón: el README regenerable necesita reportes de una corrida ya verificada, así que la publicación va después de la fase que mide; K1 y K2 se separan porque las mediciones de K2 dependen de que el motor ya sea correcto.*
- **D18** Captura HTTP publica en Kafka y no procesa en línea.
  *Razón: un solo camino de procesamiento (como PostHog: captura → Kafka → Cymbal), y la respuesta HTTP queda atada a la durabilidad en Kafka.*
- **D19** Un símbolo corrupto vuelve el evento muerto; un símbolo ausente no.
  *Razón: con un mapa ausente PostHog igual agrupa por marcos sin resolver; con uno corrupto el evento se puede reprocesar al corregirlo en lugar de crear un issue espurio.*
- **D20** Licencia MIT.
  *Razón: el proyecto es abierto y PostHog usa MIT fuera de `ee`.*
- **D21** Las cubetas del pipeline usan la hora de recepción; las de `rastro spikes` usan el `ts` de entrada.
  *Razón: el reloj del cliente no es confiable y la hora de recepción hace reproducibles las corridas de carga.*

### Contradicciones resueltas

- La idea pide que «la verificación completa» corra dentro de `unshare -rn`, pero las verificaciones con servicios hablan con contenedores por TCP en 127.0.0.1, que no existe dentro de un namespace de red nuevo. Se resuelve: corre sin red todo lo que no usa servicios (§9); las corridas con servicios solo usan 127.0.0.1 y la red interna de Docker.
- La idea habla de 14 GiB de RAM y el entorno informa 16 GB físicos: el límite de memoria medido es 14 336 MiB, como fija la idea.
- La idea pide marcos «de JVM/Android»: la app JVM se ofusca con R8 en modo classfile y corre en la JVM local; el formato de mapeo y retrace son los mismos que en Android, sin emulador.
