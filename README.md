# Maritornes

Agente de nodo comunitario (Rust). **ClearML es el único scheduler, gestor de
colas y asignador de trabajos**; Maritornes instala, configura y supervisa
`clearml-agent` como subproceso, respetando consentimiento, disponibilidad y
límites locales, mantiene identidad, inventario y heartbeat con Ventero y
publica estado de control local. Ventero valida la PR, crea y encola la tarea
en ClearML, consulta su estado y publica resultados en GitHub y Discord.
ADR-001 en `../infra/docs/decisions/0012-maritornes-comunidad.md`.

## Contenido

| ruta | contenido |
|---|---|
| `provision-gpu-worker.sh` | modo **legado** piloto ClearML (solo pruebas internas de lectura). No usar junto al modo Maritornes en el mismo dispositivo. |
| `.env.example` | plantilla de entorno para el modo legado (parser estricto, sin `source`/`eval`) |
| `tests/provision-test.sh` | Comprobaciones del parser `.env` y de la validación de GPU |
| `install/install.sh`, `install/install.ps1` | Instalador de un comando (Linux/Windows) con consentimiento integrado, verificación SHA-256, actualización/rollback/baja/doctor ([docs/install.md](docs/install.md)) |
| `scripts/install-user.sh` | Instalación por SHA-256 (`install`, `--from-release`), servicio de usuario y rollback |
| `scripts/acceptance-pr0{4,6,7}.sh` | guiones manuales de aceptación física (no aplican infraestructura) |
| `rust/` | crate `maritornes` 0.1.0 (lib + bin): `cli`, `config`, `clearml_agent`, `identity`, `transport`, `state`, `policy`, `local`, `service`, `doctor`, `metrics`, `inventory/nvidia`; tests offline |
| `.github/workflows/ci.yml` | CI: `fmt --check`, `clippy -D warnings`, `test --locked`, `doc` con `-D warnings`, `cargo audit` |
| `.github/workflows/release.yml` | Release por tag `v*`: builds GNU/musl x86_64/aarch64, `SHA256SUMS`, SBOM, provenance |
| `docs/releases.md` | Tagging manual, verificación de checksums/SBOM/provenance, instalación y rollback |
| `docs/install.md` | Instalador de un comando, flujo de consentimiento, `consent.json`, actualización/rollback/baja no interactiva, `--doctor` |
| `docs/architecture.md` | módulos, protocolo con Ventero, SQLite, política, ClearML Agent, CLI |
| `docs/limitations.md` | límites y aceptación física pendiente |
| `docs/agents.md` | skills, subagentes y flujo de verificación |
| `docs/idempotency.md` | idempotencia del provisioning legado |
| `docs/evidence/` | evidencias físicas saneadas (sin secretos) |
| `devlog/` | registros fechados de cambios y verificaciones |

Estado: arquitectura corregida (ClearML scheduler/ejecutor, Maritornes
supervisor del subproceso `clearml-agent`); aceptación física permanece
pendiente. El modo legado ClearML sigue disponible para el piloto interno.

## Compilación y checks del agente

```bash
cd rust
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
cargo doc --no-deps
```

Tests offline: sin GPU, Podman real, ClearML, Ventero ni red; usan subproceso
`clearml-agent` falso y almacén en memoria.

Uso local (requiere `config.toml` en `~/.config/maritornes/config.toml` o
`--config`; estado en `~/.local/state/maritornes`):

```bash
maritornes enroll --wait 600
maritornes doctor
maritornes install --json        # venv fijado + clearml.conf 0600 desde env
maritornes availability --json   # pausa/drain/horario/batería/observación GPU
maritornes resume
maritornes run --interval 10     # heartbeat + inventario + supervisor ClearML
maritornes status --json
```

`enroll` deja el nodo en pausa local hasta `doctor` e `install` y `resume`.
Otros comandos: `pause`, `drain`, `drain --undo`, `stop --now`, `once`,
`privacy`, `uninstall [--confirm]`. Detalle en `docs/architecture.md`.

Configuración `[clearml]` mínima en `config.toml` (fail-closed si `enabled` y
faltan valores obligatorios):

```toml
server_url = "https://nodes.example/api/v1"
node_name = "gpu-israfel"
[policy]
timezone = "Europe/Madrid"
[clearml]
enabled = true
queue = "gpu-israfel"
gpu_uuid = "GPU-..."
agent_version = "4.0.19"
image_ref = "nvidia/cuda:12.6.3-cudnn-runtime-ubuntu20.04@sha256:..."
max_memory_mb = 8192
pids_limit = 512
# 0 = sin cuota de CPU. En Israfel el cgroup de usuario no expone el
# controlador `cpu`; un valor > 0 falla cerrado (no se ignora en silencio).
max_cpus = 0
```

Credenciales ClearML (`CLEARML_ACCESS_KEY`, `CLEARML_SECRET_KEY`, endpoints)
se leen de entorno al ejecutar `install` y se escriben solo en
`clearml.conf` con modo 0600; nunca aparecen en logs ni en Git.

## Servicio de usuario

Con `config.toml` revisado y las credenciales del nodo en el entorno privado,
ejecutar `scripts/install-user.sh install RUTA_BINARIO SHA256_VERIFICADO`. El
checksum debe proceder de una fuente de confianza independiente. La unidad
queda detenida y el estado en pausa. Tras enrolamiento y diagnóstico,
`systemctl --user enable --now maritornes.service` inicia el supervisor;
`~/.local/share/maritornes/current resume` concede permiso local. No iniciar
también un daemon ClearML independiente.

Para instalar desde una release publicada: `scripts/install-user.sh --from-release v0.2.0`
(verifica `SHA256SUMS`; detalle en `docs/releases.md`).

Para actualizar, repetir `install` con el binario y digest nuevos. Para volver
al binario anterior, `scripts/install-user.sh rollback`. Ambos dejan el agente
en pausa. `scripts/install-user.sh uninstall` retira la unidad y las versiones
activa y anterior, conserva datos y credenciales. `maritornes uninstall
--confirm` elimina por separado estado e identidad; detener antes el servicio.
## Modo legado (provisioning ClearML)

```bash
cp .env.example .env   # chmod 600; rellenar CLEARML_* y CLEARML_AGENT_VERSION
bash provision-gpu-worker.sh
```

- Parser estricto de `.env`: líneas `NAME=value` (`^[A-Z_][A-Z0-9_]*$`),
  comentarios `#`. Cualquier `$`, backtick, `eval` o `source` → error, no se
  ejecuta nada.
- `CLEARML_AGENT_VERSION` es obligatorio (sin default); la imagen va fijada por
  digest (`nvidia/cuda:12.6.3-cudnn-runtime-ubuntu20.04@sha256:d725ef37…`).
- `GPU_IDS` y `CDI_GPU` se validan contra `nvidia-smi --query-gpu=index,uuid`:
  índice/UUID inexistente o más GPUs de las cedidas → error. `CDI_GPU` default
  `0`; `all` solo si `GPU_IDS` cede todas las del host.
- Idempotencia: re-ejecutar con driver presente no reinstala; re-ejecutar con
  `nvidia-smi` ausente instala driver y vuelve a medir; tras reinicio del host
  el servicio de usuario arranca (con linger). Ver `docs/idempotency.md`.

## Verificación local sin GPU ni root

```bash
bash -n provision-gpu-worker.sh
bash tests/provision-test.sh
```

`tests/provision-test.sh` cubre: `.env` válido, `.env` malicioso rechazado y no
ejecutado, clave inválida, concesión por índice/UUID, índice inexistente,
sobre-concesión, `CDI_GPU=all` con concesión parcial, ausencia de `eval`/source
y versión/digest fijados.

## Coordinación con Ventero

Nombres de tablas/estados/campos son los de `ventero` (`workers`,
`job_attempts`, `resource_reservations`, `node_credentials`); no se renombran.
Ventero valida y encola en ClearML; Maritornes aplica consentimiento,
disponibilidad y límites locales (pausa local prevalece siempre).
