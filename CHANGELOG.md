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

### Almacén de símbolos, caché y simbolización de marcos JavaScript

- Almacén de símbolos en `rastro-core` (`symbolication::store`): `js/<id>.map` con `js/<id>.min.js`, con `<id>` igual al `chunk_id` o a los 32 primeros hex del sha256 del `filename` sin query ni fragmento; la ruta `jvm/<map_id>.txt` existe pero su carga llega con el resolvedor de R8.
- Caché `moka` sincrónica pesada con `approx_bytes()` del conjunto ya parseado (mapa más archivo minificado), capacidad en bytes configurable (`RASTRO_SYMBOL_CACHE_BYTES` en `rastro symbolicate`, 1 GiB por defecto; `0` la desactiva), caché negativa de ausentes con TTL de 60 s y contadores de aciertos, fallos, bytes y entradas para las métricas.
- Resolución de marcos JS según §4.2: posición original en base 1, nombre de función por recorrido hacia atrás sobre el texto minificado en unidades UTF-16, `context_line` desde `sourcesContent` e `in_app` falso para `node_modules/` o `ignoreList`. Salida en la forma de §4.4.
- Marcos `custom` y de otras plataformas salen con `resolved: false` y `resolve_failure: "unsupported_platform"` (los Java también, hasta el resolvedor de R8).
- `rastro symbolicate --symbols DIR`: JSONL de stdin a stdout en streaming; los eventos inválidos o con un símbolo corrupto salen como el evento original (o `{"raw": ...}` si no es un objeto JSON) con `dead_reason`.
- Decisión de diseño: un marco sin resolver conserva en `source`, `line` y `column` el `filename`, `lineno` y `colno` crudos, para que la agrupación pueda usar el marco crudo más interno (§5, paso 3) después de simbolizar.
- Decisión de diseño: dos motivos de fallo más allá de los del contrato: `missing_position` (falta `lineno` o `colno`, o vale 0) y `no_mapping` (la posición no tiene posición original en el mapa).
- Decisión de diseño: al comparar el nombre minificado se quitan los prefijos `async ` y `new `, el sufijo ` [as alias]` y el receptor hasta el último punto (`Object.r` y `Clase.r` dan `r`); la coincidencia exige que el texto minificado no siga con un carácter de identificador (`return` no coincide con `r`). Si el nombre no es un identificador (`<anonymous>`) no se recorre el mapa.
- Decisión de diseño: si falta `js/<id>.min.js` pero el mapa existe, el marco se resuelve y el nombre sale del mapping en la posición del marco. Un error de lectura distinto de «no existe» cuenta como símbolo corrupto: el evento muere y puede reprocesarse.
- Decisión de diseño: un `chunk_id` que no es un nombre de archivo seguro (solo letras y dígitos ASCII, `.`, `_` y `-`, sin `.` inicial, hasta 128 caracteres) se trata como símbolo ausente, para que un marco no pueda leer fuera del almacén.
- Decisión de diseño: dentro de un evento cada conjunto de símbolos se consulta una sola vez, también con la caché desactivada; `0` desactiva además la caché negativa.
- `rastro-core` agrega `moka` (sync) y `sha2`, ambos permitidos por el contrato.

### Apps JavaScript de ejemplo y verdad de simbolización

- Apps de ejemplo `shop` y `notes` en `fixtures/js/apps/<app>/{v1,v2}/src/` (CommonJS, varios módulos, clases, closures y funciones flecha), con 16 casos cada una; cada `run(param)` llega a su sitio de lanzamiento por dos rutas de llamada según la paridad de `param`, y los mensajes llevan ids, números, correos o URL que cambian con `param`. Seis pares de bugs distintos lanzan el mismo tipo con el mismo mensaje desde sitios distintos (tres por app, exportados como `twins`), y `shop.promotions.hot-discount` lanza en una línea que tiene `🔥` antes del punto de lanzamiento.
- `v2` conserva los mismos `id` y `bug` y las líneas de lanzamiento idénticas carácter por carácter, con todas desplazadas, y agrega módulos, métodos y llamadas (`audit.js` en `shop`, `events.js` en `notes`) para que cambien los nombres minificados.
- `fixtures/js/package.json` con esbuild 0.28.2, terser 5.51.4 y source-map 0.8.0 exactos, y su `package-lock.json`.
- `verify/js/capture.mjs`: corre un caso desde las fuentes o desde un bundle y escribe tipo, mensaje y la pila de V8 (`Error.prepareStackTrace` y CallSite) del marco más interno al más externo; restaura `prepareStackTrace` y `stackTraceLimit`. Con `--list` devuelve los casos y los `twins` de la app.
- `verify/lib/js_build.py`: construye cada app y versión con esbuild y con esbuild + terser (mapa de entrada compuesto), llena `build/symbols/js/` con `<app>-<version>-<minificador>`, corre cada caso con `param` de 1 a 6 desde las fuentes y desde cada bundle, y escribe `build/js/events.jsonl`, `build/js/truth.json` y `build/js/cases.json`. Sin Node o sin `fixtures/js/node_modules` lanza `MissingTool` para que los scripts salgan 77.
- Decisión de diseño: el bundle sin minificar que recibe terser usa las mismas banderas de esbuild que el minificado salvo `--minify` (`--platform=node --format=cjs --charset=utf8`), porque sin ellas el bundle no corre en Node como módulo CommonJS.
- Decisión de diseño: el `function` de los eventos es el nombre como V8 lo imprime en `error.stack` (`Catalog.find`, `new X`, `async f`), lo que enviaría un SDK que parsea la pila; en la verdad, `function` es `getFunctionName()` sin receptor y `display` guarda la forma de V8.
- Decisión de diseño: `build/js/cases.json` (casos y `twins` por app) se agrega a los artefactos de §9 para que el corpus de agrupación tome los pares de separación de las propias apps.

### Verificación de simbolización JavaScript

- `verify/symb_js.py`: usa `verify/lib/js_build.py`, simboliza `build/js/events.jsonl` y `build/js/edge/events.jsonl` con `target/release/rastro symbolicate`, alinea marcos desde el más interno contra `build/js/truth.json` (los que no alinean cuentan como fallas) y compara `source`, `line`, `column` y `function`. Imprime `SYMB-JS` y `SYMB-JS-BORDES` y escribe `build/reports/symb_js.json` con `frames`, `edges.indexed.frames` y `edges.utf16.frames` (con `map_file`) y `threshold`.
- Borde de mapa indexado: `build/js/edge/indexed/bundle.js` concatena los bundles reales `shop-v1-esbuild` y `notes-v2-terser`; su mapa indexado embebe los dos mapas en `sections` con el `offset` de la línea donde empieza cada bundle, y se registra como `build/symbols/js/edge-indexed`. Se corre cada caso de ambas mitades con `param` 1 y la verdad es la de la misma app, versión y caso en `build/js/truth.json`.
- Borde UTF-16: los marcos (del corpus o del borde indexado) cuya línea minificada tiene un carácter fuera del BMP antes de `colno`.
- `verify/ref_js.py` y `verify/js/mozilla_ref.mjs`: cada posición minificada de SYMB-JS y de los bordes se consulta con `SourceMapConsumer` de source-map 0.8.0 (línea base 1, columna base 0, respuesta convertida a base 1); imprime `REF-JS` y escribe `build/reports/ref_js.json` con `positions`. Una diferencia está explicada si rastro coincide con la verdad.
- Decisión de diseño: para que un solo archivo ejecute los casos de las dos mitades, cada bundle va dentro de una función que hace de módulo CommonJS, con líneas de unión propias antes, entre y después de los bundles (cada bundle empieza en columna 0 de su línea); la última línea exporta los casos de ambas mitades con ids `a/<caso>` y `b/<caso>`, usando las mismas funciones `run` para no agregar marcos.
- Decisión de diseño: un marco de la verdad sin marco minificado alineado entra en `frames` con `frame`, `minified` y `rastro` nulos, porque §9 lo cuenta como falla y no tiene posición en la salida de rastro; REF-JS solo compara marcos con posición minificada.

### Mapeos de R8 y retrazado de marcos JVM

- Módulo `r8` propio en `rastro-core`: parser del formato de §4.3 con cabeceras (`compiler`, `compiler_version`, `pg_map_id`, `pg_map_hash`), clases, campos y métodos con o sin rango minificado, con línea original única o con rango original, métodos calificados de otra clase y pilas de inlining (líneas consecutivas con el mismo rango y el mismo nombre ofuscado, la primera la más interna).
- Metadatos JSON en comentarios: versión de mapeo, `sourceFile`, `synthesized`, `rewriteFrame` (`throws(...)` y `removeInnerFrames(n)`), `outline`, `outlineCallsite` (con `outline` de 2.2) y `residualsignature`. Cada metadato se aplica a la línea de clase o miembro de arriba y solo si la versión en vigor lo conoce; sin entrada de versión rige la versión 0, que solo conoce `sourceFile`. Una versión mayor a 2.2 (o ilegible) se acepta con un aviso y lo desconocido se ignora como comentario.
- Retrazado de un marco Java: con el `map_id` (o el hex de `r8-map-id-<hex>` en `filename`) se busca `jvm/<map_id>.txt` en el almacén y la caché de símbolos (peso `approx_bytes()` del mapeo parseado); la pila de inlining sale en orden externo→interno con el mismo `raw_index`, `module` = clase original, `source` = archivo y `column` nulo.
- `rastro symbolicate` resuelve marcos Java; un mapeo que no se puede parsear vuelve el evento muerto con `corrupt_symbol_set` y los avisos del mapeo van a stderr cada vez que se lee del disco.
- Decisión de diseño: motivos de fallo de marcos Java: `missing_symbol_set` (sin `map_id` ni `r8-map-id-`, o sin mapeo en el almacén), `no_mapping` (sin `module` o `function`, o clase ausente del mapeo; el marco conserva sus campos crudos) y `ambiguous` (§4.3, con `resolved: true`).
- Decisión de diseño: si la clase está en el mapeo pero el método no, el marco se resuelve con la clase original, el mismo nombre de método y la línea cruda.
- Decisión de diseño: si ningún rango contiene la línea se usan los métodos sin rango (la línea minificada es la original salvo que el método declare línea original); si tampoco hay, todos los métodos con ese nombre ofuscado, solo el marco externo de cada pila y sin línea. Las alternativas que imprimen el mismo marco (clase, nombre y línea), como sobrecargas, no cuentan como ambiguas.
- Decisión de diseño: un marco sintetizado (método marcado, o clase marcada si el método es de esa clase) se descarta si la misma expansión tiene marcos no sintetizados, como en el ejemplo de marcos en línea de retrace.md, o si no tiene línea original; solo se conserva, con `synthetic: true`, cuando es el único marco y tiene línea. Un marco crudo puede quedar sin marcos de salida.
- Decisión de diseño: `rewriteFrame` se aplica solo al marco más interno de cada excepción, con el tipo calificado de la excepción (`type`, o `module.type` si `type` no tiene paquete) comparado con el nombre del descriptor de `throws(...)`; `removeInnerFrames(n)` quita hasta `n` marcos internos de esa expansión y nunca más de los que hay. Una regla con una condición o acción desconocida se ignora entera.
- Decisión de diseño: el contrato nombra `outlineCallsite` pero no el marcador `com.android.tools.r8.outline`, sin el cual no se sabe qué marco es un outline; se lee también. Un marco outline se quita y su línea minificada se convierte, con las `positions` del `outlineCallsite` del marco externo siguiente, en la línea con la que ese marco se retraza.
- Decisión de diseño: el archivo fuente sale del `sourceFile` de la clase original (o de su clase externa); si no hay, del nombre simple de la clase externa con `.java`, o `.kt` si el `filename` crudo termina en `.kt`.
- Decisión de diseño: los metadatos se leen con un lector de JSON tolerante (comillas simples, claves sin comillas y comas finales), porque retrace.md escribe así sus ejemplos; un comentario que no se lee es un comentario. Una clase ofuscada repetida conserva la primera con un aviso. Son mapeo corrupto: bytes que no son UTF-8, una línea de clase o miembro mal formada, un miembro antes de toda clase y un archivo sin líneas de clase.

### App JVM de ejemplo y verificación de retrazado

- `fixtures/jvm/ledger/v1/src/dev/rastro/ledger/`: app Java de contabilidad (cuentas, transferencias, diario de doble entrada, auditoría, conversión de moneda, intereses, comisiones, importación CSV, presupuestos, pagos recurrentes y estados de cuenta) con 28 casos que llegan a 26 sitios de lanzamiento; hay métodos pequeños candidatos a inlining, lambdas, una referencia a método, clases anónimas, clases internas estáticas y no estáticas, recursión y sitios alcanzados por más de una ruta. `Driver.main <caso> <param>` escribe en stdout `{type, message, frames}` desde `Throwable.getStackTrace()` con JSON escrito a mano; `--list` da los casos con su `bug` y los pares `twins` (bugs distintos con el mismo tipo y mensaje).
- `fixtures/jvm/ledger/v1/rules.pro`: conserva solo `Driver.main` y `-keepattributes SourceFile,LineNumberTable`.
- `verify/lib/jvm_build.py`: compila con `javac --release 17 -g`, empaqueta `build/jvm/ledger/v1/app.jar`, ofusca con R8 9.5.34 en modo classfile (`--lib` es el `JAVA_HOME` del enlace resuelto de `javac`), copia el mapeo a `build/symbols/jvm/<pg_map_id>.txt`, corre cada caso con `param` de 1 a 3 en ambos jars y escribe `build/jvm/events.jsonl`, `build/jvm/truth.json` y `build/jvm/cases.json`. Sin `javac`, `java` o el jar de R8 lanza `MissingTool` (salida 77).
- `verify/symb_jvm.py`: simboliza con `rastro symbolicate`, alinea desde el más interno los marcos resueltos (cada marco en línea expandido cuenta) contra la verdad, compara `module`, `function`, `source` y `line`, imprime `SYMB-JVM` y escribe `build/reports/symb_jvm.json` con `frames` y `mapping_file`.
- `verify/ref_jvm.py`: escribe las pilas ofuscadas en formato estándar de Java en `build/jvm/ref/stacks.txt`, corre el retrace del mismo jar de R8, guarda su salida en `build/jvm/ref/retraced.txt`, alinea retrace, rastro y verdad desde el más interno, imprime `REF-JVM` y escribe `build/reports/ref_jvm.json` con `frames`.
- Prueba unitaria sin JDK junto a los scripts (`verify/test_jvm.py`): lectura de `pg_map_id`, clases ofuscadas del mapeo, marcos de evento con y sin `map_id`, alineación con expansión en línea, exactitud y su formato, parseo de la salida de retrace (con alternativas `<OR>`) y clasificación de REF-JVM.
- Decisión de diseño: los marcos de la app en la corrida ofuscada son los de clases que aparecen como nombre ofuscado en una línea de clase del mapeo; en la verdad, los de clases del paquete `dev.rastro.ledger`. Así se descartan los marcos del JDK (streams, `HashMap`, `Objects`) en ambas corridas.
- Decisión de diseño: los eventos alternan por índice entre marcos con `map_id` (y el `filename` observado) y marcos sin `map_id`; en estos, si el `filename` observado no empieza por `r8-map-id-`, se escribe `r8-map-id-<pg_map_id>` para que §3 derive el `map_id` del nombre de archivo.
- Decisión de diseño: en los registros de SYMB-JVM, `frame` es el índice en los marcos resueltos y `minified` trae el jar ofuscado que corrió, el `lineno` del marco crudo de origen (`raw_index`) y `colno` nulo, más `module` y `function` ofuscados.
- Decisión de diseño: en REF-JVM, si retrace imprime alternativas (`<OR>`) se toma la primera y el registro lleva `retrace_alternatives` con cuántas descartó; el reporte resume cuántos marcos las tuvieron. Las posiciones donde ni retrace ni rastro tienen marco no se comparan, y un marco ausente coincide con otro ausente al clasificar.
- Decisión de diseño: `app.jar` se arma con `zipfile` de Python en lugar de la herramienta `jar`, porque R8 y `java -cp` solo necesitan las clases.

### Normalización, huella, reglas de agrupación y asignación de issues

- Módulo `grouping` propio en `rastro-core` (§5, D04) con `regex`: normalización de mensajes (UUID, URL, correos, fechas ISO, cadenas entre comillas, hexadecimales `0x…` o de 8 o más dígitos y números), de rutas JS (sin origen de URL, query, fragmento, `webpack://`, `file://` ni segmentos `./`, y sin segmentos de hash `[.-][0-9a-f]{8,}` en el nombre de archivo), de líneas de contexto (espacios colapsados) y de marcos Java (sin `$$ExternalSynthetic…`, `$$Lambda…` ni segmentos `$<n>`; `lambda$foo$0` → `lambda$foo`).
- Huella generada `v1:<sha256 hex>` por cada excepción de la cadena, en orden: tipo, y luego el marco `in_app` resuelto más interno, o el marco más interno sin resolver, o el mensaje normalizado. Los componentes entran al hash etiquetados y terminados en NUL.
- Reglas desde JSON con los cinco filtros de §5 combinados con Y; un filtro desconocido o una expresión regular inválida hacen fallar la carga. Prioridad cliente → primera regla en orden → generada; `issue_id` UUID v5 en el espacio de §5.
- `rastro group --symbols DIR --rules FILE`: simboliza cada evento como `rastro symbolicate` y escribe por línea `{"uuid","issue_id","fingerprint","fingerprint_source"}`; un evento inválido o muerto escribe `{"uuid","dead_reason"}` con el `uuid` de la entrada (o `null`). Un archivo de reglas que no carga hace fallar el comando antes de leer eventos.
- Decisión de diseño: el orden de normalización de mensajes es UUID, URL, correo, fecha, cadena, hexadecimal y número: la URL va antes del correo para que `usuario@host` dentro de una URL quede en la URL, y los números van al final porque los demás valores contienen dígitos. Una comilla simple solo abre cadena después de un carácter que no es de palabra, para no tomar el apóstrofo de `can't`.
- Decisión de diseño: en rutas JS también se quita la `/` inicial, de modo que `https://host/assets/app.js`, `/assets/app.js` y `assets/app.js` normalizan igual; tras `webpack://` el espacio de nombres (`webpack://shop/./src/a.js` → `shop/src/a.js`) se conserva.
- Decisión de diseño: §5 no cubre una pila con todos los marcos resueltos y ninguno `in_app` (todos de bibliotecas); en ese caso cuenta el marco más interno con su `source` y su nombre minificado, como un marco sin resolver. Una pila que llega aún `raw` cuenta su marco más interno como sin resolver.
- Decisión de diseño: el filtro `exception_sources_contains` solo mira el `source` de marcos con `resolved: true`; `exception_level` y `exception_handled` no coinciden si el evento no trae la propiedad.

### Corpus de agrupación y verificación GROUPING

- `verify/lib/grouping_corpus.py` arma el corpus de agrupación con los eventos reales de `shop`, `notes` (ambas versiones y ambos minificadores, todos los casos y parámetros) y `ledger`, sin tocar sus pilas; grupo verdadero `<app>:<bug>`. Escribe `build/grouping/events.jsonl` sin etiquetas y `build/grouping/labels.json` como §9: `versions` por cada bug JS con sus eventos de `v1` y `v2`, `separation` con los pares `twins` declarados por cada app (mismo tipo y mensaje, bugs distintos) y `priority` con siete casos.
- `fixtures/grouping/rules.json` con dos reglas: `fatal-level` (solo `exception_level`) y `cart-handled-warning` (los cinco filtros de §5 combinados).
- Casos de prioridad: huella del cliente que gana a una regla que coincide, regla que gana a la huella generada (JS y JVM), cliente sin regla, regla con filtros combinados, ninguna regla que coincida (todos los filtros menos `exception_handled`) y lista como huella del cliente.
- `verify/grouping.py` reutiliza las salidas de `js_build` y `jvm_build` si son más nuevas que sus fixtures y constructores (si no, las reconstruye), corre `rastro group`, calcula BCubed por elemento sobre `labels.groups`, versiones con un solo issue, pares fusionados y casos de prioridad correctos; imprime las cuatro líneas de §9 y escribe `build/reports/grouping.json`. Sale 77 si falta Node, sus dependencias fijadas, el JDK, el jar de R8 o el binario de rastro, aunque reutilice salidas.
- Decisión de diseño: los eventos de prioridad son copias de eventos reales con `uuid` propio y las propiedades de cada caso; quedan fuera de `labels.groups`, porque una huella del cliente o de regla no es el grupo del bug por diseño. Todas las reglas filtran por `$exception_level`, que solo traen esos eventos, para que no reagrupen el resto del corpus.
- Decisión de diseño: en BCubed un evento sin issue (ausente o muerto) cuenta como issue propio.

### Detector de picos y limitador de alertas

- Módulo `spikes` propio en `rastro-core` (§6, D05): cubetas alineadas a la época, cierre por evento de una cubeta posterior o por fin de entrada, línea base sobre las cubetas anteriores con ceros y exclusiones, respaldo con el promedio de los demás issues con historia, condición de pico y silencio por issue. Todos los parámetros salen del JSON de configuración, que exige cada clave de §6 y rechaza claves desconocidas; `fixtures/spikes/config.json` trae los valores de D05 y D06.
- Módulo `alerts` (§6, D06): una alerta por pico; por ventana alineada a la época, las primeras `max_notifications_per_window - 1` alertas salen como notificaciones individuales y las siguientes quedan `suppressed`; al cerrar la ventana sale una notificación resumen con sus issues.
- API para el pipeline: `Monitor::observe(issue_id, ts_ms)`, `advance_to(ts_ms)` y `finish()` devuelven picos, alertas y notificaciones en orden de tiempo; `Detector::restore` reconstruye el detector desde conteos por (issue, cubeta).
- `rastro spikes --config FILE`: lee JSONL `{"ts","issue_id"}` y escribe los objetos `spike`, `alert` y `notification` de §6; una línea inválida o un `ts` menor que el anterior hacen fallar el comando.
- Decisión de diseño: la línea base cubre las `baseline_buckets` cubetas anteriores por posición (una hora), no las últimas cubetas con datos; «historia» es cuántas de ellas quedan tras las exclusiones. El respaldo promedia la línea base de los issues que tienen al menos `min_history_buckets` de historia.
- Decisión de diseño: la hora de un pico y de su alerta es el fin nominal de su cubeta (`bucket_start + bucket_seconds`), y de ella sale su ventana; el silencio de un pico en `b` bloquea las cubetas que empiezan antes de `b + snooze_minutes`. Ambas definiciones no dependen de cuándo llega el evento que cierra la cubeta.
- Decisión de diseño: una de las `max_notifications_per_window` notificaciones queda siempre reservada para el resumen, porque no se sabe de antemano si la ventana tendrá más alertas; así la décima alerta de la ventana ya es `suppressed`. Un issue repetido en la misma ventana aparece una vez en el resumen.
- Decisión de diseño: en la biblioteca, un evento más viejo que la última cubeta alcanzada se cuenta en esa cubeta (en el pipeline las cubetas usan la hora de recepción, D21); `rastro spikes` en cambio rechaza la entrada desordenada.

### Serie con picos inyectados, casos de picos y tormenta de alertas

- `fixtures/spikes/cases.json` con diez casos (`new_issue`, `ramp`, `below_min`, `no_data` y `snooze`), nueve en forma `counts` (`start` en unix s y `counts: {issue_id: [eventos por cubeta]}`) y uno en forma `events`; cada caso trae en `why` el cálculo de la línea base que justifica su `expect`.
- `verify/spikes.py` genera con semilla fija una serie de 16 horas con 60 issues de fondo con ruido de Poisson y 45 picos inyectados (27 de una cubeta con multiplicadores variados, 10 rampas de cuatro cubetas y 8 en issues nuevos); escribe `build/spikes/series.jsonl`, `build/spikes/injected.json` y `build/spikes/cases/<nombre>.jsonl`, corre `rastro spikes`, imprime `SPIKES` y `SPIKES-CASOS` y escribe `build/reports/spikes.json`.
- `verify/alerts.py` genera con semilla fija una tormenta de 160 issues con una hora de historia que entran en pico en la misma cubeta; escribe `build/alerts/storm.jsonl`, corre `rastro spikes`, imprime `ALERTS` y escribe `build/reports/alerts.json`.
- Decisión de diseño: en `counts`, los eventos de una cubeta se reparten de forma pareja dentro de ella y la entrada se ordena por `ts` y luego `issue_id`, para que la expansión sea determinista.
- Decisión de diseño: cada issue de fondo recibe a lo sumo una inyección, para que el silencio de un pico no oculte otro inyectado; `injected.json` lleva solo los campos de §9 y el reporte agrega tipo, multiplicador y conteos.
- Decisión de diseño: en ALERTS, `disparadas` cuenta los picos (cada uno debe disparar una alerta), así que E + S = T comprueba también que ningún pico quede sin alerta.
