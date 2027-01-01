# 2027-01-01 — refresco de documentación desde código local

## Hecho

- `README.md` reescrito con la superficie actual: módulos Rust, 16 tests, CI,
  scripts manuales de aceptación, comandos `enroll`/`doctor`/`resume`/`run` y
  enlaces a la documentación nueva; modo legado ClearML conservado.
- Nuevo `docs/architecture.md`: mapa de módulos, configuración y estado local,
  tablas SQLite, orden y razones de `policy::evaluate`/`validate_obligation`,
  argumentos exactos de `PodmanRuntime::create_args`, endpoints de Ventero,
  control local y socket Unix, doctor/inventario, spool y cobertura de tests.
- Nuevo `docs/limitations.md`: aceptación física pendiente (Israfel, Ventero
  real, ClearML, Cloudflare/Helm/Terraform) y límites actuales del agente
  (workdir no creado en `claim_once`, `summary` = checkpoint local, finish
  local-only, forma legacy de eventos, stdout no capturado al spool, doctor sin
  UUID concedidos, uninstall con ruta por defecto).
- `CHANGELOG.md`, `docs/agents.md` y `AGENTS.md` actualizados con enlaces y
  entrada fechada. Sin cambios en `rust/`, `provision-gpu-worker.sh` ni tests.

## Verificación (ejecutada antes de editar docs y rehecha tras el último cambio)

- `cargo fmt --check` OK.
- `cargo clippy --all-targets -- -D warnings` OK.
- `cargo test --locked`: 16 tests (3 lib + 9 policy + 4 state) OK.
- `cargo doc --no-deps` OK.
- `bash tests/provision-test.sh`: 11/11 OK.
- `bash -n provision-gpu-worker.sh` OK.

## Límites

Sin commit/push ni efectos externos. La aceptación física sigue pendiente.
