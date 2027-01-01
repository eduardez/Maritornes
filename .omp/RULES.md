# Reglas duras — Maritornes (heredadas por subagentes)

- Sin secretos en Git ni en logs: credenciales ClearML y claves de nodo en `.env` (600) o `~/.local/state/maritornes/` (600).
- Sin efectos externos en tests: sin ClearML/Ventero/Discord reales; solo `MockRuntime` y transporte simulado. Sin red.
- Nunca en el mismo dispositivo modo piloto ClearML (`provision-gpu-worker.sh`) y modo Maritornes.
- Ventero asigna (ofertas, `generation`, `lease`); Maritornes ejecuta localmente; la pausa local prevalece siempre y una observación obligatoria ausente bloquea (fail-closed).
- Runtime: Podman rootless + CDI por UUID, `--network=none`, rootfs read-only, `--cap-drop=ALL`, `--security-opt no-new-privileges`; nunca Docker privilegiado como atajo.
- Cabeceras `//!` en cada módulo Rust describiendo propósito y contrato.
- Nombres de tablas/estados/campos: los de Ventero (`workers`, `job_attempts`, `resource_reservations`, `node_credentials`); no renombrar.
- Parser `.env` estricto (`^[A-Z_][A-Z0-9_]*=`, comentarios `#`); nunca `source`/`eval`; sin `shellcheck` instalado, las reglas de shell están en `maritornes-invariants`.
- Sin `git add/commit/push` ni cambio de rama.
- No añadir crates ni dependencias sin pedido explícito; documentación en español.
- Reportar solo comprobaciones realmente ejecutadas.
