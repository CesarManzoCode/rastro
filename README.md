# rastro

rastro es un pipeline de ingestión de excepciones escrito desde cero en Rust. Recibe excepciones con la forma del evento `$exception` de PostHog por HTTP y por Kafka, simboliza marcos de JavaScript minificado con source maps (ECMA-426) y marcos de JVM ofuscados con mapeos de R8, agrupa las excepciones en issues, detecta picos por issue con control de cardinalidad de alertas y escribe eventos, issues y alertas a ClickHouse local.

Cada afirmación del proyecto se mide contra verdad conocida en una sola máquina (Ryzen 5 5600G, 14 GiB de RAM útiles): apps de ejemplo minificadas y ofuscadas con herramientas reales cuya posición original se conoce, la suite de conformidad de ECMA-426, la biblioteca `source-map` de Mozilla y R8 retrace como referencias independientes, un corpus con grupos conocidos, series con picos inyectados y corridas de carga con Kafka y ClickHouse reiniciados a mitad de camino.

Qué hace el sistema y por qué está hecho así: [`vault/CONTRACT.md`](vault/CONTRACT.md). Fuentes y versiones fijadas: [`vault/RESEARCH.md`](vault/RESEARCH.md). Lo que el proyecto no demuestra: [`LIMITATIONS.md`](LIMITATIONS.md).

## Estado

| Fase | Contenido | Estado |
| --- | --- | --- |
| K0 | Fundación: contrato, investigación, decisiones cerradas | cerrada |
| K1 | Motor sin servicios: entrada, ECMA-426, simbolización JS y JVM, agrupación, picos y alertas | pendiente |
| K2 | Pipeline con Kafka, ClickHouse, HTTP, cola de muertos, métricas, Grafana, OpenTofu, rendimiento y resiliencia | pendiente |
| K3 | Publicación de resultados medidos | pendiente |

## Resultados

Todavía no hay mediciones. Esta tabla se regenera desde `reports/` con `python3 scripts/readme.py`.

<!-- rastro:results:start -->
<!-- rastro:results:end -->

## Requisitos de la vacante

Requisitos de la vacante «Backend Engineer - Error Tracking» de PostHog y el criterio medido que cubre cada uno. Se completa al publicar resultados.

<!-- rastro:reqs:start -->
<!-- rastro:reqs:end -->

## Licencia

MIT. Ver [`LICENSE`](LICENSE).
