# Cambios

Formato: una sección por versión; cambios y decisiones en términos del producto.

## Sin publicar

### Fundación

- Contrato del sistema (`vault/CONTRACT.md`): forma de entrada compatible con `$exception` de PostHog, decodificador propio de ECMA-426, mapeos de R8 con marcos en línea, huella con prioridad cliente → reglas → generada, detección de picos con la semántica documentada por PostHog, tope de notificaciones por ventana, escritura exactamente una vez a ClickHouse con offsets en la misma fila, entorno local en Docker declarado con OpenTofu.
- Umbrales fijados antes de medir: simbolización JS ≥ 0.90 y JVM ≥ 0.95; BCubed precisión ≥ 0.98 y recuerdo ≥ 0.95; picos detectados ≥ 95 % con falsos ≤ 5 % de los inyectados; ≥ 1 000 000 eventos/min con p99 ≤ 5 s; ≥ 100 000 eventos/min sin caché de símbolos; memoria total < 14 336 MiB.
- Fuentes y versiones fijadas (`vault/RESEARCH.md`): ECMA-426 (borrador del 30 nov 2026), tc39/source-map-tests `5bd68a1`, esbuild 0.28.2, terser 5.51.4, source-map 0.8.0, R8 9.5.34, Kafka 4.4.0, ClickHouse 26.8.58.3, Prometheus 3.16.0, Grafana 13.2.7, OpenTofu 1.13.11.
- Licencia MIT.

### Modelo de evento y CLI

- Workspace de Cargo con `rastro-core` y `rastro`, toolchain fijada y `Cargo.lock` versionado.
- Modelo tipado del evento `$exception` en `rastro-core` con validación de entrada: `oversized`, `invalid_json` e `invalid_schema`. Los campos no modelados se conservan para reemitir el evento sin pérdida; los marcos de plataformas no reconocidas se conservan tal como llegan.
- Decisión de diseño: un campo documentado en el contrato con un tipo JSON distinto del esperado (por ejemplo `lineno` como texto en un marco JavaScript) vuelve el evento `invalid_schema`, igual que una excepción sin `type`.
- CLI `rastro` con los seis subcomandos del contrato y sus banderas; todavía no implementados.
- Eventos de ejemplo válidos e inválidos en `fixtures/events/`.

### Decodificador de source maps

- Módulo `sourcemap` propio en `rastro-core` según ECMA-426: VLQ base64 de 32 bits (cero negativo incluido), gramática de `mappings` con segmentos de 1, 4 o 5 campos, `sources` con `sourceRoot`, `sourcesContent`, `names`, `ignoreList` y `x_google_ignoreList`, y mapas indexados con `sections` y `offset`.
- Dos niveles de error: los obligatorios del borrador dejan el mapa inutilizable; los opcionales se devuelven junto al mapa y quien llama decide.
- Búsqueda de la última posición generada menor o igual (todas las posiciones originales en esa posición), recorrido hacia atrás de mappings para el nombre de función y peso estimado en bytes para la caché.
- Utilidades de texto: líneas por terminadores de ECMAScript y columnas en unidades UTF-16.
- Decisión de diseño: un mapa indexado con campo `mappings` y un índice de `ignoreList` fuera del rango de `sources` se reportan como errores opcionales; el algoritmo del borrador no los menciona, pero tc39/source-map-tests los marca inválidos.
- Decisión de diseño: una sección que es a su vez un mapa indexado se reporta como error opcional y se omite, igual que una sección cuyo mapa no se puede decodificar.

### Conformidad ECMA-426 y descargas fijadas

- `scripts/fetch.py` (`make fetch`), idempotente: clona tc39/source-map-tests en `.cache/source-map-tests` en el commit fijado, descarga el jar de R8 9.5.34 a `.cache/tools/` verificando su sha256 (con reintentos) y corre `npm ci --ignore-scripts` en `fixtures/js/` cuando existe su `package-lock.json`. Un fallo de descarga, de checkout o de suma sale con código 1 y un mensaje en stderr.
- `rastro ecma426 --suite DIR --exclusions FILE --report FILE`: el runner vive en `rastro-core` (`conformance`); imprime la línea `ECMA426`, escribe el reporte de §9 y sale 0 solo si cada falla está excluida con motivo no vacío.
- `fixtures/ecma426/exclusions.json` vacío.
- Decisión de diseño: `originalSource` se compara como texto con la URL decodificada (prefijo de `sourceRoot` más la entrada de `sources`), sin resolver contra la ubicación del mapa, igual que el resto del decodificador.
- Decisión de diseño: en `checkMappingTransitive` cada posición original alimenta la búsqueda en el siguiente mapa de `intermediateMaps`; fuente, línea, columna y nombre esperados se comparan con lo que da el último mapa, y si un paso no tiene posición original el resultado es nulo. Un mapa intermedio con cualquier error hace fallar la prueba.
