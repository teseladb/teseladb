# Resultados de TLC

Generado por `scripts/tlc.sh --all` el 04-11-2026 con TLA+ tools 1.7.4 (docker, todos los workers).
Cada modelo explica en su cabecera qué comprueba; `scripts/ci.sh` vuelve a generar esta tabla en la puerta 7.
Las filas de `ArchiveRelease`, `RangeMerge` y `RangeSplit` son del 30-11-2026 (025 T146), con `scripts/tlc.sh`
de cada modelo en Java del host. Las dos filas de `SingleServerChange` son del 30-11-2026 (025 T192, learners
permanentes), también en Java del host. La fila de `EmbedPins` es del 04-12-2026 (026 T081), en Java del host; con
cada una de sus tres comprobaciones apagada, TLC encuentra la violación de su invariante. Las tres filas de
`EmbedDerived` son del 05-12-2026 (026 T167), en Java del host; con cada una de sus cuatro reglas apagada, TLC encuentra
la violación de su invariante.

| Modelo | Configuración | Estados generados | Estados distintos | Profundidad | Tiempo |
|--------|---------------|-------------------|-------------------|-------------|--------|
| `ApiKeyRevoke` | `ApiKeyRevoke.cfg` | 5.050.685 | 1.098.568 | 23 | 45 s |
| `ArchiveRelease` | `ArchiveRelease.cfg` | 74.074.723 | 33.875.344 | 15 | 278 s |
| `AuthzFence` | `AuthzFence.cfg` | 273.009.289 | 48.955.400 | 26 | 301 s |
| `AuthzFence` | `AuthzFence.liveness.cfg` | 59.020.633 | 11.502.600 | 24 | 1203 s |
| `ClosedTimestamp` | `ClosedTimestamp.cfg` | 158.317.457 | 17.315.656 | 25 | 254 s |
| `ClosedTimestamp` | `ClosedTimestamp.streams.cfg` | 503.370.352 | 51.869.224 | 32 | 535 s |
| `CoreRelocate` | `CoreRelocate.cfg` | 154.193 | 44.316 | 31 | 2 s |
| `HlcLatches` | `HlcLatches.cfg` | 235.682 | 57.254 | 19 | 1 s |
| `HlcKeyLatches` | `HlcKeyLatches.cfg` | 1.489.599.916 | 339.641.683 | 21 | 15 min 49 s |
| `PipelinedWrites` | `PipelinedWrites.cfg` | 2.353 | 846 | 20 | 1 s |
| `EmbedPins` | `EmbedPins.cfg` | 23.853 | 3.415 | 17 | 0 s |
| `EmbedDerived` | `EmbedDerived.cfg` | 41.633.712 | 8.300.578 | 39 | 101 s |
| `EmbedDerived` | `EmbedDerived.liveness.cfg` | 39.505.656 | 8.300.578 | 39 | 528 s |
| `EmbedDerived` | `EmbedDerived.moves.cfg` | 74.547.750 | 14.911.372 | 39 | 199 s |
| `CatalogPins` | `CatalogPins.cfg` | 517.500 | 125.226 | 28 | 3 s |
| `HlcLease` | `HlcLease.cfg` | 108.434.594 | 50.519.312 | 15 | 317 s |
| `HlcLease` | `HlcLease.back.cfg` | 251.039.409 | 118.703.407 | 15 | 579 s |
| `HlcUncertainty` | `HlcUncertainty.cfg` | 70.912.878 | 39.096.622 | 19 | 327 s |
| `LeaseRead` | `LeaseRead.cfg` | 36.004.679 | 5.505.851 | 24 | 57 s |
| `Meta2Handoff` | `Meta2Handoff.cfg` | 122.689 | 27.216 | 17 | 2 s |
| `NodeJoin` | `NodeJoin.cfg` | 11.813 | 2.191 | 13 | 1 s |
| `OnlineIndexBuild` | `OnlineIndexBuild.cfg` | 669.176 | 239.462 | 20 | 4 s |
| `PrimaryReassign` | `PrimaryReassign.cfg` | 6.453.558 | 1.399.536 | 27 | 55 s |
| `RangeMerge` | `RangeMerge.cfg` | 16.157.125 | 2.387.880 | 20 | 26 s |
| `RangeSplit` | `RangeSplit.cfg` | 11.399.641 | 2.108.316 | 21 | 9 s |
| `RangeSplitMvcc` | `RangeSplitMvcc.cfg` | 422.892 | 199.812 | 17 | 3 s |
| `Reshard` | `Reshard.cfg` | 120.926 | 55.665 | 20 | 2 s |
| `SearchSegmentGc` | `SearchSegmentGc.cfg` | 21.830 | 6.097 | 9 | 1 s |
| `SingleServerChange` | `SingleServerChange.cfg` | 5.633.534 | 1.403.162 | 30 | 40 s |
| `SingleServerChange` | `SingleServerChange.nonvoting.cfg` | 2.475.460 | 748.599 | 25 | 11 s |
| `Smoke` | `Smoke.cfg` | 5 | 4 | 4 | 8 s |
| `SnapshotAwait` | `SnapshotAwait.cfg` | 38.943 | 7.088 | 19 | 5 s |
| `SplitCompletion` | `SplitCompletion.cfg` | 1.043 | 559 | 24 | 6 s |
| `TxnCommit` | `TxnCommit.cfg` | 209.508.137 | 34.903.906 | 27 | 119 s |
| `TxnCommit` | `TxnCommit.pushread.cfg` | 221.934.989 | 37.016.258 | 26 | 120 s |
| `WriteConcernW1` | `WriteConcernW1.cfg` | 16.564.351 | 2.349.474 | 21 | 51 s |

Ninguno encuentra errores.
