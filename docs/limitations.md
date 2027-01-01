# Limitaciones y aceptación física pendiente

## Alcance actual

- Arquitectura corregida: ClearML es el único scheduler/gestor de colas y
  asignador; Maritornes solo instala, configura y supervisa `clearml-agent` como
  subproceso y respeta consentimiento/disponibilidad/límites locales. Ya **no**
  hay scheduler, ofertas, leases, claims ni ejecutor de contenedores propio en
  Maritornes.
- Ventero valida la PR, crea y encola la tarea en ClearML, consulta su estado y
  publica resultados en GitHub/Discord.
- Verificado **offline** (sin GPU, sin red, sin ClearML real): compilación,
  tests de política/estado/transporte/identidad/CLI, parser `.env`, validación
  de GPU del modo legado, socket de control local y supervisión con subproceso
  `clearml-agent` falso.
- **Verificado físicamente** (Israfel, ClearML Server real, 2027-01-01):
  instalación del venv fijado `clearml-agent==4.0.19`, `clearml.conf` privado
  regenerado, arranque del daemon contra ClearML real, ejecución de contenedor
  GPU con Podman rootless + CDI (`--device nvidia.com/gpu=<uuid>`), `--cap-drop=ALL`,
  `--security-opt=no-new-privileges`, `--tmpfs /work`, `--userns=keep-id`,
  `--memory`/`--pids-limit`, parada y reanudación, y dos runs reales
  (V-1187/V-1188) sin duplicados: una tarea ClearML por intento.
  El contenedor gestionado por ClearML **conserva red** (la necesita para
  hablar con la API ClearML) y no lleva `--network=none` ni `--read-only`;
  el aislamiento total (`--network=none --read-only --cap-drop=ALL`, sin
  credenciales) solo se validó en el control CUDA directo fuera de ClearML
  (`cuda-proof-pr2.py`, `evidence/cuda.json`).
- El shim `docker`→Podman inyecta `-l io.maritornes.owner=<sha256>` (token
  determinista por config: cola + GPU UUID + digest de imagen) **antes** del
  image positional. `stop`/`pause`/`crash`/`stop --now` limpian solo contenedores
  con ese label exacto (`podman ps -a --filter label=…` + `rm --force` por ID);
  el arranque bloquea si la limpieza de orphans falla. Nunca se tocan
  contenedores ajenos.
- La procedencia del workload (`GIT_SHA`, `IMAGE_DIGEST`) se inyecta en tiempo
  de ejecución vía `extra_docker_arguments` del `clearml.conf` generado
  (`code_revision` en `config.toml`); no se hornea en la imagen (un digest
  propio no es conocido en tiempo de build).

## Prueba final física requerida (distinguir real vs simulada)

Real, en Israfel con ClearML Server y Ventero reales:

1. PR de prueba → Ventero la valida → crea y encola tarea en cola ClearML del
   nodo → resultado visible en Ventero (y luego GitHub/Discord).
2. `clearml-agent` gestionado por Maritornes consume la cola y ejecuta en
   Israfel; comprobar que la GPU asignada coincide con `clearml.gpu_uuid` y que
   el contenedor usa Podman rootless + CDI, no Docker privilegiado ni host
   desnudo.
3. `pause`/`drain`/`stop --now` paran el subproceso; `resume` no reanuda fuera
   de ventana/política; reinicios y caídas del agente se recuperan.
4. Ausencia de trabajos duplicados (ClearML una sola tarea/asignación) y
   trazabilidad en logs sin secretos.

## Salvedades conocidas

- `clearml-agent 4.0.19` con `--podman` no invoca Podman directamente: usa un
  shim privado `docker`→`/usr/bin/podman` en PATH privado; no se usa el Docker
  del sistema. Comportamiento sujeto a la versión fijada.
- No arrancar `clearml-agent` supervisado y el modo legado
  (`provision-gpu-worker.sh`) a la vez en la misma GPU.
- La observación GPU obligatoria es local y con timeout; hardware sin GPU
  visible queda bloqueado (fail-closed).
- `agent_bin` vacío deriva `venv/bin/clearml-agent`; tests requieren override
  explícito.
- Fuera de alcance: gestor de colas/scheduler alternativo, ejecución remota de
  trabajos en la nube, multi-nodo coordinado desde Maritornes.
