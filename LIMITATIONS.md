# Límites de rastro

Fuente única de lo que el proyecto no demuestra. Ningún otro archivo repite estos límites.

## Alcance

- Solo source maps y mapeos de ofuscación de R8. No hay símbolos nativos (DWARF, dSYM, PDB, minidumps) ni mapas de Hermes.
- La app JVM se ofusca con R8 en modo classfile y corre en la JVM local, no en Android ni en un emulador. Las pilas de ART pueden diferir en marcos sintéticos.
- No hay interfaz de usuario, multi-tenencia, fusión manual de issues ni despliegue en nube. ClickHouse es solo destino de escritura.
- Las fuentes de un source map no se resuelven como URL contra la ubicación del mapa: la ruta es `sourceRoot` (con `/` agregada si falta) seguida de la entrada de `sources`, sin normalizar `..` ni `./`. Un `sourceRoot` vacío no agrega prefijo.
- El nombre de función original de JavaScript usa una aproximación de los caracteres de identificador de ECMAScript (alfanuméricos de Unicode, `$`, `_`, ZWNJ y ZWJ).
- El nombre de función de un marco `<anonymous>` sale de un recorrido léxico del fuente original, no de un parser: una flecha sin llaves y sin `;` al final de su sentencia, un `/` después de `}` o un `:` de un operador ternario antes de una función pueden dar la función equivocada. La coincidencia del recorrido hacia atrás que «nombra una función» mira solo el texto que sigue al identificador, así que una llamada (`s(…)`) también cuenta.
- La app JVM solo produce clases sintetizadas por el desempaquetado de enums de R8: en modo classfile R8 no desazucara lambdas, así que los marcos de clases `$$ExternalSyntheticLambda` que se ven en Android no se ejercitan.
- Los metadatos JSON de un mapeo de R8 se leen solo si caben en una línea de comentario, como los escribe R8; un objeto repartido en varias líneas, como algunos ejemplos de retrace.md, se ignora.
- Una sola máquina: las cifras de rendimiento no dicen nada sobre escalar a varios nodos ni sobre réplicas de Kafka o ClickHouse.

## Medición

- La verdad de simbolización sale de apps de ejemplo propias. Una app real puede usar construcciones o configuraciones de minificador que estas apps no cubren.
- La exactitud de JavaScript depende también de la granularidad de los mapas que emite cada minificador y de las funciones que el minificador pone en línea. REF-JS separa esas diferencias de los errores de rastro.
- El corpus de agrupación es generado desde esas apps; no se usaron datasets públicos porque sus licencias no se pudieron verificar. Un buen BCubed sobre este corpus no implica lo mismo sobre excepciones de producción.
- La huella generada no usa números de línea: dos lanzamientos con el mismo tipo y mensaje dentro del mismo método Java, con la misma clase y sin línea de contexto que los distinga, caen en el mismo issue.
- Los valores por defecto de la detección de picos de PostHog no son públicos; los de rastro son propios.
- Las verificaciones que usan Kafka, ClickHouse, Prometheus y Grafana hablan con contenedores por 127.0.0.1, así que no corren dentro de un namespace de red aislado. Solo la verificación sin servicios corre sin red.
- `Detector::restore` reproduce el detector solo si recibe los conteos desde el primer evento de cada issue; con conteos recortados, la historia y los silencios de los issues más viejos pueden diferir. El estado de las ventanas de alertas no se reconstruye: tras un reinicio, la ventana en curso vuelve a contar desde cero.
- Las alertas de un lote reprocesado tras un `kill -9` pueden registrarse dos veces; la garantía de exactamente una vez cubre solo las filas de eventos.
- Las alertas y notificaciones se publican cuando el detector las produce, antes de que ClickHouse confirme las filas del lote que las disparó; tras un `kill -9`, ese lote se reprocesa y su alerta puede repetirse. Un error de escritura en `RASTRO_NOTIFY_PATH` se reintenta completo, así que una línea escrita a medias puede quedar seguida de la misma línea entera.
- La garantía de una fila por mensaje supone un solo proceso `rastro serve` por tópico: el reintento de un `INSERT` fallido se decide con `max(kafka_offset)` de la partición, y dos procesos que escriben la misma partición duplicarían filas.
- El detector del pipeline cuenta cada evento en la cubeta de la hora en que rastro procesa su lote (D21). Tras una caída de rastro, el atraso acumulado en Kafka cae en las cubetas en que se procesa y puede producir picos que no ocurrieron en la captura.
- `rastro_issues_created_total` cuenta los issues nuevos para cada proceso: tras un reinicio, el primer evento de un issue ya existente lo vuelve a contar y reescribe su fila (que `ReplacingMergeTree` colapsa en la primera).
- La app JVM solo existe en `v1`: GROUPING-VERSIONES cubre únicamente bugs de JavaScript, y ni la agrupación ni el retrazado de marcos Java se midieron entre dos versiones de una app ni con dos mapeos de R8. Hay un solo mapeo, de R8 9.5.34.
- Las series de picos y la tormenta de alertas son sintéticas (ruido de Poisson con semilla fija). SPIKES mide con 45 picos inyectados; ALERTS usa una sola tormenta de 160 issues que cae en una sola ventana de notificaciones, así que el comportamiento entre ventanas consecutivas no se midió.
- La captura HTTP asigna el UUID v4 a un evento sin `uuid` en cada solicitud: si un cliente reintenta tras un 503 (o tras perder la respuesta), un evento que Kafka sí había confirmado queda dos veces en el tópico con UUID distintos. Con `uuid` propio del cliente, las dos copias llevan el mismo UUID pero siguen siendo dos mensajes y dos filas.
- Un 503 de `/batch/` no dice qué eventos del cuerpo llegaron a Kafka: los confirmados antes de la falla quedan publicados.
- `rastro_symbol_cache_bytes` y los contadores de la caché se actualizan una vez por segundo, no en cada consulta.

- El corpus de carga (`build/perf/corpus.jsonl`) tiene dos `distinct_id`, uno para JavaScript y otro para Java, y la clave de partición es `distinct_id`: THROUGHPUT, THROUGHPUT-FRIO y RESILIENCE cargan dos de las doce particiones, una con casi toda la carga. No miden el reparto entre particiones de un tráfico con muchos usuarios.
- El criterio de resiliencia busca el `SIGKILL` de `rastro` en `docker events` después de la corrida. El daemon de Docker guarda en memoria solo una cantidad acotada de eventos recientes: si otros contenedores de la máquina generan muchos eventos durante la corrida, el `SIGKILL` sale del búfer antes de la consulta aunque haya ocurrido (`build/reports/resilience.json` registra el `kill` con su resultado).

Los resultados negativos de las mediciones se agregan aquí al publicarlas.
