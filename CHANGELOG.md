# Changelog — Maritornes

Formato: una entrada por PR de la ruta crítica PR00–PR07.

## [Unreleased]

### Sync arquitectura ClearML (2027-01-02)

- Decisión vigente (ADR-0012 revisada): ClearML es scheduler/colas/asignación;
  Ventero valida, valida artefacto y encola; Maritornes instala, configura y
  supervisa `clearml-agent` bajo consentimiento/política local; sin scheduler,
  lease, oferta ni ejecutor Rust propio. La entrada histórica PR00–PR07 y la
  sección de documentación 2027-01-01 se conservan como historial.
- `docs/architecture.md` y `docs/limitations.md` de `main` `2ba44a2` ya reflejan
  el estado; CI remoto 53215691628 verde y suite local 39 tests.
- Verificado en laboratorio Israfel (GTX 1050, ClearML real): V-1187/V-1188;
  riesgos abiertos: contenedor gestionado ClearML conserva red, `clearml.conf`
  y rootfs escribible; ClearML OSS sin RBAC por cola. Comunidad/producción no
  abiertas.

### Documentación — refresco desde código y estado local (2027-01-01)

- `README.md`: tabla de contenido actualizada (módulos Rust, tests, CI, scripts
  de aceptación, `docs/architecture.md`, `docs/limitations.md`, `docs/agents.md`)
  y uso del agente (`enroll`, `doctor`, `resume`, `run`).
- Nuevos `docs/architecture.md` (mapa de módulos, `config.toml`/SQLite, orden y
  razones de `policy::evaluate` y `validate_obligation`, flags de
  `PodmanRuntime::create_args`, endpoints de Ventero, CLI, socket local, spool,
  tests) y `docs/limitations.md` (aceptación física pendiente y límites
  actuales del agente).
- `docs/agents.md`: enlaces a la nueva documentación de arquitectura.
- Verificación local (sin editar `rust/`): `cargo fmt --check` sin avisos,
  `cargo clippy --all-targets -- -D warnings` sin avisos, `cargo test --locked`
  16 tests (3 lib + 9 policy + 4 state) OK, `cargo doc --no-deps` OK,
  `bash tests/provision-test.sh` 11/11 OK.

### PR00 — Auditoría y ADR-001 (infra)
- `infra/docs/decisions/0012-maritornes-comunidad.md`: ADR-001 (Maritornes ejecuta, Ventero asigna, ClearML solo tracking), cabeceras mTLS verificadas y contingencia BYOCA/nginx.
- `infra/docs/inventory/access-matrix.md`, `credential-map.md`.

### PR01 — Provisioning endurecido
- `.env` con parser estricto (sin `source`/`eval`); `CLEARML_AGENT_VERSION` obligatorio; imagen CUDA fijada por digest; validación de `GPU_IDS`/`CDI_GPU` contra `nvidia-smi`; smoke test sin `eval`; `tests/provision-test.sh`.

### PR02 — Esquema Ventero
- Migración `0002_maritornes_nodes.sql`: nodos, credenciales, sesiones de alta, generación/lease en intentos, plantillas, métricas y outbox.
- Estados de nodo `PENDING_ENROLL`/`UNCERTAIN` con `canTransitionWorker`.
- `scripts/import-pilot.js` idempotente; página `Nodes`.

### PR03 — Crate Rust núcleo
- Crate `maritornes` (lib + bin) con módulos `config`, `policy`, `state`, `scheduler`, `spool`, `runtime`, `inventory`, `doctor`, `identity`, `transport`, `metrics`, `local`, `service`, `cli`.

## PR04 — Enrolamiento mTLS de nodos

- Ventero: CA interna (firma openssl de CSR ECDSA; clave/CA por variables
  `MARITORNES_CA_KEY`/`MARITORNES_CA_CERT`), endpoints `enroll/start|poll|csr`,
  aprobación/rechazo admin, `node/renew|heartbeat|inventory|reconcile`,
  revocación admin y verificación por huella en cada petición (`requireNodeCert`;
  soporta `Client-Cert` RFC 9440, DER base64 Cloudflare y huella hex/colon/base64).
- UI `/enroll` para aprobar sesiones; manifiestos Helm de ingress mTLS
  (solo manifiestos, no aplicados) y runbook `infra/docs/runbooks/node-mtls.md`.
- Maritornes Rust: enrolamiento alineado con el contrato real, poll hasta
  aprobación, CSR y almacenamiento de cert+CA; el nodo queda en pausa local tras
  enrolarse hasta `maritornes doctor` + `maritornes resume`.
- Verificado: ventero `bun run check` 0 errores, `lint:types` limpio,
  `vitest` 4 archivos / 32 tests (incluye ciclo enroll→approve→cert→heartbeat→
  inventory→reconcile→revoke→403 contra Postgres local); Rust `cargo fmt/clippy/
  test` con 15 tests.
- Aceptación física con Israfel: BLOQUEADA en este entorno (sin acceso a Israfel,
  sin Cloudflare/DNS/kubectl/helm). Script manual `scripts/acceptance-pr04.sh`
  documenta los pasos y la evidencia a capturar.

## PR05 — Catálogo de plantillas y admisión admin

- `template_versions` con seed idempotente `golfo-v1@1.0.0` (imagen/digest fijados,
  `scripts/seed-db.js`).
- `src/lib/server/jobs/admission.ts`: validación contra plantilla aprobada,
  admisión transaccional (job + review + job_event + audit_event), etiquetas
  honestas `smoke-test`/`test`/`training`, `origin='ADMIN_WEB'`.
- Lanzamiento admin en `POST /api/v1/jobs` con `jobs:launch:admin` (researcher
  403), `Origin` same-site obligatorio, TOTP `X-MFA-Code` (secreto
  `VENTERO_MFA_SECRET`, fail-closed fuera de dev) e `Idempotency-Key` (mismo
  payload mismo job 200; payload distinto 409; formato inválido 422).
- Verificado: `bun run check` 0 errores, `lint:types` limpio, `vitest` 8 archivos
  / 51 tests (admisión transaccional contra Postgres local, replay idempotente,
  conflicto 409, TOTP RFC 6238, CSRF Origin, 403 researcher por capability).

## PR06 — Reserva de intento, runtime rootless y control local

- Ventero `src/lib/server/attempts/service.ts`: claim transaccional
  (`POST /api/v1/node/claim`) con `FOR UPDATE SKIP LOCKED`, selección por
  `selectWorker`, oferta OFFERED + `resource_reservations`, idempotencia por
  `request_key` (`external_id=claim:<worker>:<key>`), expiración de ofertas
  caducadas, 204 + `Retry-After` si no hay trabajo.
- `POST /api/v1/attempts/[id]/start` (OFFERED→CONFIRMED, job STARTING→RUNNING,
  worker BUSY, lease 45s) y `POST /api/v1/attempts/[id]/lease` con fencing de
  `generation`; primer lease confirma RUNNING; rutas mTLS (`requireNodeCert`),
  nunca cruzan nodos.
- Oferta incluye `gpu_uuid`, `accelerator`, `trust_profile`,
  `vram_gb_required`, `image`/`image_digest`/`image_ref`, `command`.
- Rust: `claim_once` valida `validate_obligation` antes del runtime, confirma
  start en servidor y persiste intención antes del contenedor; `reconcile`,
  `push_inventory` con revisión monótona, `run --once|loop` renueva leases y
  detiene contenedores en 409; heartbeat envía `capacity`.
- Verificado: `bun run check` 0 errores, `lint:types` limpio, `bun run test`
  9 archivos / 52 tests (claim/start/lease/aislamiento entre nodos contra
  Postgres local); Rust `fmt`, `clippy -D warnings`, `cargo test --locked`
  (15 tests).
- Aceptación física Israfel: `scripts/acceptance-pr06.sh` documentado
  bloqueado (sin acceso a host ni cluster en este entorno).

## PR07 — Telemetría, outbox a ClearML y checkpoints

- Ventero `src/lib/server/attempts/telemetry.ts` + rutas mTLS
  `POST /api/v1/attempts/[id]/{events,artifacts,finish}`: batch de eventos
  acotado (100 eventos / 64 KiB), contrato estricto
  `{batch:[{v,seq,kind,step,metric,split,value}],stream}` (más forma legacy),
  dedupe por `(attempt_id, stream, seq)` con conflicto 409 si difiere el
  contenido, `ack_seq` contiguo, artifacts con `content_base64` (límite 64 KiB)
  o grant de subida firmado, finish idempotente que exige `exit_code=0`,
  `summary` y `hashes` que casen con artefactos registrados antes de liberar
  reserva/worker y cerrar job.
- `src/lib/server/outbox/exporter.ts` + `src/lib/server/clearml/ingest.ts`:
  drenado con `FOR UPDATE SKIP LOCKED`, `dedup_key` por `stream:seq` en
  `events.add_scalar`, `tasks.add_artifacts`, `events.add_event_reference`;
  sin ClearML configurado las filas quedan pendientes (no hay éxito falso).
  Cola pg-boss `ventero.outbox` cada minuto + handler en `scheduler/runtime.ts`.
- `GET /api/v1/outbox` (cap `jobs:read:any`) y pestaña «ClearML Sync» en el
  dashboard de jobs (pendiente/procesado, estado de configuración, tareas
  `clearml_sync`).
- Rust: `report_finish` (local fallback en 404/409), `flush_attempt_events`
  con reintento offline, `save_checkpoint`/`load_checkpoint`, mapeo de eventos
  v1 del spool al contrato del servidor; `once` vacía spool antes de reclamar.
- Verificado: `bun run check` 0 errores, `lint:types` limpio, `vitest`
  10 archivos / 55 tests (dedupe+outbox transaccional, artifact sha256, finish
  idempotente, drain sin ClearML no marca procesado); Rust `fmt --check`,
  `clippy -D warnings`, `cargo test --locked` (15 tests), `cargo doc`.


## Auditoría PR00–PR07 — cierre de contratos (2026-12-31)

- Contrato de intentos: `start` deja `OFFERED→CONFIRMED`; primer `lease`
  confirma `RUNNING` y responde `{continue, want_cancel, want_checkpoint}`;
  `want_cancel` marca el job `CANCELLING`.
- Lease y presencia: barrido de heartbeat ausente 120 s en `reconcileOnce`
  marca al worker `OFFLINE`; sus ofertas `OFFERED` pasan a `EXPIRED` y los
  intentos iniciados a `UNCERTAIN`, nunca a libre.
- Telemetría y outbox: única fila `clearml_export` con `payload.kind`
  (`metric`/`artifact`/`attempt_finished`); exportador conserva compatibilidad
  con tipos legacy.
- Resultados: subida por grant HMAC-SHA256 de 15 min con PUT firmado valida
  tamaño/checksum y registra `artifact_references`; `finish` FINISHED exige
  salida 0 y manifiesto de hashes coincidente.
- Rust runtime: límites rootless `--cpus`, `--memory`, `--pids-limit`
  (2 CPU / 4096 MiB / 256 PIDs); `collect_hashes` SHA-256 de resultados y
  rechazo de symlinks/especiales.
- Control local: socket Unix `0600` en `<state_dir>/control.sock` con
  `pause/resume/drain/undrain/stop-now/status` (JSON por línea, sin shell);
  el loop de `run` reporta fin de contenedor y aplica cancel/checkpoint del
  lease.
- Verificado: ventero `bun run check` (973 archivos, 0 errores/0 warnings),
  `bun run lint:types` limpio, `bun run test` (11 archivos / 59 tests);
  Rust `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --locked` (3 + 9 + 4 tests) y `cargo doc --no-deps`;
  `bash tests/provision-test.sh` 11/11.
- Pendiente físico/manual: aceptación con Israfel (desconexión real y CUDA),
  ClearML real, Cloudflare/Helm/Terraform solo manifiestos sin aplicar.

### CI/CD — releases verificables (2027-01-02)

- `.github/workflows/ci.yml`: pin de actions por SHA, `permissions: contents: read`
  y job `audit` con `cargo-audit@0.23.0` (falla solo en vulnerabilidades CVE;
  avisos informativos no bloquean). Sin `audit.toml`.
- Nuevo `.github/workflows/release.yml` (tags `v*` y `workflow_dispatch`,
  concurrencia por tag, rechazo si la release ya existe): builds con `cross`
  para `x86_64/aarch64-unknown-linux-gnu|musl`, tarballs
  `maritornes-<tag>-<target>.tar.gz`, `SHA256SUMS`, SBOM CycloneDX
  (`cargo-cyclonedx`), attestation de provenance y publicación con
  `softprops/action-gh-release`; prerelease para `-rc.N`/`-beta.N`. No bumpea
  versiones ni hace auto-update.
- `scripts/install-user.sh`: nuevo modo `--from-release TAG [TARGET]` que
  descarga tarball+SHA256SUMS de GitHub Releases y verifica sha256; se conserva
  el modo manual `install BINARY SHA256`.
- Nuevo `docs/releases.md`: tagging manual, verificación de checksums/SBOM/
  provenance, instalación, rollback, perfil de interop `rfc9421-p256-v1`.
- Validación estática local: `actionlint` y `shellcheck` (no se ejecutaron los
  workflows; ninguna plataforma probada en hardware).
