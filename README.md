# Maritornes

Agente de nodo comunitario (Rust) que ejecuta trabajo GPU en Podman rootless y
publica telemetría a Ventero. ClearML queda solo como tracking (ADR-001 en
`../infra/docs/decisions/0012-maritornes-comunidad.md`).

## Contenido

| ruta | contenido |
|---|---|
| `provision-gpu-worker.sh` | modo **legado** piloto ClearML (solo pruebas internas de lectura). No usar junto al modo Maritornes en el mismo dispositivo. |
| `.env.example` | plantilla de entorno para el modo legado (parser estricto, sin `source`/`eval`) |
| `tests/provision-test.sh` | 11 comprobaciones del parser `.env` y de la validación de GPU |
| `scripts/acceptance-pr0{4,6,7}.sh` | guiones manuales de aceptación física (no aplican infraestructura) |
| `rust/` | crate `maritornes` 0.1.0 (lib + bin): `cli`, `config`, `identity`, `transport`, `state`, `policy`, `scheduler`, `runtime/{mod,podman}`, `spool`, `metrics`, `inventory/nvidia`, `doctor`, `local`, `service`; 16 tests |
| `rust/.github/workflows/ci.yml` | CI: `fmt --check`, `clippy -D warnings`, `test --locked`, `doc` con `-D warnings` |
| `docs/architecture.md` | módulos, protocolo con Ventero, SQLite, política, runtime, CLI |
| `docs/limitations.md` | límites y aceptación física pendiente |
| `docs/agents.md` | skills, subagentes y flujo de verificación |
| `docs/idempotency.md` | idempotencia del provisioning legado |
| `docs/evidence/` | evidencias físicas saneadas (sin secretos) |
| `devlog/` | registros fechados de cambios y verificaciones |

Estado: PR00–PR07 y cierre de auditoría están implementados en el repositorio
local (`rust/` y `scripts/`); la aceptación física permanece pendiente. El modo
legado ClearML sigue disponible para el piloto interno.

## Compilación y checks del agente

```bash
cd rust
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked   # 3 lib + 9 policy + 4 state = 16 tests
cargo doc --no-deps
```

Tests offline: `MockRuntime` y sin red/GPU/Podman/ClearML/Ventero reales.

Uso local (requiere `config.toml` en `~/.config/maritornes/config.toml` o
`--config`; estado en `~/.local/state/maritornes`):

```bash
maritornes enroll --wait 600
maritornes doctor
maritornes resume
maritornes run --interval 10
maritornes status --json
```

`enroll` deja el nodo en pausa local hasta `doctor` y `resume`. Otros comandos:
`pause`, `drain`, `drain --undo`, `stop --now`, `once`, `reconcile`, `privacy`,
`uninstall [--confirm]`. Detalle en `docs/architecture.md`.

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
Ventero asigna (ofertas, `generation`, `lease`), Maritornes ejecuta y decide
localmente (política: pausa local prevalece siempre).
