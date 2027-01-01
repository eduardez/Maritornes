# Agentes y skills — Maritornes

Mapa de trabajo de agentes en este repositorio. El contrato vinculante es
`AGENTS.md`; el contexto de arquitectura está en `README.md`,
`docs/architecture.md` y el ADR-001
(`../infra/docs/decisions/0012-maritornes-comunidad.md`).

## Skills

Instaladas con `npx skills add` en `.agents/skills/` (canónico), con symlinks en
`.claude/skills/` y versiones fijadas en `skills-lock.json`.

| skill | origen | uso aquí |
|---|---|---|
| `verification-before-completion` | `obra/superpowers` | no declarar hecho sin check real ejecutado |
| `iterate-until-verified` | `MengTo/Skills` | bucles de verificación en tareas sustanciales |
| `domain-modeling` | `mattpocock/skills` | términos y ADR cuando falta una decisión única |
| `codebase-design` | `mattpocock/skills` | diseño de módulos de `rust/src/` |
| `rust-best-practices` | `apollographql/skills` | Rust idiomático y revisiones |
| `writing-for-agents` | `mattpocock/skills` | escribir `AGENTS.md`/docs para agentes |
| `writing-clearly-and-concisely` | `softaworks/agent-toolkit` | prosa de docs y mensajes |
| `maritornes-invariants` | local (`.claude/skills/`) | invariantes de runtime, estado, política, shell y tests |

No se instala `rust-review` (audit crítica) ni `shellcheck-configuration`
(audit media); `shellcheck` no está instalado en el entorno. Las reglas de shell
viven en `maritornes-invariants`.

## Agentes de proyecto (`.omp/agents/`)

| agente | rol | límites |
|---|---|---|
| `maritornes-planner` | plan a nivel de archivo, invariantes, riesgos, checks | solo lectura |
| `maritornes-implementer` | aplica el plan en el alcance asignado | sin Podman/GPU/red ni commits |
| `maritornes-reviewer` | revisión independiente del diff | solo lectura, `path:line` |

Reglas heredadas por subagentes: `.omp/RULES.md`.

## Flujo

1. Planner lee `AGENTS.md`, `README.md`, `docs/architecture.md`,
   `docs/limitations.md`, `docs/idempotency.md`, ADR-001 y el
   esquema de Ventero para nombres; devuelve plan, invariantes y checks.
2. Implementer edita solo su alcance y ejecuta checks acotados.
3. Reviewer revisa sin efectos externos y reporta bloqueantes.
4. Agente principal integra y ejecuta los checks finales.

## Verificación

```bash
bash -n provision-gpu-worker.sh && bash tests/provision-test.sh
cd rust && cargo fmt --check && cargo clippy --all-targets -- -D warnings \
  && cargo test --locked && cargo doc --no-deps
```

Los tests no usan GPU, Podman real, ClearML, Ventero ni red: usan estado en
memoria/SQLite temporal, política pura y subproceso `clearml-agent` falso.
`tests/provision-test.sh` fija variables de entorno falsas y stubea `nvidia-smi`.
