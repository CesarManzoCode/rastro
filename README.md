# rastro

rastro es un pipeline de ingestión de excepciones escrito desde cero en Rust. Recibe excepciones con la forma del evento `$exception` de PostHog por HTTP y por Kafka, simboliza marcos de JavaScript minificado con source maps (ECMA-426) y marcos de JVM ofuscados con mapeos de R8, agrupa las excepciones en issues, detecta picos por issue con control de cardinalidad de alertas y escribe eventos, issues y alertas a ClickHouse local.

Cada afirmación del proyecto se mide contra verdad conocida en una sola máquina (Ryzen 5 5600G, 14 GiB de RAM útiles): apps de ejemplo minificadas y ofuscadas con herramientas reales cuya posición original se conoce, la suite de conformidad de ECMA-426, la biblioteca `source-map` de Mozilla y R8 retrace como referencias independientes, un corpus con grupos conocidos, series con picos inyectados y corridas de carga con Kafka y ClickHouse reiniciados a mitad de camino.

Qué hace el sistema y por qué está hecho así: [`vault/CONTRACT.md`](vault/CONTRACT.md). Fuentes y versiones fijadas: [`vault/RESEARCH.md`](vault/RESEARCH.md). Lo que el proyecto no demuestra: [`LIMITATIONS.md`](LIMITATIONS.md).

## Estado

| Fase | Contenido | Estado |
| --- | --- | --- |
| K0 | Fundación: contrato, investigación, decisiones cerradas | cerrada |
| K1 | Motor sin servicios: entrada, ECMA-426, simbolización JS y JVM, agrupación, picos y alertas | Cerrada |
| K2 | Pipeline con Kafka, ClickHouse, HTTP, cola de muertos, métricas, Grafana, OpenTofu, rendimiento y resiliencia | pendiente |
| K3 | Publicación de resultados medidos | pendiente |

## Resultados

Medidos en K1 (motor sin servicios, offline), con reportes en `build/reports/`. El rendimiento y la resiliencia se miden en K2. La tabla de abajo se regenera desde `reports/` con `python3 scripts/readme.py`.

| Medición | Resultado |
| --- | --- |
| ECMA-426 (tc39/source-map-tests) | 101 de 101 pruebas, 0 exclusiones |
| SYMB-JS (shop y notes, v1 y v2, esbuild y terser) | 2340 de 2340 marcos, exactitud 1.0000 |
| REF-JS (contra source-map de Mozilla) | 2450 posiciones iguales, 0 distintas, sin_explicar = 0 |
| SYMB-JVM (ledger con R8) | 348 de 348 marcos, exactitud 1.0000 |
| REF-JVM (contra R8 retrace) | 348 marcos iguales, 0 distintos, sin_explicar = 0 |
| GROUPING (852 eventos, 57 grupos) | 57 issues; BCubed precisión 1.0000, recuerdo 1.0000 |
| GROUPING-VERSIONES | 32 de 32 bugs en un solo issue |
| GROUPING-SEPARACION | 7 pares, 0 fusionados |
| PRIORIDAD | 7 de 7 casos correctos |
| SPIKES | 45 inyectados, 45 detectados, 0 falsos |
| SPIKES-CASOS | 10 de 10 correctos |
| ALERTS (tormenta de 160 issues) | 160 disparadas = 9 emitidas + 151 suprimidas; máximo 10 notificaciones por ventana |

<!-- rastro:results:start -->
<!-- rastro:results:end -->

## Requisitos de la vacante

Requisitos de la vacante «Backend Engineer - Error Tracking» de PostHog y el criterio medido que cubre cada uno. Se completa al publicar resultados.

<!-- rastro:reqs:start -->
<!-- rastro:reqs:end -->

## Licencia

MIT. Ver [`LICENSE`](LICENSE).
