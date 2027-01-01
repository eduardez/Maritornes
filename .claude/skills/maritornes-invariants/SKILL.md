---
name: maritornes-invariants
description: Invariantes de Maritornes (Podman rootless + CDI, SQLite/spool local, pausa local prevalente, cabeceras //! en Rust, parser .env estricto, nombres de Ventero, tests offline). Usar al editar runtime, estado, política, scheduler, spool, transport, CLI o scripts shell.
---

# Maritornes invariants

Maritornes ejecuta trabajo GPU comunitario en el nodo; Ventero asigna (ofertas,
`generation`, `lease`). Un fallo silencioso aquí ejecuta contenedores con
privilegios o trabajo no autorizado. Lee `AGENTS.md`, `README.md` y el ADR-001
(`../infra/docs/decisions/0012-maritornes-comunidad.md`) antes de editar.

## Runtime y aislamiento

- Podman rootless + CDI por UUID de GPU: `--network=none`, rootfs read-only,
  `--cap-drop=ALL`, `--security-opt no-new-privileges`.
- Nunca Docker privilegiado como atajo; nunca montar Docker socket.
- GPU: índice/UUID validado contra `nvidia-smi --query-gpu=index,uuid`; UUID
  inexistente o sobre-concesión → error. Imagen fijada por digest.
- `doctor` explica bloqueantes; no cambia el runtime a modo privilegiado.

## Estado local, spool y política

- SQLite local (`state.rs`) + spool acotado (`spool.rs`); escrituras atómicas y
  recuperables tras reinicio.
- Ventero asigna; decidir en el nodo una asignación global o inventar campos
  rompe el contrato.
- `evaluate` es función pura `(LocalPolicy, Option<ValidatedOffer>, Observation, now)`
  → `Decision` con razón estable. Pausa local local prevalece siempre.
- Observación obligatoria ausente o caducidad vencida bloquea (fail-closed).
- Nombres de tablas/estados/campos son de Ventero: `workers`, `job_attempts`,
  `resource_reservations`, `node_credentials`; no renombrar.

## Modo piloto y modo Maritornes

- Nunca en el mismo dispositivo `provision-gpu-worker.sh` (modo piloto ClearML)
  y modo Maritornes.
- Parser `.env` estricto: solo `^[A-Z_][A-Z0-9_]*=` y comentarios `#`; cualquier
  `$`, backtick, `eval` o `source` → error sin ejecutar nada.
- Shell: `set -euo pipefail`, comillas en todas las expansiones, sin word
  splitting implícito, sin `eval`/`source` de `.env`.
- `shellcheck` no está instalado en este entorno; aplica estas reglas a mano.

## Rust y tests

- Cada módulo Rust abre con `//!` describiendo propósito y contrato.
- Rust 2021, `rust-version` del manifiesto; sin crates nuevos sin pedido.
- Tests offline: `MockRuntime` y transporte simulado; sin GPU, Podman real,
  ClearML, Ventero ni red.
- Secretos: credenciales y claves de nodo en `.env` (600) o
  `~/.local/state/maritornes/` (600); nunca en Git, logs ni mensajes; solo
  huellas.

## Comandos de verificación

```bash
bash -n provision-gpu-worker.sh && bash tests/provision-test.sh
cd rust && cargo fmt --check && cargo clippy --all-targets -- -D warnings \
  && cargo test --locked && cargo doc --no-deps
```
