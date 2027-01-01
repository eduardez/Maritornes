# Maritornes

Agente de nodo comunitario (Rust) que ejecuta trabajo GPU en Podman rootless y
publica telemetría a Ventero. ClearML queda solo como tracking (ADR-001 en
`../infra/docs/decisions/0012-maritornes-comunidad.md`).

## Contenido

| ruta | contenido |
|---|---|
| `provision-gpu-worker.sh` | modo **legado** piloto ClearML (solo pruebas internas de lectura). No usar junto al modo Maritornes en el mismo dispositivo. |
| `.env.example` | plantilla de entorno para el modo legado (parser estricto, sin `source`/`eval`) |
| `tests/provision-test.sh` | comprobaciones del parser `.env` y de la validación de GPU |
| `rust/` | crate `maritornes` (lib + bin): estado local SQLite, política, runtime rootless, spool |
| `docs/evidence/` | evidencias física saneadas (sin secretos) |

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

## Verificación local (sin GPU ni root)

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
