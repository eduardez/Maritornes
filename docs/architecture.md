# Arquitectura — Maritornes

Descripción del agente Rust tal como está implementado en el repositorio local
(`rust/`, crate `maritornes`, lib + bin, edición 2021, toolchain 1.84.0).
Ventero asigna (oferta, `generation`, `lease`, obligación); Maritornes valida y
ejecuta localmente; ClearML queda solo como tracking (ADR-001 en
`../infra/docs/decisions/0012-maritornes-comunidad.md`).

## Mapa de módulos

| módulo | responsabilidad |
|---|---|
| `cli.rs` | superficie clap (`enroll`, `status`, `doctor`, `pause`, `resume`, `drain`, `stop`, `privacy`, `uninstall`, `once`, `reconcile`, `run`) |
| `config.rs` | `config.toml` (`server_url`, `node_name`, `policy`, `state_dir`); validación fail-closed (`https://` o `http://` de test, `node_name` no vacío) |
| `identity.rs` | clave local (`key.pem`, 600), CSR, certificado y CA; huellas SHA-256; `redact()` |
| `transport.rs` | cliente HTTP con mTLS (rustls), reintentos, claves de idempotencia persistidas |
| `state.rs` | SQLite local en `<state_dir>/state.db` con migraciones `rusqlite_migration` |
| `policy.rs` | evaluación pura y determinista de oferta/observación y validación de obligación |
| `scheduler.rs` | persistir oferta, persistir intención antes de crear contenedor, recuperación |
| `runtime/mod.rs` | `RunSpec`, `ContainerStatus`, `Runtime`, `MockRuntime`, nombre determinista |
| `runtime/podman.rs` | `podman create/start/inspect/kill/rm` con argumentos separados, sin shell |
| `spool.rs` | spool JSONL v1 acotado: validación estricta, dedupe, evicción |
| `metrics.rs` | parseo de líneas JSONL v1 y `#METRIC#`; lectura de batería |
| `inventory/nvidia.rs` | inventario GPU: NVML primero, `nvidia-smi` con timeout después; vacío si no hay herramienta |
| `doctor.rs` | chequeos locales de prerrequisitos y remediación (`DoctorReport`) |
| `local.rs` | pausa/reanudación/drain/stop-now, desinstalación, socket Unix de control |
| `service.rs` | orquestación: enroll, heartbeat, claim, lease, reconcile, inventory, finish, spool |

## Estado y configuración local

- Config por defecto: `$XDG_CONFIG_HOME/maritornes/config.toml` o
  `~/.config/maritornes/config.toml`; override con `--config`.
- Estado por defecto: `$XDG_STATE_HOME/maritornes` o
  `~/.local/state/maritornes` (`state.db`, `identity/`, `work/<attempt_id>/`,
  `control.sock`).
- Tablas SQLite: `meta` (clave/valor), `offers` (oferta + decisión),
  `intents` (intención de arranque), `attempts` (estado local, contenedor,
  exit code), `spool` (eventos pendientes con `UNIQUE (attempt_id, stream, seq)`).
- Claves `meta` relevantes: `local_state`, `paused`, `draining`,
  `inventory_revision`, `idem:<op>:<target>`, `checkpoint:<attempt_id>`.
- Estados de nodo locales (`NODE_STATES`): `AVAILABLE`, `BUSY`, `PAUSED`,
  `DRAINING`, `OFFLINE`, `UNCERTAIN`; por defecto `OFFLINE`.
- `SPOOL_MAX_BYTES = 256 MiB` para eventos no enviados.

## Política local (`policy::evaluate`)

Función pura `(LocalPolicy, Option<&Offer>, &Observation, now) -> Decision`,
sin reloj ni E/S. Orden fijo de comprobaciones:

1. `policy.paused` → `LocalPaused` (prevalece sobre todo).
2. `policy.draining` → `Draining`.
3. Ventana horaria en timezone IANA (`chrono-tz`; admite ventanas nocturnas que
   cruzan medianoche; lista vacía = sin restricción) → `OutsideWindow`.
4. Batería mínima configurada: observación ausente → `MissingObservation`;
   por debajo → `BatteryLow`.
5. Observación GPU obligatoria: ausente → `MissingObservation`; edad mayor que
   `max_observation_age_secs` (o futura) → `ObservationStale`; UUID ausente →
   `MissingObservation`.
6. Oferta ausente → `MissingObservation`; `expires_at <= now` → `OfferExpired`;
   `issued_at` más antigua que `max_offer_age_secs` → `OfferStale`.
7. `allowed_digests` no vacío y digest fuera → `DigestNotAllowed`.
8. `offer.gpu_uuid != observed` → `GpuMismatch`.
9. Si todo pasa → `Ok` permitido.

`validate_obligation` revalida antes de tocar el runtime: `image_digest`
contra `digest_ref`, `generation >= 1`, `trust_profile` contra el perfil local
(`policy.trust_profile`, default `TRUSTED_SMOKE`), VRAM requerida contra la
concedida, UUID del acelerador contra `gpu_uuid` y allowlist de digests.

Valores por defecto: `timezone = "UTC"`, `max_observation_age_secs = 120`,
`max_offer_age_secs = 120`, ventanas vacías, sin mínimo de batería, sin
allowlist.

## Programador y runtime

- `scheduler::accept_offer` evalúa y persiste la decisión en `offers`.
- `claim_once`: si `paused` devuelve `local_pause`; pide oferta a
  `POST /node/claim` con `request_key` persistido; `null`/sin `attempt_id` →
  `no_offer`; evalúa y persiste; si `accelerator` está presente valida la
  obligación; confirma `POST /attempts/<id>/start {generation}` **antes** de
  crear el contenedor; después `scheduler::start_attempt` persiste intención,
  prepara y arranca, y registra el intento. Resultados posibles:
  `local_pause`, `no_offer`, `denied:<Reason>`, `obligation_denied:<Reason>`,
  `started:<container>`.
- `scheduler::start_attempt`: `intents` → `runtime.prepare` → `runtime.start` →
  `attempts` (`RUNNING`).
- `scheduler::recover`: para intentos abiertos busca el contenedor existente por
  nombre determinista `maritornes-<attempt>-g<generation>` y solo lo marca
  arrancado si existe; nunca crea contenedor nuevo.
- `RunSpec`: `attempt_id`, `generation`, `image_ref`, `gpu_uuid`, `command`,
  `workdir` (`<state_dir>/work/<attempt_id>`), `tmpfs_mb` (512 por `claim_once`),
  `cpus` (2), `memory_mb` (4096), `pids_limit` (256).
- `PodmanRuntime::create_args`: `podman create --name <name> --rm
  --network=none --read-only --tmpfs /tmp:rw,size=<tmpfs>m,nosuid,nodev --user
  65534:65534 --cpus <cpus> --memory <memory>m --pids-limit <pids> --cap-drop=ALL
  --security-opt no-new-privileges --device nvidia.com/gpu=<uuid> --mount
  type=bind,source=<workdir>,target=/work,rw --label maritornes.attempt=<id>
  --label maritornes.generation=<g> <image_ref> <command...>`.
- `prepare` es idempotente (reutiliza contenedor existente); `stop` = `kill` +
  `rm --force`, ignorando fallo si ya no existe.

## Transporte y protocolo con Ventero

`Transport::with_identity` presenta certificado + clave del nodo y confía en la
CA interna; `Transport::anonymous` se usa solo para el bootstrap de enrolamiento.
Reintenta únicamente 429, 5xx, timeout y error de conexión (máx. 4 reintentos,
base 500 ms con jitter; respeta `Retry-After`). Cualquier 4xx (incluidos 401,
403, 409) es fatal.

| operación | método y ruta | notas |
|---|---|---|
| enrolar inicio | `POST /enroll/start` | transporte anónimo; huella de clave, hostname, `gpu_count`, `node_name` |
| enrolar estado | `POST /enroll/poll` | `{enroll_code}`; transiciones `approved`/`consumed`/`expired` |
| enrolar cert | `POST /enroll/csr` | `{enroll_code, csr_pem}`; guarda `cert_pem` y `ca_pem`; tras enrolar el nodo queda en pausa local |
| heartbeat | `POST /node/heartbeat` | `{node_name, local_state, capacity:{paused, draining, accelerators[]}}` |
| inventario | `PUT /node/inventory` | `revision` monótona persistida; `accelerators[{uuid, model, vram_mb, driver_version}]` |
| reclamar | `POST /node/claim` | `{node_name, local_state, request_key}`; clave idempotente persistida |
| inicio de intento | `POST /attempts/<id>/start` | `{generation}`; antes del contenedor |
| lease | `POST /attempts/<id>/lease` | `{generation}`; respuesta con `want_cancel`/`want_checkpoint` |
| eventos | `PUT /attempts/<id>/events` | `{events:[{stream, seq, step, metric, split, value}]}`; marca spool enviado tras éxito (dos fases) |
| reconciliación | `GET /node/reconcile` | respuesta del servidor + contenedores locales recuperados |
| fin de intento | `POST /attempts/<id>/finish` | `{generation, outcome, exit_code, summary, hashes}`; `summary` = checkpoint local; rechazo fatal del servidor finaliza localmente con aviso |

`run` sirve el socket local, reconcilia, y en bucle: heartbeat, inventario,
inspecciona intentos abiertos (fin de contenedor → flush spool + `report_finish`
`FINISHED`/`FAILED`; lease → `want_checkpoint` guarda checkpoint local;
`want_cancel` detiene contenedor y reporta `CANCELLED` exit 143; error de lease
→ detiene y finaliza localmente) y ejecuta `claim_once`. `once` hace heartbeat,
vacía spool de intentos abiertos y un `claim_once`.

## Control local

- `pause`: `paused=1`, `local_state=PAUSED`; no detiene intentos en curso.
- `resume`: `paused=0`; solo pasa a `AVAILABLE` si no está en `draining`.
- `drain` / `drain --undo`: `DRAINING` / vuelta a `AVAILABLE` si no está pausado.
- `stop --now`: pausa, detiene todos los contenedores abiertos y los finaliza
  localmente con exit `-15`.
- Socket Unix `<state_dir>/control.sock` modo `0600`, una línea JSON por
  comando (`status`, `pause`, `resume`, `drain`, `undrain`, `stop-now`),
  respuesta `{"ok": true|false, ...}`; rechaza cualquier otro texto, sin shell.
- `uninstall`: imprime plan; solo borra `<state_dir>` con `--confirm`.

## Doctor e inventario

- `doctor` ejecuta y reporta: `podman`, `podman-rootless` (debe ser rootless),
  `cdi` (UUID concedidos presentes en `nvidia-ctk cdi list`), `driver`
  (NVML/`nvidia-smi`), `selinux` (`container_use_devices` si Enforcing),
  `disk` (≥ 1 GiB libre en `$HOME`, no en `state_dir`) y `podman-socket` (informativo). Nunca cambia a Docker
  privilegiado; cada fallo incluye `fix`.
- `cli doctor` no recibe lista de UUID concedidos (`&[]`), por lo que el
  chequeo `cdi`/`driver` no contrasta concesiones; hacerlo desde `service` si se
  necesita esa validación.
- `inventory::nvidia::list`: NVML; fallback `nvidia-smi
  --query-gpu=index,uuid,name,memory.total,driver_version` con timeout; si no
  hay herramienta devuelve lista vacía (nunca GPU inventada).
- `metrics::battery_percent`: lee `capacity` de `/sys/class/power_supply/BAT*`.

## Spool de telemetría

- `spool::validate_v1`: campos permitidos `v, seq, kind, step, metric, split,
  value, state`; `v == 1`; `kind ∈ {metric, event, state, artifact,
  checkpoint}`; `value` finito; `step` entero; `metric` exige `metric`+`value`.
- Límites por batch: 64 KiB total, 100 muestras, 1 KiB por evento; el primer
  límite excedido rechaza el batch completo.
- Dedupe por `(attempt_id, stream, seq)` en SQLite; tope de 256 MiB de eventos
  no enviados; `spool_evict_oldest` elimina los más antiguos al superar el tope.

## Tests

`cargo test --locked` (16 tests, sin GPU/Podman/red/servidor):

- lib (3): inventario (`parses_nvidia_smi_csv`, `ignores_malformed_lines`) y
  socket de control (`control_socket_answers_json_and_rejects_unknown`).
- `tests/policy.rs` (9): oferta válida, ventana nocturna en timezone no UTC,
  batería, observación ausente/caducada, pausa local prevalece, oferta caducada,
  mismatch de GPU, allowlist de digests.
- `tests/state.rs` (4): persistencia entre aperturas, intención antes del
  contenedor y recuperación sin duplicado, reintento con nueva generación,
  validación/dedupe/tope del spool.

`bash tests/provision-test.sh` (11 checks) cubre el modo legado (parser `.env`
estricto y validación de GPU).

## Fuera de alcance

Véase `docs/limitations.md`: aceptación física en Israfel, ClearML real,
Cloudflare/Helm/Terraform, transporte real de checkpoints y despliegue
comunitario no están verificados.
