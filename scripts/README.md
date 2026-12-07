# Scripts

## Fase final: `final-phase.sh`

Lanza los trabajos largos de la fase final en el orden del plan de `docs/seguimiento-codigo.md` de `teseladb-specs` (orden del propietario del 01-11-2026)
con los parámetros de las tareas planificadas para esa fase. Cada trabajo es una fase con su registro y sus resultados en
un directorio de ejecución con fecha. Si se corta o una fase falla, la siguiente llamada sigue en el mismo directorio y
repite solo las fases que no han pasado.

```sh
scripts/final-phase.sh --dry-run                 # lo que haría, en orden, con la duración estimada y el total
scripts/final-phase.sh                           # empieza o reanuda la ejecución
scripts/final-phase.sh --only fuzz,tlc           # solo esas fases
scripts/final-phase.sh --from perf-reference     # desde esa fase hasta el final
scripts/final-phase.sh --new                     # una ejecución nueva aunque la última no haya terminado
scripts/final-phase.sh --stop-on-failure         # para en la primera fase que falla (por defecto sigue)
scripts/final-phase.sh --quick --only <fase>     # comprobación corta de una fase con parámetros mínimos
```

Sale con 0 si pasan todas las fases elegidas, 1 si falla alguna y 2 si la llamada está mal.

En una máquina que no es Linux, `final-phase-linux.sh` lanza lo mismo dentro de la imagen de pruebas de Linux, con las
mismas opciones. Las medidas `perf-*` solo corren así, porque fijan los núcleos con `taskset` y el nodo es solo de
Linux. Compila en el volumen de `TESELADB_LINUX_VOLUME`, que hay que nombrar, y deja los informes en
`target/final-phase-linux/` de esta copia:

```sh
TESELADB_LINUX_VOLUME=teseladb-linux-target-558572327 scripts/final-phase-linux.sh --only build
TESELADB_LINUX_VOLUME=teseladb-linux-target-558572327 scripts/final-phase-linux.sh --new --only perf-reference
```

Las medidas se lanzan en una llamada aparte de la compilación. La primera repetición que sigue a una compilación de la
misma llamada empieza con la carga de la máquina en el límite del reposo: el 4-12-2026 su p50 de escritura salió un
6,1 % por encima del de las otras nueve repeticiones de ese día, que quedaron entre sí dentro del 3,3 %.

### Fases, por paso del plan

| Paso | Fases | Qué lanza |
|------|-------|-----------|
| 0 | `build` | compila en release el simulador, el banco y el servidor |
| 1 | `fuzz` | 24 h por objetivo (`TESELADB_FUZZ_SECS=86400`), en paralelo, un objetivo por núcleo: los federados, la configuración y OCSP de 013, `forward_fuzz`, 016 T009, los cuatro de 019 T034 y los treinta y uno de 025 T211: los once primeros, los once del código posterior (reescrituras de la introspección, variables de la sesión, marcadores `?`, negociación del arranque y `ParameterStatus`, intentos fallidos, ALPN del TLS directo, credenciales y testigos de Flight SQL, registros y claves del archivo con `droppedAt`, catálogo y entrada de la restauración, rutas de copia y restauración, y la clave de recuentos) y los nueve de los decodificadores del 1-12-2026, que además acotan la memoria de cada entrada (especificación de etapas v2, marcas de trozo del intercambio `hashNullAware`, contadores v2 de `SqlEnd`, filtros dinámicos, objetos sellados de varios trozos de 1 MiB, registro `teseladb.nans` del pie de los ficheros archivados, respuestas del almacén en conexiones reutilizadas, bloques `/64` de IPv6 del límite de intentos y formatos de resultado de `Bind`) (`scripts/fuzz-sql-24h.sh --list`). Con `FINAL_FUZZ_ALL=1` también los que ya pasaron sus 24 h (006, 007 y los primeros de 013) |
| 2 | `mutants` | `scripts/sim-mutants.sh` completo |
| 3 | `sim-<carga>-<plan>`, `tlc` | 1 000 semillas de cada carga con los planes `none`, `light`, `default` y `heavy`; 5 000 con `default` en `search`, `vector` (011 T042) y `special-collections` (015 T018); después `scripts/tlc.sh --all` con su test |
| 4 | `coverage-<crate>`, `coverage-clean`, `ci` | `scripts/coverage.sh` crate a crate con el umbral del 95 %, borrando los perfiles tras cada uno; después `scripts/ci.sh` sin las pasadas largas que ya han corrido (`TESELADB_CI_LONG=0`) |
| 6 | `perf-*` | escenarios de `teseladb-bench` de las tareas abiertas (002 T034, 004 T037, 007 T026, 008 T014 y T025, 009 T014, 010 T027, 011 T032, 012 T015, 015 T015, 017 T011, 019 T033). La batería con los drivers, el caos, `insert-spread.sh`, `add-node.sh` y `ycsb-compare.sh` corren en `teseladb-compat` (D-170). El escenario `reshard` de 018 T006 entra solo cuando el banco lo tenga |
| 6 | `integrity-*` | cortes simulados del log (20 000 semillas), del LSM (100 000), 500 `SIGKILL` reales del log y del LSM, y 1 000 semillas de todas las cargas con `heavy` al 200 % de fallos |

### Medidas de rendimiento

Cada medida de `perf-*` espera a que la máquina esté en reposo (carga por CPU de 0,25 o menos, hasta 30 min; si no,
la fase falla), fija los núcleos con `taskset` dejando libres los dos primeros, descarta 30 s de calentamiento y repite
la medida: cinco veces, o dos en los escenarios que cargan decenas de GB. Cada repetición deja su JSON y `spread.txt`
da por métrica la media, el mínimo, el máximo y la dispersión. Antes de cargar datos comprueba el espacio libre en
`FINAL_DATA_DIR`. macOS no tiene `taskset`: ahí las medidas fallan salvo con `FINAL_PERF_UNPINNED=1`, que lo anota en
el registro (no valen como medidas finales).

### Resultados

En `target/final-phase/<AAAA-MM-DD_HHMMSS>/` (o en `FINAL_REPORTS`): `<fase>.log` con la salida, `<fase>/` con lo que
la fase guarda (informes de la batería, de los drivers y de cobertura, JSON del banco, un `.log` y un `.ok` por objetivo
de fuzzing), `state.tsv` con cada intento, `summary.txt` con el último estado de cada fase, `runs.txt` con el commit de
cada arranque y `finished` cuando han pasado todas.

### Parámetros

`FINAL_FUZZ_SECS`, `FINAL_FUZZ_PARALLEL`, `FINAL_FUZZ_ALL`, `FINAL_JOBS`, `FINAL_SIM_SEEDS`, `FINAL_SIM_TASK_SEEDS`,
`FINAL_MUTANTS_ONLY`, `FINAL_MUTANT_SEEDS`,
`FINAL_PERF_REPEATS`, `FINAL_PERF_REPEATS_LONG`, `FINAL_PERF_DURATION`, `FINAL_PERF_WARMUP`, `FINAL_PERF_CPUS`,
`FINAL_PERF_UNPINNED`, `FINAL_IDLE_MAX`, `FINAL_IDLE_WAIT`, `FINAL_DATA_DIR`, `FINAL_REPORTS`. `--quick` los baja a
una comprobación corta (5 s de fuzzing, 2 semillas, 300 registros y 2 s de banco).

Nada de lo que lanza sube cambios, crea etiquetas, abre PR ni despliega: las imágenes de Docker son locales y los nodos
escuchan en la máquina. `scripts/tests/final_phase_test.sh` lo comprueba junto con el orden, los parámetros y la
reanudación.

### Cierres del SQL nativo: `sql-phase-close.sh`

```
scripts/sql-phase-close.sh phase2              # T092: cada cláusula del cierre de la fase 2, aprobada o no
scripts/sql-phase-close.sh final               # T211 a T214, T216 y T217
scripts/sql-phase-close.sh development         # los cinco cierres de fase y los seis finales
scripts/sql-phase-close.sh campaign            # los criterios de cierre de la campaña de rendimiento
scripts/sql-phase-close.sh all                 # el desarrollo y la campaña
scripts/sql-phase-close.sh T131 --left-out wide   # una pieza de FR-058 que empeora y se queda fuera
```

Los cierres de `tasks.md` comprueban solo el desarrollo: mismas filas que el original, planes, semillas,
sqllogictest, cobertura, Miri, la batería de los drivers, alcance, origen y trazabilidad. Las cláusulas de medida
(la referencia, el tiempo frente a ella, la carga frente a su control, la escala, el volumen, los barridos de R12, el
ciclo de compilar y probar y las series de la campaña citadas en `research.md`) son los criterios de cierre de la
campaña (`teseladb-specs/docs/campanas/025-campana-rendimiento.md`): cada una sale con la tarea de la campaña cuya
medida lee (T005, T042, T087, T088, T089, T118, T119, T121, T123, T127, T129, T131, T163 o T215) y dice de qué cierre
viene.

Lee los resultados que dejaron los trabajos largos y no lanza ninguno: las series de los corredores de
`teseladb-compat` publicadas en `teseladb-runs` (`sql/reference`, `sql/series`, `sql/load`), las medidas de
`out/sql/measures`, el informe de sqllogictest, los diferenciales de filas, planes y analizador, la última ejecución de
`final-phase.sh` (simulador, fuzzing, cobertura, `ci.log`, `mutants.log`) y lo que se guarda a mano en
`target/sql-close/` (`*.log` de las puertas, de Miri y de la trazabilidad, `cycle.txt` con la salida de `time -p` del
ciclo, `battery-before.txt` y `battery-after.txt`). Imprime una fila por cláusula, `pass` o `FAIL`, y la que falla
nombra la evidencia que falta y cómo obtenerla. Cada origen se cambia con su opción (`scripts/sql_phase_close.py`
las lista). Sale con 0 si pasa todo, 1 si falla alguna cláusula y 2 con una invocación errónea.

## Imagen local del nodo: `release/local-image.sh`

Construye desde esta copia una imagen del nodo para las pruebas de extremo a extremo de la plataforma, que necesitan
un nodo con SQL antes de que una release lo tenga (025 T205 y T209). Sigue el camino de la release sin sus pasos de
publicación: el binario lo compila y lo comprueba `scripts/test-linux.sh --needed` (perfil de release, glibc, en la
imagen de pruebas de Linux y en el volumen caliente), y la imagen es `docker/release.Dockerfile` sobre la base de esa
misma imagen de pruebas, para que el binario corra con la glibc con la que se enlazó. No sube nada: la imagen se queda
en el Docker de la máquina.

```sh
TESELADB_LINUX_VOLUME=teseladb-linux-target-558572327 scripts/release/local-image.sh   # teseladb/teseladb:sql-local
TESELADB_LINUX_VOLUME=… scripts/release/local-image.sh teseladb/teseladb:otra           # con otra etiqueta
```

Sin `TESELADB_LINUX_VOLUME` no compila, para no repetir la compilación en un volumen frío. El binario dice la versión
de `TESELADB_RELEASE_VERSION`, por omisión `0.3.0-dev.0`, la primera con SQL para la plataforma (025 FR-096).
`TESELADB_LINUX_TARGET_DIR` y `TESELADB_LINUX_IMAGE` llegan a `test-linux.sh` como siempre y `LOCAL_IMAGE_BASE` cambia
la base. Se para antes de compilar si quedan menos de 40 GiB libres en el disco (`LOCAL_IMAGE_MIN_FREE_GIB`) o si el
disco de Docker está al 75 % o más (`LOCAL_IMAGE_MAX_DOCKER_USE`), y vuelve a mirar ese disco después de compilar.
Al final comprueba que la imagen dice la versión pedida. `scripts/tests/local_image_test.sh` lo prueba con dobles de
`docker` y de `test-linux.sh`.

## Actualización desde la 0.2.2: `upgrade-check.sh`

Actualiza nodo a nodo, en Docker, un clúster de tres nodos de la 0.2.2 publicada al binario de esta copia (025 FR-056)
con `tools/teseladb-upgrade`: carga MQL de fondo durante toda la prueba; tras cada paso, en reposo, cada nodo mide su
bucle cerrado (inserción, lectura por `_id`, recuento y `$group`) sin un fallo y sin bajar de `--min-ratio` de la
línea base, comparada puesto a puesto (el nodo más rápido con el más rápido de la línea base, y así), porque el nodo
que lidera los rangos hace el doble de vueltas que uno que reenvía y los líderes cambian con cada reinicio; un paso por
debajo se mide hasta tres veces, con una pausa, por si un nodo recién arrancado aún se pone al día. Ningún nodo registra que un rango o Group 0 se paró. A mitad, un nodo de la 0.2.2 caído se pone al día
con una instantánea de un líder nuevo, y un nodo ya actualizado vuelve a la 0.2.2 mientras otro sigue en ella. El
comando `sql` responde 115 hasta que todos corren el binario nuevo, y luego cuenta lo que escribió la 0.2.2. Al final,
con piezas de columnas fijadas en todos los nodos, bajar `featureCompatibilityVersion` responde 117 y, reiniciados
sin ellas, espera a que las compactaciones las quiten.

```sh
docker pull teseladb/teseladb@sha256:59e6b38870d24deea73158c118533de28255373a07bc0535711eaef71c568e4e
TESELADB_LINUX_VOLUME=teseladb-linux-target-558572327 \
  scripts/upgrade-check.sh                       # construye teseladb/teseladb:upgrade-local y corre la prueba
UPGRADE_NEW_IMAGE=teseladb/teseladb:upgrade-local scripts/upgrade-check.sh --keep
```

Si la imagen nueva no se construye, porque `release/local-image.sh` se niega (el disco de Docker pasa de su límite) o
porque la compilación falla, la prueba termina con estado 1 y un mensaje propio debajo del motivo, sin tomar por buena
una imagen de la misma etiqueta que dejó una construcción anterior. `scripts/tests/upgrade_check_test.sh` lo prueba con
dobles de `docker` y `test-linux.sh`.

No descarga nada: la imagen de la 0.2.2 va fijada por su resumen en el script (`UPGRADE_OLD_IMAGE` la cambia, también
por resumen) y tiene que estar ya en el Docker local. Usa la red
`teseladb-upgrade` (172.30.23.0/24), los volúmenes `teseladb-upgrade-data-1..3` y los puertos 27331 a 27333 de
127.0.0.1, y los quita al terminar salvo con `--keep`.
