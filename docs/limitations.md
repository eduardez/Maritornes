# Limitaciones y límites verificados — Maritornes

Estado a 2027-01-01, derivado del código y de las comprobaciones locales
ejecutadas. Ningún punto de esta lista se ha validado contra infraestructura
real.

## No verificado / pendiente de aceptación física

- **Israfel**: sin acceso desde este entorno. Faltan corte de red real, prueba
  CUDA en contenedor rootless, CDI por UUID en el host, SELinux y reinicio.
  Scripts manuales en `scripts/acceptance-pr04.sh`, `acceptance-pr06.sh`,
  `acceptance-pr07.sh`; no se ejecutaron.
- **Ventero real**: sin E2E contra servidor desplegado. Los tests de Rust usan
  `MockRuntime`; el transporte no tiene tests de integración en este repo.
- **ClearML real**: el exportador/outbox vive en Ventero; aquí no se contacta
  ClearML. El modo legado (`provision-gpu-worker.sh`, Docker + agente ClearML)
  no se ejecutó en host; solo se probó su parser `.env` y validación GPU con
  `nvidia-smi` simulado.
- **Cloudflare/Helm/Terraform**: manifiestos y runbooks son solo documentación;
  no se aplicaron.
- **Podman rootless + CDI**: flags construidos y testeados estáticamente
  (`create_args`), nunca ejecutados en un host con GPU.
- **Despliegue comunitario**: sin instalación en colaboradores ni servicio
  systemd de usuario instalado.

## Límites funcionales actuales del agente

- `run` usa `state_dir/work/<attempt_id>` como directorio de resultados montado
  en `/work`; `claim_once` no crea ese directorio antes de `podman create`.
- `report_finish` envía `summary` = checkpoint local (JSON mínimo guardado al
  pedir `want_checkpoint`) y `hashes` SHA-256 de ficheros regulares; rechaza
  symlinks y ficheros especiales. No sube artefactos grandes ni implementa
  reanudación de entrenamiento desde checkpoint.
- Un rechazo fatal del servidor a `finish` (p. ej. 404/409) finaliza el intento
  solo en local y devuelve `local_only: true`; el servidor puede quedar con el
  intento en `UNCERTAIN` hasta reconciliación.
- `flush_events` envía `{"events": [...]}` (forma legacy aceptada por Ventero)
  en lotes de hasta 200 pendientes; no usa la forma `{batch, stream}` estricta.
- `metrics::parse_line` existe pero el bucle `run` no captura stdout del
  contenedor hacia el spool.
- `cli doctor` llama al chequeo con lista de UUID concedidos vacía; no contrasta
  concesiones contra inventario.
- `uninstall` antes de cargar `config.toml` usa el `state_dir` por defecto
  (`XDG_STATE_HOME`/`~/.local/state/maritornes`); con `--config` personalizado
  el `uninstall` sin él apunta al directorio por defecto.
- `stop --now` finaliza localmente con exit `-15`; no envía `finish` al servidor.
- `privacy` imprime una descripción estática de datos que salen/no salen de la
  máquina.
- Checkpoints locales en `meta` no se replican a Ventero (`/node/renew` no se
  consume).

## Reglas que siguen vigentes

- Sin secretos en Git ni logs: `.env` (600), `identity/key.pem` (600),
  redacción por huella/longitud.
- Nunca en el mismo dispositivo modo legado ClearML y modo Maritornes.
- Pausa local siempre prevalece; observación obligatoria ausente bloquea
  (fail-closed).
- Ningún camino usa Docker privilegiado ni `source`/`eval` en `.env`.
- Tests offline: sin GPU, Podman real, ClearML, Ventero, Discord ni red.

## Verificación ejecutada (2027-01-01, antes de editar docs)

- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`:
  sin avisos.
- `cargo test --locked`: 16 tests (3 lib + 9 policy + 4 state) OK.
- `cargo doc --no-deps`: OK.
- `bash tests/provision-test.sh`: 11/11 OK.
