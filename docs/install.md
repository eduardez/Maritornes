# Instalación de Maritornes (instalador de un comando)

`install/install.sh` (Linux, Bash 4+) e `install/install.ps1` (PowerShell 7+,
Windows) instalan un nodo comunitario Maritornes desde una release publicada
(`.github/workflows/release.yml`), verifican `SHA256SUMS`, crean la
configuración local, recogen el **consentimiento integrado** y guían el
enrolamiento. Sin root y sin auto-actualización.

Plataformas:
- **Linux** (`x86_64`/`aarch64`, GNU por defecto; musl si es el único
  publicado): nodo de entrenamiento GPU. Probado en Rocky/RHEL 9; otras
  distros con glibc compatible (ver `docs/releases.md`).
- **macOS** (`--cli-only`): solo CLI/identidad desde un binario compilado en
  local. **macOS no es plataforma de entrenamiento GPU**; el instalador lo
  indica y no instala nodo ni comparte GPU.
- **Windows** (`install.ps1`): **el soporte Windows-native de entrenamiento
  GPU no está validado**. El repo publica binarios Linux; en Windows solo se
  instala CLI/identidad (el binario ELF queda para ejecutarse en un host Linux
  soportado o en WSL2). Si hay WSL2 con una distro Linux, el instalador ofrece
  ejecutar `install/install.sh` dentro de WSL2 (misma release GitHub). No se
  fabrica soporte nativo.

## Un comando

```bash
curl -fsSL https://raw.githubusercontent.com/eduardez/Maritornes/main/install/install.sh | bash
```

Instalación no interactiva/automatizada (exige consentimiento explícito):

```bash
curl -fsSL .../install.sh | bash -s -- --yes --accept-terms
# o con versión fijada:
curl -fsSL .../install.sh | bash -s -- --version v0.2.0 --yes --accept-terms
```

Dentro de un checkout:

```bash
bash install/install.sh                       # última release estable
bash install/install.sh --version v0.2.0
```

Windows (PowerShell 7+):

```powershell
./install/install.ps1                         # detecta WSL2 o instala CLI/identidad
./install/install.ps1 -Version v0.2.0 -Yes -AcceptTerms
```

## Qué hace el instalador

1. Detecta OS/arquitectura (`uname -s`/`uname -m`); rechaza no soportados
   (macOS solo `--cli-only`, avisando que no es plataforma de entrenamiento GPU).
2. Comprueba prerrequisitos: `bash` 4+, `curl` o `wget`, `sha256sum`, `tar`,
   `awk`; avisa (y continúa) si faltan `podman` o driver NVIDIA; `doctor`
   rehace las comprobaciones profundas. No requiere root; si un paso necesitara
   elevación, imprime el comando exacto y no lo ejecuta.
3. Resuelve la release estable vía GitHub API (`--version vX.Y.Z` la fija),
   elige el target Linux de la arquitectura (`x86_64`/`aarch64` GNU, musl como
   fallback con aviso) y descarga tarball + `SHA256SUMS` desde Releases.
4. Verifica SHA-256 contra `SHA256SUMS`; si no coincide, **rechaza**.
5. Instala el binario en `~/.local/bin/maritornes` (`MARITORNES_HOME` lo
   cambia). Crea `~/.config/maritornes` (0700), `config.toml` (0600) y la
   unidad systemd de usuario (detenida). No toca claves de identidad.
6. Ejecuta el flujo de consentimiento integrado (abajo). Con consentimiento
   vigente no vuelve a preguntar.
7. Reporta las GPUs NVIDIA detectadas (`nvidia-smi`, UUIDs); no exige que
   pasen para completar la instalación (`doctor` hace las comprobaciones duras).
8. Prepara `clearml.conf` (0600) con los endpoints de ClearML servidos por
   Ventero/infra (`https://clearml-api.<dominio>`, `clearml-app.<dominio>`,
   `clearml-files.<dominio>`, derivados de `MARITORNES_SERVER_URL`). Las
   credenciales reales (`CLEARML_ACCESS_KEY`/`CLEARML_SECRET_KEY`) se leen del
   entorno y se escriben al ejecutar `maritornes install`; el instalador no
   inventa credenciales. Si el entorno no las trae, deja `clearml.conf` con
   placeholders `REPLACE_WITH_CLEARML_*` (0600) y el nodo en **PAUSA**.
   `maritornes install` crea el venv fijado (`clearml-agent==4.0.19`) y el shim
   `docker`→Podman del supervisor. **El nodo queda en pausa.**
9. Ejecuta `maritornes enroll --wait N` (`--enroll-wait`, defecto 600): muestra
   el código de enrolamiento y que la **aprobación del administrador está
   pendiente**. Si no se aprueba a tiempo, el nodo permanece **PAUSADO** y se
   imprimen los comandos para completar (`maritornes enroll`, `doctor`, `resume`,
   `systemctl --user enable --now maritornes.service`).
10. Auto-arranque solo tras aprobación **y** consentimiento nuevo **y**
    `doctor` sano (y `clearml.conf` con credenciales reales): llama a
    `maritornes resume` y habilita la unidad de usuario. Siempre respeta la
    política local.

## Consentimiento integrado

`install.sh`/`install.ps1` muestran en texto numerado: finalidad de
CervantesLabs; recursos GPU compartidos (UUIDs seleccionados); política de
disponibilidad y límites configurados; estimación de consumo de energía y
recursos; qué información sale de la máquina (hostname, inventario GPU,
heartbeat; **sin datos personales más allá de la identidad Discord del
propietario**); ejecución de cargas de investigación autorizadas; y cómo
pausar/revocar/desinstalar.

Después preguntan exactamente (por defecto **N**):

```
¿Aceptas contribuir con los recursos seleccionados a CervantesLabs bajo estas condiciones? [y/N]
```

Cualquier respuesta distinta de `y`/`Y` aborta con **cero servicios iniciados y
cero recursos compartidos**. Al aceptar, se registra localmente
`~/.config/maritornes/consent.json` (0600):

```json
{
  "schema": "maritornes.consent.v1",
  "terms_version": "2027-01-02.1",
  "accepted": true,
  "accepted_at": "2027-01-02T00:00:00Z",
  "scope": "linux-gpu-node",
  "owner_discord_id": null,
  "resources": {
    "gpu_uuid": "GPU-...",
    "gpu_uuids": ["GPU-..."],
    "visible_gpu_uuids": ["GPU-..."],
    "max_memory_mb": 8192,
    "max_cpus": 0,
    "pids_limit": 512,
    "queue": "gpu-<hostname>"
  },
  "platform": { "os": "Linux", "arch": "x86_64", "target": "x86_64-unknown-linux-gnu", "release": "v0.2.0" },
  "revocation": "maritornes pause (inmediato y persistente) / maritornes uninstall --confirm / install.sh --uninstall --purge"
}
```

**Nota de compatibilidad (binario actual)**: el binario Maritornes no lee
`consent.json`; trata la pausa/consentimiento de forma binaria con el flag
`clearml_paused` en `state.db` (por defecto **PAUSADO**; `pause` lo fija y
prevalece sobre cualquier instrucción remota; `resume` solo lo quita tras
aprobación local). El campo `terms_version` lo posee y versiona el instalador
(`TERMS_VERSION` en `install.sh`/`install.ps1`). Subida sustancial de
condiciones = subir `TERMS_VERSION`; entonces el instalador exige consentimiento
fresco. Camino de actualización futuro: si el binario incorpora lectura de
`consent.json`, reutilizará este mismo esquema (`schema`, `terms_version`,
`accepted`, `resources`, `platform`).

### Términos canónicos (texto mostrado por ambos instaladores)

```
Condiciones de contribucion a CervantesLabs (terminos <TERMS_VERSION>)

1. Finalidad: CervantesLabs es una plataforma de investigacion comunitaria.
   Ventero valida las solicitudes y las encola en ClearML; tu nodo aporta
   capacidad de computo GPU para ejecutar esos trabajos de investigacion
   autorizados.
2. Recursos GPU compartidos: <UUIDs de GPU detectadas o "ninguna GPU ...">.
   Cada trabajo se ejecuta en contenedor rootless (Podman + CDI) aislado con
   --cap-drop=ALL y --no-new-privileges; la GPU se asigna por UUID.
3. Disponibilidad y limites: el nodo arranca EN PAUSA y solo participa tras
   aprobacion de un administrador de Ventero y `maritornes resume`.
   Limites configurados: memoria <max_memory_mb> MiB, PIDs <pids_limit>,
   CPU <max_cpus> (0 = sin cuota); ventana horaria: sin restriccion por
   defecto; pausa local y drain prevalecen siempre sobre cualquier
   instruccion remota.
4. Consumo de energia/recursos: una GPU NVIDIA bajo carga consume
   aproximadamente 50-250 W segun modelo; <limite de potencia o "potencia
   variable">. El instalador no puede medir tu consumo exacto; los trabajos
   estan acotados por los limites anteriores.
5. Que sale de tu maquina: nombre de host, inventario de GPU (UUID, modelo,
   VRAM, version de driver), estado local/heartbeat, estado del agente
   ClearML y resultados de tareas en ClearML. NO sale tu clave privada, ni
   credenciales ClearML, ni datos personales mas alla de la identidad Discord
   del propietario.
6. Trabajos autorizados: solo se ejecutaran trabajos de investigacion
   autorizados por Ventero en la cola ClearML "<queue>".
7. Pausa, revocacion y baja: `maritornes pause` (inmediato y persistente),
   `maritornes stop --now`, `maritornes uninstall --confirm`, o
   `install.sh --uninstall [--purge]`. La revocacion local prevalece siempre
   sobre cualquier instruccion remota.
```

`install.ps1` imprime el equivalente en inglés/es (mismo contenido,
adaptado a Windows CLI/identidad, indicando que en Windows no se ejecuta
entrenamiento GPU) y registra `scope: "windows-cli-identity-only"` con
`training_gpu_validated: false`.

## Actualización, rollback y baja

- **Actualizar**: re-ejecutar el instalador (misma versión o nueva). Con
  consentimiento vigente no se pide de nuevo. Las claves de identidad
  (`~/.local/state/maritornes/identity/key.pem` y metadatos) **nunca** las toca
  el instalador: no se re-enrola si existe identidad. Una actualización
  ordinaria **no reanuda** un nodo en pausa ni altera `consent.json`.
- **Rollback**: `install/install.sh --rollback vX.Y.Z` instala el binario
  anterior (misma verificación SHA-256), conservando identidad y
  consentimiento; el nodo queda en pausa.
- **Baja**: `install/install.sh --uninstall` muestra el plan (incluye la salida
  de `maritornes uninstall --confirm`), retira la unidad y el binario y
  conserva config/consentimiento/identidad. `--purge` ejecuta
  `maritornes uninstall --confirm` y borra `~/.config/maritornes` y
  `~/.local/state/maritornes` (solo rutas reconocidas de Maritornes).
  Revocación inmediata en caliente: `maritornes pause` (prevalece siempre).
- **Modo no interactivo**: `--yes --accept-terms` (sin consentimiento vigente,
  `--accept-terms` es obligatorio; si falta, no se instala nada). `--accept-terms`
  sin `--yes` es error.
- **`--doctor`**: diagnostica instalaciones incompletas: binario ausente,
  permisos incorrectos (`~/.config/maritornes` 0700, `config.toml`/
  `consent.json`/`clearml.conf` 0600, `identity/key.pem` 0600), config o
  consentimiento ausente/desactualizado, `clearml.conf` con placeholders,
  agente ClearML huérfano (`clearml-agent.pid` vivo sin unidad activa) y
  `maritornes doctor` profundo.

## Variables de entorno

| variable | uso |
|---|---|
| `MARITORNES_RELEASE_URL` | base de releases (defecto `https://github.com/eduardez/Maritornes/releases/download`); acepta directorio/ruta local para pruebas |
| `MARITORNES_RELEASE_API` | URL JSON de última release (defecto `https://api.github.com/repos/eduardez/Maritornes/releases/latest`) |
| `MARITORNES_HOME` | directorio del binario (defecto `~/.local/bin`) |
| `MARITORNES_SERVER_URL` | `server_url` de `config.toml` (defecto `https://nodes.cervanteslabs.com/api/v1`); de aquí se derivan los endpoints ClearML |
| `MARITORNES_GPU_UUID` | fuerza el UUID de GPU cedida |
| `MARITORNES_OWNER_DISCORD` | ID numérico de Discord del propietario (se registra en `consent.json`) |
| `MARITORNES_ENROLL_WAIT` | segundos de espera de aprobación (defecto 600) |
| `CLEARML_ACCESS_KEY`, `CLEARML_SECRET_KEY` | credenciales del nodo; si están presentes el instalador ejecuta `maritornes install` |
| `CLEARML_API_SERVER`, `CLEARML_WEB_SERVER`, `CLEARML_FILES_SERVER` | overrides de endpoints |

## Verificación local sin GPU ni red

```bash
bash -n install/install.sh
bash tests/install-test.sh          # release local falsa + stub maritornes
```

El job `installers` de CI ejecuta `shellcheck install/install.sh`, el parseo
de `install.ps1` con `pwsh` (si está en el runner; si no, validación estática)
y `bash tests/install-test.sh` dentro de un contenedor `ubuntu:latest` con una
release local falsa (`MARITORNES_RELEASE_URL`) en modo `--yes --accept-terms`.
