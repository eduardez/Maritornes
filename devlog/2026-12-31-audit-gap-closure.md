# 2026-12-31 — auditoría PR00–PR07 y cierre de gaps

## Hecho

- Intentos: `start` confirma la oferta (`CONFIRMED`); el primer `lease` la pasa
  a `RUNNING` y devuelve las intenciones `continue`/`want_cancel`/
  `want_checkpoint`. `want_cancel` deja el job en `CANCELLING`.
- Presencia: `reconcileOnce` detecta workers con heartbeat de más de 120 s,
  los marca `OFFLINE` y separa ofertas (`EXPIRED`, reserva liberada) de
  intentos iniciados (`UNCERTAIN`, sin liberar).
- Telemetría: parser estricto del batch del plan (`{batch,stream}`, máximo 100
  eventos / 64 KiB, sin campos extra), ACK de prefijo contiguo por stream y
  conflicto 409 ante mismo `(attempt,stream,seq)` con otro contenido.
- Outbox: una sola fila `clearml_export` por evento con `payload.kind`
  (`metric`, `artifact`, `attempt_finished`); el exportador drena también
  filas legacy.
- Artefactos: grant HMAC-SHA256 de 15 min + PUT firmado; se valida tamaño y
  checksum, se escribe bajo `ARTIFACT_DIR` y se registra en
  `artifact_references` + outbox.
- Finish: `FINISHED` exige `exit_code=0`, `summary` y `hashes` que coincidan
  con artefactos registrados del intento; si no, 422.
- Rust: límites Podman (`--cpus`, `--memory`, `--pids-limit`),
  `collect_hashes` para manifiesto de resultados con rechazo de
  symlinks/especiales, y socket Unix local `0600` con comandos JSON por línea.
- `run` vigila contenedores terminados, reporta FINISHED/FAILED y obedece
  `want_cancel`/`want_checkpoint` del lease.

## Verificación

- ventero: `bun run check` 0 errores / 0 warnings (973 archivos);
  `bun run lint:types` limpio; `bun run test` 11 archivos / 59 tests, incluido
  `tests/lease-heartbeat-db.test.ts` (CONFIRMED→RUNNING, cancel/checkpoint,
  timeout de heartbeat) y `tests/telemetry-db.test.ts` (batch estricto, ACK,
  409, finish con manifiesto).
- Rust: `cargo fmt --check`; `cargo clippy --all-targets -- -D warnings`;
  `cargo test --locked` (3 lib + 9 policy + 4 state); `cargo doc --no-deps`.
  Test nuevo del socket local: comando válido responde `ok:true` y uno
  desconocido `ok:false`.
- Provisioning: `bash tests/provision-test.sh` 11/11 (verificación previa de
  esta auditoría).

## Pendiente / límites

Aceptación física en Israfel (corte de red real, CUDA, rootless Podman),
ClearML real y Cloudflare/Helm/Terraform siguen manuales o bloqueados; no se
aplicó infraestructura ni se hizo commit/push.
