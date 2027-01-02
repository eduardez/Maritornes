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

## GitHub Projects e Issues (fuente de verdad)

- **GitHub es la fuente de verdad operativa** para tareas, PRD, estado,
  prioridad, implementación, evidencia y aceptación; no mantener un backlog
  paralelo en Notion ni en prosa. Notion conserva contexto, decisiones y
  enlaces.
- Project: https://github.com/users/eduardez/projects/6 (Maritornes Roadmap),
  vinculado a `eduardez/Maritornes`. PRD: Issue `#1`. Backlog: Issues `#2`–`#15`.
- Antes de crear una issue, elemento de Project o PRD, comprobar Issues,
  Projects y `main` para evitar duplicados; reutilizar o actualizar lo existente.
- Cada tarea implementable es una issue de este repositorio vinculada al
  Project, con alcance/PRD, dependencias, gate, prioridad y criterios de
  aceptación. Los PR enlazan su issue; los commits la referencian.
- Al coger una tarea: comprobar que no esté asignada ni en curso, reclamarla,
  registrar SHA base, branch, agente/fecha, plan y bloqueos; pasar a In
  Progress en el Project y registrar hitos en la issue.
- Registrar en la issue, de forma saneada: cambios y archivos, decisiones y
  motivos, comandos y resultados, tests no ejecutados y por qué, riesgos,
  migraciones/compatibilidad/rollback y enlaces a PR/commits. Nunca pegar
  secretos, tokens, detalles privados de infraestructura ni datos de
  contribuidores.
- Separar **Implementado** de **Validado**. No cerrar hasta cumplir y verificar
  los criterios de aceptación; la aceptación física, externa o con servicios
  reales queda explícitamente pendiente. No declarar despliegue por un merge.
- Estados propuestos del Project: Backlog, Ready, In Progress, Blocked, Review,
  Done. Sin asignaciones ni fechas inventadas.
