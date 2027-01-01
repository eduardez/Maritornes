# AGENTS.md — Maritornes

Agente de nodo comunitario para CervantesLabs. Ver
`../infra/docs/decisions/0012-maritornes-comunidad.md` (ADR-001).

## Mapa de componentes

| ruta | rol |
|---|---|
| `provision-gpu-worker.sh` | modo legado piloto ClearML (solo pruebas internas); no coexistir con Maritornes en el mismo dispositivo |
| `.env.example` | plantilla del modo legado; parser estricto, nunca `source`/`eval` |
| `tests/provision-test.sh` | checks de parser `.env` y validación de GPU |
| `rust/` | crate `maritornes` (lib + bin): `config`, `policy`, `state`, `scheduler`, `spool`, `runtime` (Podman rootless + `MockRuntime`), `identity`, `transport`, `inventory/nvidia`, `metrics`, `doctor`, `service`, `cli`, `local` |
| `docs/architecture.md` | módulos, protocolo Ventero, SQLite, política, runtime, CLI |
| `docs/limitations.md` | límites actuales y aceptación física pendiente |
| `docs/agents.md` | skills, subagentes y flujo de verificación |
| `docs/idempotency.md` | idempotencia del provisioning legado |
| `docs/evidence/` | evidencias saneadas (sin secretos) de aceptación física |

## Comandos

- Shell: `bash -n provision-gpu-worker.sh && bash tests/provision-test.sh`.
- Rust (`rust/`): `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test --locked && cargo doc --no-deps`.

## Reglas

1. **Sin secretos en Git ni logs**: credenciales ClearML y claves de nodo viven
   en `.env` (600) o `~/.local/state/maritornes/` (600); nunca se imprimen.
2. **Sin efectos externos en tests**: ClearML/Ventero/Discord reales solo con
   autorización; los tests usan `MockRuntime` y transporte simulado.
3. **Nunca en el mismo dispositivo** modo piloto ClearML y modo Maritornes.
4. **Ventero manda asignación, Maritornes ejecuta**: no se inventan decisiones
   globales de asignación en el nodo; la pausa local prevalece siempre.
5. **Runtime**: Podman rootless + CDI por UUID, `--network=none`, rootfs
   read-only, `--cap-drop=ALL`, `--security-opt no-new-privileges`; nunca Docker
   privilegiado como atajo.
6. **Cabeceras `//!`** en cada módulo Rust describiendo propósito y contrato.
7. Coordinación con `ventero`: nombres (`workers`, `job_attempts`,
   `resource_reservations`, `node_credentials`, estados) son los de su esquema.

## Skills y orquestación

- Skills de proyecto en `.agents/skills/` (canónico), symlinks en
  `.claude/skills/`, versiones fijadas en `skills-lock.json`:
  `verification-before-completion`, `iterate-until-verified`,
  `domain-modeling`, `codebase-design`, `rust-best-practices`,
  `writing-for-agents`, `writing-clearly-and-concisely`. Propia:
  `maritornes-invariants` (Podman/CDI, SQLite/spool, pausa local, `//!`, parser
  `.env`, nombres de Ventero, tests offline).
- Agentes: `.omp/agents/maritornes-planner.md` (plan de solo lectura),
  `maritornes-implementer.md` (edición acotada, checks locales),
  `maritornes-reviewer.md` (revisión independiente de solo lectura). Reglas
  heredadas: `.omp/RULES.md`.
- Flujo: planner -> implementer -> reviewer independiente -> agente principal
  integra y ejecuta los checks finales. Ningún subagente hace commit/push ni
  ejecuta GPU, Podman real, red o servicios externos.
- Detalle de skills, agentes y comandos: `docs/agents.md`.
