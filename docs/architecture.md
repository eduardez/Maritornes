# Arquitectura — Maritornes (supervisión de ClearML Agent)

## Decisión

**ClearML es el único scheduler, gestor de colas y asignador de trabajos.**
Maritornes **no** implementa scheduler, colas, ofertas, leases, claims ni
ejecutor de contenedores propio. Su responsabilidad es instalar, configurar y
gestionar ClearML Agent como subproceso en el nodo comunitario, respetando el
consentimiento, la disponibilidad y los límites locales del contribuidor.
Ventero valida la solicitud la PR, crea y encola la tarea en ClearML, consulta
su estado y publica resultados en GitHub y Discord.

Flujo extremo a extremo:

```
PR de prueba → Ventero (valida, crea tarea, encola) → cola ClearML
→ ClearML Agent supervisado por Maritornes → ejecución en Israfel
→ resultado en ClearML → Ventero consulta estado → GitHub/Discord
```

## Módulos Rust (`rust/src`)

| módulo | responsabilidad |
|---|---|
| `config.rs` | `config.toml` strict (`deny_unknown_fields`) + bloque `[clearml]` (`ClearMlConfig`); rutas derivadas (`state_dir`, `state_db`, `identity_dir`, `clearML` venv/config/log/pid) |
| `identity.rs` | clave ECDSA P-256 (PKCS#8, 0600), CSR con CN=hostname, huella del cert, directorio de identidad (0700) |
| `transport.rs` | cliente HTTPS con `rustls`; CA propia + allowlist de hosts de inscripción; mTLS autenticado para nodo; `anonymous` para inscribirse; errores `Fatal`/`Retryable`; límite de cuerpo y timeouts |
| `state.rs` | SQLite local (`state.db`) con flags de control (`paused`, `draining`, `local_state`), `inventory_revision` y meta; ya no guarda ofertas, claims, leases ni spool |
| `policy.rs` | evaluación pura y determinista: `check_availability(policy, paused, draining, obs, now)` y `schedule_open`; pausa local prevalece, drain, ventana horaria IANA (incluida nocturna), batería, observación GPU obligatoria/fresca; fail-closed |
| `clearml_agent.rs` | instala el venv fijado (versión `4.0.19`), escribe `clearml.conf` privado 0600 desde entorno (incluye `extra_docker_arguments` con `GIT_SHA`/`IMAGE_DIGEST` de `clearml.code_revision`/`image_ref`); `Supervisor` lanza/para/reap `clearml-agent`; shim privado `docker`→`/usr/bin/podman` rootless + `--podman` + `--device nvidia.com/gpu=<uuid>`; el shim inyecta `-l io.maritornes.owner=<sha256(cola|gpu|imagen)>` antes del image positional; `stop/pause/crash/stop-now` limpian solo contenedores con ese label exacto (`podman ps -a --filter label=…` + `rm --force` por ID) y el arranque falla cerrado si esa limpieza falla; `status`, `availability`, `stop_running` |
| `local.rs` | control local y socket Unix 0600: `pause`, `resume`, `drain`, `undrain`, `stop_now`, `uninstall`, `serve_control_socket`; cada comando altera flags + para el subproceso supervisado |
| `service.rs` | `status`, inscripción (`enroll_start`/`poll`/`issue`), `heartbeat`, `push_inventory`, `node_transport`, `doctor_with_inventory`, `local_policy`, `observe`; sin claim/lease/attempt/reconcile |
| `cli.rs` | subcomandos: `enroll`, `install`, `availability`, `status`, `doctor`, `pause`, `resume`, `drain [--undo]`, `stop --now`, `privacy`, `uninstall [--confirm]`, `once`, `run` |
| `doctor.rs` | comprobaciones locales (driver, podman rootless, CDI, SELinux, disco, reloj) con `--json` |
| `inventory/nvidia.rs` | inventario NVML → fallback `nvidia-smi` con timeout; nunca inventa GPU |
| `metrics.rs` | lectura de batería para la política; ClearML registra las métricas de entrenamiento |
| `main.rs` | arranque: logging + `cli::run` |

Módulos retirados: `scheduler.rs`, `runtime/` (podman) y `spool.rs`; sus
lógicas de oferta/claim/lease/ejecución/reconciliación se eliminaron.

## Supervisión de ClearML Agent

- `install`: exige `CLEARML_ACCESS_KEY` y `CLEARML_SECRET_KEY` (entorno), crea
  venv fijado y `clearml.conf` 0600; falla claro antes de `pip` si faltan.
- `Supervisor::new/start/poll/stop`: `start` llama a
  `policy::check_availability(&local_policy, store.paused()?, store.draining()?,
  &observe(...), Utc::now())`; si no está permitido, fail-closed. `poll` es no
  bloqueante y reap del hijo; `stop(force)` detiene el proceso. `stop_running`
  (estático, por pidfile) permite `stop --now` desde otro proceso.
- Never run ClearML Agent y el modo legado ClearML de Maritornes a la vez en la
  misma GPU.
- `run`: sirve socket de control local, itera heartbeat + inventario +
  disponibilidad (arranca o para el agente) + `poll`, con `--interval`/`once`.
- La disponibilidad se expone por CLI `availability --json` y en heartbeat
  (`capacity.clearml_agent`).

## Pausa, drain y control local

- `pause` aplica pausa local y para el agente; prevalece siempre sobre Ventero
  o cualquier instrucción remota. Un nodo recién inscrito queda en pausa local.
- `drain` deja de aceptar trabajo y para el agente; `drain --undo` lo revoca.
- `stop --now` requiere `--now`, para el subproceso a la fuerza y deja el nodo
  en pausa local. ClearML gestiona el estado de la tarea; el proceso detenido
  se reporta como abortado/fallido en ClearML, sin finalización falsa local.
- `resume` solo quita la pausa local; la política sigue decidiendo si el agente
  puede arrancar (ventana, batería, observación GPU, drain).

## Protocolo con Ventero

Inscripción: `POST /enroll/start` (`key_fingerprint`, `hostname`, `gpu_count`,
`node_name`) → código + URL de verificación; `POST /enroll/poll` hasta
`approved`; `POST /enroll/csr` con CSR PEM → `cert_pem` (+ `ca_pem`) guardado en
disco (0600). Heartbeat: `POST /node/heartbeat` con nombre, estado local,
capacidad (pausa, drain, aceleradores, estado del agente ClearML). Inventario:
`PUT /node/inventory` con revisión monotónica. Sin ofertas/claims/resultados
de trabajo en el protocolo local.

## Estado y seguridad local

`state.db` (rusqlite, migración mínima `meta` clave/valor) guarda solo control
local e inventario. `local_state ∈ {AVAILABLE, BUSY, PAUSED, DRAINING, OFFLINE,
UNCERTAIN}`. Permisos: identidad 0700/0600, socket de control 0600, configuración
ClearML 0600. Errores de disponibilidad o política nunca abren el agente
(fail-closed). La observación GPU ausente o caducada bloquea.

## CLI y tests

`cargo test --locked` cubre política (ventanas, zona horaria, batería,
observación caducada/ausente, pausa/drain), estado SQLite, parser `.env` y
validación de GPU, identidad/CSR, transporte (límites/allowlist), socket de
control local, parseo CLI y supervisión con subproceso falso. Nada de red, GPU
ni Podman reales.

## Discrepancias documentadas

- El PRD/ADR originales describían un scheduler comunitario propio con
  ofertas, claims, leases y ejecución de contenedores desde Maritornes. La
  corrección de arquitectura lo sustituye por ClearML como único
  scheduler/ejecutor y Maritornes como supervisor del subproceso ClearML Agent.
- Provisioning legado (`provision-gpu-worker.sh`) permanece para el piloto
  ClearML interno, pero no debe ejecutarse a la vez que el modo Maritornes.
