# Cambios

Formato: una sección por versión; cambios y decisiones en términos del producto.

## Sin publicar

### Fundación

- Contrato del sistema (`vault/CONTRACT.md`): forma de entrada compatible con `$exception` de PostHog, decodificador propio de ECMA-426, mapeos de R8 con marcos en línea, huella con prioridad cliente → reglas → generada, detección de picos con la semántica documentada por PostHog, tope de notificaciones por ventana, escritura exactamente una vez a ClickHouse con offsets en la misma fila, entorno local en Docker declarado con OpenTofu.
- Umbrales fijados antes de medir: simbolización JS ≥ 0.90 y JVM ≥ 0.95; BCubed precisión ≥ 0.98 y recuerdo ≥ 0.95; picos detectados ≥ 95 % con falsos ≤ 5 % de los inyectados; ≥ 1 000 000 eventos/min con p99 ≤ 5 s; ≥ 100 000 eventos/min sin caché de símbolos; memoria total < 14 336 MiB.
- Fuentes y versiones fijadas (`vault/RESEARCH.md`): ECMA-426 (borrador del 30 nov 2026), tc39/source-map-tests `5bd68a1`, esbuild 0.28.2, terser 5.51.4, source-map 0.8.0, R8 9.5.34, Kafka 4.4.0, ClickHouse 26.8.58.3, Prometheus 3.16.0, Grafana 13.2.7, OpenTofu 1.13.11.
- Licencia MIT.
