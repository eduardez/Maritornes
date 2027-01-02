#!/usr/bin/env bash
# Maritornes one-command installer (Linux; macOS only for CLI/identity).
#
# Installs a verified GitHub Release binary (SHA256SUMS), prepares config,
# runs the integrated consent flow (terms versioned below), enrolls the node
# and leaves it locally PAUSED until admin approval + doctor + resume.
# Never requires root and never edits node identity keys.
set -euo pipefail
umask 077

TERMS_VERSION="2027-01-02.1"
RELEASE_BASE=${MARITORNES_RELEASE_URL:-https://github.com/eduardez/Maritornes/releases/download}
LATEST_API=${MARITORNES_RELEASE_API:-https://api.github.com/repos/eduardez/Maritornes/releases/latest}
DEFAULT_SERVER_URL="https://nodes.cervanteslabs.com/api/v1"
AGENT_VERSION="4.0.19"
DEFAULT_IMAGE="nvidia/cuda:12.6.3-cudnn-runtime-ubuntu20.04@sha256:d725ef37f6fcdd569b652e7a6432f9b050ff71fa1f858946ea9b705704b1581a"
MAX_MEMORY_MB=8192
PIDS_LIMIT=512
MAX_CPUS=0
MIN_BASH=4

MODE="install" # install | doctor | uninstall
VERSION=""
ROLLBACK_TAG=""
TARGET=""
YES=0
ACCEPT_TERMS=0
PURGE=0
CLI_ONLY=0
ENROLL_WAIT=${MARITORNES_ENROLL_WAIT:-600}

usage() {
  cat <<'USAGE'
Uso: install.sh [opciones]

Instalación / actualización:
  --version vX.Y.Z     Instalar una versión concreta (por defecto: última estable)
  --rollback vX.Y.Z    Instalar una versión anterior (conserva identidad y consentimiento)
  --target TARGET      Forzar target (x86_64|aarch64)-unknown-linux-(gnu|musl)
  --yes                No interactivo (requiere --accept-terms si falta consentimiento vigente)
  --accept-terms       Acepta explícitamente las condiciones (solo con --yes)
  --enroll-wait N      Segundos esperando aprobación admin tras `enroll` (defecto 600)
  --cli-only           macOS: instalar solo CLI/identidad desde MARITORNES_LOCAL_BINARY
Otras operaciones:
  --doctor             Diagnosticar instalación incompleta (binario, permisos, config, agente huérfano)
  --uninstall          Mostrar plan de baja y retirar el binario (conserva config/identidad)
  --purge              Con --uninstall: borrar también config, consentimiento, estado e identidad
  --yes                Confirmación no interactiva para --uninstall
  -h, --help           Esta ayuda

Variables: MARITORNES_RELEASE_URL (base de releases), MARITORNES_SERVER_URL,
MARITORNES_HOME (directorio del binario, defecto ~/.local/bin),
MARITORNES_GPU_UUID, MARITORNES_OWNER_DISCORD, CLEARML_ACCESS_KEY/SECRET_KEY,
CLEARML_API_SERVER/CLEARML_WEB_SERVER/CLEARML_FILES_SERVER.
USAGE
}

# Interactive prompts read the controlling terminal unless a piped stdin was
# provided on purpose (test harness / CI). Never hang waiting for /dev/tty.
tty_input() {
  [ -t 0 ] || return 1
  return 0
}

die() { printf 'error: %s\n' "$*" >&2; exit 1; }
warn() { printf 'aviso: %s\n' "$*" >&2; }
note() { printf '%s\n' "$*"; }

while [[ $# -gt 0 ]]; do
  case $1 in
    --version)
      [[ $# -ge 2 ]] || die "--version requiere un tag (vX.Y.Z)"
      VERSION=$2; shift 2 ;;
    --rollback)
      [[ $# -ge 2 ]] || die "--rollback requiere un tag (vX.Y.Z)"
      ROLLBACK_TAG=$2; shift 2 ;;
    --target)
      [[ $# -ge 2 ]] || die "--target requiere un valor"
      TARGET=$2; shift 2 ;;
    --yes) YES=1; shift ;;
    --accept-terms) ACCEPT_TERMS=1; shift ;;
    --purge) PURGE=1; shift ;;
    --cli-only) CLI_ONLY=1; shift ;;
    --enroll-wait)
      [[ $# -ge 2 ]] || die "--enroll-wait requiere segundos"
      ENROLL_WAIT=$2; shift 2 ;;
    --doctor) MODE="doctor"; shift ;;
    --uninstall) MODE="uninstall"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; die "opción desconocida: $1" ;;
  esac
done

BIN_DIR=${MARITORNES_HOME:-$HOME/.local/bin}
CONFIG_DIR=${XDG_CONFIG_HOME:-$HOME/.config}/maritornes
STATE_DIR=${XDG_STATE_HOME:-$HOME/.local/state}/maritornes
UNIT_DIR=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
CONFIG_FILE=$CONFIG_DIR/config.toml
CONSENT_FILE=$CONFIG_DIR/consent.json
CLEARML_CONF=$CONFIG_DIR/clearml.conf
UNIT_FILE=$UNIT_DIR/maritornes.service
BIN=$BIN_DIR/maritornes
SERVER_URL=${MARITORNES_SERVER_URL:-$DEFAULT_SERVER_URL}
OWNER_DISCORD=${MARITORNES_OWNER_DISCORD:-}

[[ $BIN_DIR =~ ^/[a-zA-Z0-9_./-]+$ ]] || die "ruta de binario no soportada: $BIN_DIR"
[[ $CONFIG_DIR =~ ^/[a-zA-Z0-9_./-]+$ ]] || die "ruta de config no soportada: $CONFIG_DIR"
[[ $STATE_DIR =~ ^/[a-zA-Z0-9_./-]+$ ]] || die "ruta de estado no soportada: $STATE_DIR"
[[ $SERVER_URL =~ ^https?://[A-Za-z0-9._:-]+(/[A-Za-z0-9._/-]*)?$ ]] || die "MARITORNES_SERVER_URL inválida: $SERVER_URL"
[[ $ENROLL_WAIT =~ ^[0-9]+$ ]] || die "--enroll-wait debe ser numérico"

if [[ -n $VERSION && ! $VERSION =~ ^v[0-9A-Za-z._-]+$ ]]; then
  die "tag inválido: $VERSION (esperado vX.Y.Z)"
fi
if [[ -n $ROLLBACK_TAG && ! $ROLLBACK_TAG =~ ^v[0-9A-Za-z._-]+$ ]]; then
  die "tag de rollback inválido: $ROLLBACK_TAG (esperado vX.Y.Z)"
fi
if [[ -n $TARGET && ! $TARGET =~ ^(x86_64|aarch64)-unknown-linux-(gnu|musl)$ ]]; then
  die "target inválido: $TARGET"
fi
if [[ $ACCEPT_TERMS == 1 && $YES != 1 ]]; then
  die "--accept-terms solo es válido junto con --yes"
fi
if [[ $PURGE == 1 && $MODE != "uninstall" ]]; then
  die "--purge solo es válido con --uninstall"
fi
if [[ $CLI_ONLY == 1 && $(uname -s 2>/dev/null || printf unknown) != "Darwin" ]]; then
  die "--cli-only solo aplica en macOS (en Linux usa la instalación normal de nodo)"
fi
if [[ -n $OWNER_DISCORD && ! $OWNER_DISCORD =~ ^[0-9]{5,25}$ ]]; then
  die "MARITORNES_OWNER_DISCORD debe ser un ID numérico de Discord"
fi

WORK=""
cleanup() { [[ -z $WORK ]] || rm -rf -- "$WORK"; }
trap cleanup EXIT

fetch() { # fetch URL OUT (supports local file:// or absolute dir override for MARITORNES_RELEASE_URL)
  local url=$1 out=$2 local_path
  case $url in
    file://*) local_path=${url#file://} ;;
    /*) local_path=$url ;;
    *) local_path="" ;;
  esac
  if [[ -n $local_path ]]; then
    [[ -f $local_path ]] || { echo "missing local release file: $local_path" >&2; return 1; }
    cp -- "$local_path" "$out"
    return 0
  fi
  if [[ $FETCH == curl ]]; then
    if [[ $url == https://* ]]; then
      curl -fsSL --proto '=https' --proto-redir '=https' -o "$out" "$url"
    else
      curl -fsSL -o "$out" "$url"
    fi
  else
    wget -q -O "$out" "$url"
  fi
}

is_current_consent() {
  local f=$1
  [[ -f $f ]] || return 1
  grep -Fq "\"terms_version\": \"$TERMS_VERSION\"" "$f" || return 1
  grep -Eq '"accepted"[[:space:]]*:[[:space:]]*true' "$f" || return 1
}

file_mode() { stat -c %a "$1" 2>/dev/null || stat -f %Lp "$1" 2>/dev/null || printf '?'; }

confirm_prompt() { # confirm_prompt TEXT
  local text=$1 answer=""
  if tty_input && [[ -r /dev/tty ]]; then
    printf '%s [y/N] ' "$text" >/dev/tty
    IFS= read -r answer </dev/tty || answer=""
  else
    printf '%s [y/N] ' "$text"
    IFS= read -r answer || answer=""
  fi
  case $answer in y|Y) return 0 ;; *) return 1 ;; esac
}

# ---------------------------------------------------------------- doctor mode
run_doctor_mode() {
  local failures=0
  report_ok() { printf '[ok] %s\n' "$*"; }
  report_fail() { printf '[FAIL] %s\n' "$*"; failures=$((failures + 1)); }
  report_info() { printf '[info] %s\n' "$*"; }

  note "Doctor de instalación Maritornes"
  if [[ -x $BIN ]]; then report_ok "binario ejecutable: $BIN"; else report_fail "binario ausente o no ejecutable: $BIN — re-ejecuta install.sh"; fi

  if [[ -d $CONFIG_DIR ]]; then
    local mode
    mode=$(file_mode "$CONFIG_DIR")
    if [[ $mode == 700 ]]; then report_ok "directorio config 0700: $CONFIG_DIR"; else report_fail "permisos $mode en $CONFIG_DIR (esperado 0700) — fix: chmod 700 $CONFIG_DIR"; fi
  else
    report_fail "falta directorio config: $CONFIG_DIR — re-ejecuta install.sh"
  fi

  if [[ -f $CONFIG_FILE ]]; then
    local cmode
    cmode=$(file_mode "$CONFIG_FILE")
    if [[ $cmode == 600 ]]; then report_ok "config.toml 0600: $CONFIG_FILE"; else report_fail "permisos $cmode en $CONFIG_FILE (esperado 0600) — fix: chmod 600 $CONFIG_FILE"; fi
  else
    report_fail "falta config.toml: $CONFIG_FILE — re-ejecuta install.sh"
  fi

  if [[ -f $CONSENT_FILE ]]; then
    local smode
    smode=$(file_mode "$CONSENT_FILE")
    if [[ $smode != 600 ]]; then report_fail "permisos $smode en $CONSENT_FILE (esperado 0600) — fix: chmod 600 $CONSENT_FILE"; fi
    if grep -Eq '"accepted"[[:space:]]*:[[:space:]]*true' "$CONSENT_FILE"; then report_ok "consentimiento aceptado: $CONSENT_FILE"; else report_fail "consent.json no marca accepted=true: $CONSENT_FILE"; fi
    if is_current_consent "$CONSENT_FILE"; then
      report_ok "consentimiento vigente (términos $TERMS_VERSION)"
    else
      report_fail "consentimiento ausente o desactualizado para términos $TERMS_VERSION — re-ejecuta install.sh para consentir de nuevo"
    fi
  else
    report_fail "falta consentimiento: $CONSENT_FILE — re-ejecuta install.sh"
  fi

  if [[ -f $CLEARML_CONF ]]; then
    local clmode
    clmode=$(file_mode "$CLEARML_CONF")
    if [[ $clmode == 600 ]]; then report_ok "clearml.conf 0600: $CLEARML_CONF"; else report_fail "permisos $clmode en $CLEARML_CONF (esperado 0600) — fix: chmod 600 $CLEARML_CONF"; fi
    if grep -Fq 'REPLACE_WITH_CLEARML_' "$CLEARML_CONF"; then
      report_fail "clearml.conf contiene credenciales placeholder — exporta CLEARML_ACCESS_KEY/CLEARML_SECRET_KEY y ejecuta: $BIN --config $CONFIG_FILE install"
    fi
  else
    report_fail "falta clearml.conf: $CLEARML_CONF — re-ejecuta install.sh"
  fi

  if [[ -f $STATE_DIR/identity/key.pem ]]; then
    local kmode
    kmode=$(file_mode "$STATE_DIR/identity/key.pem")
    if [[ $kmode == 600 ]]; then report_ok "identidad local 0600: $STATE_DIR/identity/key.pem"; else report_fail "permisos $kmode en $STATE_DIR/identity/key.pem (esperado 0600) — fix: chmod 600 $STATE_DIR/identity/key.pem"; fi
  else
    report_info "sin identidad local todavía (pendiente de \`enroll\`): $STATE_DIR/identity/key.pem"
  fi

  # Orphaned agent: ClearML Agent pidfile alive without a healthy paused state or active unit.
  local pidfile=$STATE_DIR/clearml-agent.pid
  if [[ -f $pidfile ]]; then
    local apid
    apid=$(tr -cd '0-9' <"$pidfile")
    if [[ -n $apid ]] && kill -0 "$apid" 2>/dev/null; then
      local unit_active=0
      if command -v systemctl >/dev/null 2>&1 && [[ $(systemctl --user is-active maritornes.service 2>/dev/null || true) == "active" ]]; then
        unit_active=1
      fi
      if [[ $unit_active == 0 ]]; then
        report_fail "agente ClearML huérfano (pid $apid sin supervisor activo) — fix: kill $apid o \`$BIN --config $CONFIG_FILE stop --now\`"
      else
        report_ok "agente ClearML supervisado (pid $apid)"
      fi
    else
      report_info "pidfile residual sin proceso vivo: $pidfile"
    fi
  fi

  if [[ -x $BIN ]]; then
    local out
    out=$("$BIN" --config "$CONFIG_FILE" doctor 2>&1 || true)
    if [[ -n $out ]]; then
      printf '%s\n' "$out"
      if grep -Fq 'healthy: false' <<<"$out" || grep -Fq '[FAIL]' <<<"$out"; then
        report_fail "doctor profundo de Maritornes reporta fallos (ver arriba)"
      fi
    fi
  fi

  if [[ $failures -gt 0 ]]; then
    note "Resultado: $failures problema(s) detectado(s)."
    exit 1
  fi
  note "Resultado: instalación completa y sana."
  exit 0
}

# ------------------------------------------------------------ uninstall mode
run_uninstall_mode() {
  validate_purge_dirs() {
    [[ $CONFIG_DIR == */maritornes && $STATE_DIR == */maritornes ]] || die "rutas de config/estado no reconocidas como de Maritornes; se rechaza el borrado"
    [[ $CONFIG_DIR != "$HOME" && $STATE_DIR != "$HOME" ]] || die "rutas de config/estado apuntan a HOME; se rechaza el borrado"
  }

  note "Plan de desinstalación de Maritornes:"
  if [[ -x $BIN && -f $CONFIG_FILE ]]; then
    note "Plan de \`maritornes uninstall --confirm\`:"
    "$BIN" --config "$CONFIG_FILE" uninstall 2>&1 || warn "no se pudo obtener el plan de \`maritornes uninstall --confirm\`"
  else
    note "  (binario o config ausentes; plan de referencia de maritornes uninstall --confirm)"
    note "  eliminaría: $STATE_DIR/state.db, $STATE_DIR/identity/ (clave y metadatos) y socket local"
    note "  conservaría: datos de Ventero, venv/config ClearML"
  fi
  note "Acciones del instalador:"
  note "  - detener/deshabilitar unidad systemd de usuario si existe y retirar $UNIT_FILE"
  note "  - eliminar binario: $BIN"
  if [[ $PURGE == 1 ]]; then
    validate_purge_dirs
    note "  - --purge: ejecutar \`maritornes uninstall --confirm\` y borrar $CONFIG_DIR (config, consentimiento, clearml.conf) y $STATE_DIR (estado e identidad)"
  else
    note "  - conservar config/identidad/consentimiento ($CONFIG_DIR, $STATE_DIR); usar --purge para borrarlos"
  fi

  if [[ $YES != 1 ]]; then
    confirm_prompt "¿Desinstalar Maritornes según este plan?" || { note "Desinstalación cancelada; nada modificado."; exit 1; }
  fi

  if [[ $PURGE == 1 && -x $BIN && -f $CONFIG_FILE ]]; then
    "$BIN" --config "$CONFIG_FILE" uninstall --confirm || warn "maritornes uninstall --confirm falló; se continúa con la retirada de archivos"
  fi

  if command -v systemctl >/dev/null 2>&1; then
    systemctl --user disable --now maritornes.service >/dev/null 2>&1 || true
  fi
  if [[ -f $UNIT_FILE ]]; then
    if grep -Fxq '# Managed by Maritornes install.sh' "$UNIT_FILE"; then
      rm -f -- "$UNIT_FILE"
      if command -v systemctl >/dev/null 2>&1; then systemctl --user daemon-reload >/dev/null 2>&1 || true; fi
    else
      warn "unidad systemd no gestionada por install.sh; se conserva: $UNIT_FILE"
    fi
  fi
  rm -f -- "$BIN"

  if [[ $PURGE == 1 ]]; then
    validate_purge_dirs
    rm -rf -- "$CONFIG_DIR" "$STATE_DIR"
    note "Binario, config, consentimiento, estado e identidad eliminados."
  else
    note "Binario retirado. Config, consentimiento, estado e identidad conservados."
    note "Para eliminar también estado/identidad (sin binario): borra $STATE_DIR (o reinstala y ejecuta \`maritornes uninstall --confirm\`)."
  fi
  exit 0
}

if [[ $MODE == "doctor" ]]; then
  run_doctor_mode
fi
if [[ $MODE == "uninstall" ]]; then
  run_uninstall_mode
fi

# ------------------------------------------------------------ OS / platform
OS_NAME=$(uname -s 2>/dev/null || printf unknown)
ARCH_NAME=$(uname -m 2>/dev/null || printf unknown)

case $OS_NAME in
  Linux) ;;
  Darwin)
    cat >&2 <<'MAC'
AVISO: macOS NO es una plataforma de entrenamiento GPU. Este instalador no
instala un nodo de entrenamiento en macOS, no publica binario macOS y no
comparte recursos GPU en macOS. Solo se permite una instalación CLI/identidad
(--cli-only) a partir de un binario compilado en local:
  cargo build --release --manifest-path rust/Cargo.toml
  MARITORNES_LOCAL_BINARY=rust/target/release/maritornes install/install.sh --cli-only
MAC
    if [[ $CLI_ONLY == 1 ]]; then
      src=${MARITORNES_LOCAL_BINARY:-}
      if [[ -z $src || ! -x $src ]]; then
        die "macOS CLI/identidad: pasa MARITORNES_LOCAL_BINARY=/ruta/maritornes (compilado en local con cargo; no hay binario macOS publicado)"
      fi
      mkdir -p "$BIN_DIR"
      local_tmp="$BIN_DIR/.maritornes.new.$$"
      install -m 0755 "$src" "$local_tmp"
      mv -f "$local_tmp" "$BIN"
      note "CLI/identidad instalados en $BIN. macOS no es plataforma de entrenamiento GPU: sin nodo, sin consentimiento de recursos, sin entrenamiento."
      exit 0
    fi
    die "macOS no soportado para nodo GPU; usa un host Linux soportado (ver docs/install.md)"
    ;;
  *)
    die "sistema operativo no soportado: $OS_NAME (se requiere Linux para nodo GPU)"
    ;;
esac

# --------------------------------------------------------------- prerequisites
if (( BASH_VERSINFO[0] < MIN_BASH )); then
  die "se requiere bash $MIN_BASH+ (actual ${BASH_VERSION})"
fi

FETCH=""
if command -v curl >/dev/null 2>&1; then
  FETCH=curl
elif command -v wget >/dev/null 2>&1; then
  FETCH=wget
else
  die "falta curl o wget (instalar uno de los dos)"
fi
command -v sha256sum >/dev/null 2>&1 || die "falta sha256sum (coreutils); necesario para verificar la release"
command -v tar >/dev/null 2>&1 || die "falta tar; necesario para extraer la release"
command -v awk >/dev/null 2>&1 || die "falta awk; necesario para leer SHA256SUMS"

if [[ $EUID -eq 0 ]]; then
  die "ejecuta el instalador como el usuario contribuidor, no como root (no se requiere root)"
fi

# Podman: warn and continue (doctor rechecks deeply).
PKG_HINT=""
if [[ -r /etc/os-release ]]; then
  os_id=$(sed -n 's/^ID=//p' /etc/os-release | head -n1 | tr -d '"')
  case $os_id in
    debian|ubuntu) PKG_HINT="sudo apt-get update && sudo apt-get install -y podman" ;;
    rhel|rocky|almalinux|centos|fedora) PKG_HINT="sudo dnf install -y podman" ;;
  esac
fi
if ! command -v podman >/dev/null 2>&1; then
  warn "podman no encontrado (se continúa; \`maritornes doctor\` lo comprueba)."
  if [[ -n $PKG_HINT ]]; then
    printf '  comando exacto si quieres instalarlo (requiere elevación; no se ejecuta automáticamente): %s\n' "$PKG_HINT"
  fi
fi

# GPU / driver: warn only. Report UUIDs; never required for install completion.
GPU_UUIDS=""
POWER_INFO="potencia variable segun modelo (no medible aqui)"
if command -v nvidia-smi >/dev/null 2>&1; then
  raw_uuids=$(nvidia-smi --query-gpu=uuid --format=csv,noheader 2>/dev/null || true)
  while IFS= read -r line; do
    line=${line%$'\r'}
    [[ $line =~ ^GPU-[0-9A-Za-z-]+$ ]] || continue
    if [[ -n $GPU_UUIDS ]]; then GPU_UUIDS="$GPU_UUIDS
$line"; else GPU_UUIDS=$line; fi
  done <<<"$raw_uuids"
  power_limit=$(nvidia-smi --query-gpu=power.limit --format=csv,noheader,nounits 2>/dev/null | head -n1 | tr -d ' ' || true)
  if [[ $power_limit =~ ^[0-9]+([.][0-9]+)?$ ]]; then
    POWER_INFO="limite configurado ${power_limit} W por GPU (nvidia-smi power.limit)"
  fi
  if [[ -n $GPU_UUIDS ]]; then
    note "GPU NVIDIA detectada(s):"
    printf '%s\n' "$GPU_UUIDS" | sed 's/^/  /'
  else
    warn "nvidia-smi presente pero sin GPUs visibles (se continúa; \`maritornes doctor\` fallará cerrado hasta detectar GPU)."
  fi
else
  warn "nvidia-smi no encontrado: driver NVIDIA no detectado (se continúa; nodo en pausa hasta instalar driver y revisar doctor)."
fi

CHOSEN_GPU=${MARITORNES_GPU_UUID:-}
if [[ -n $CHOSEN_GPU ]]; then
  [[ $CHOSEN_GPU =~ ^GPU-[0-9A-Za-z-]+$ ]] || die "MARITORNES_GPU_UUID inválido: $CHOSEN_GPU"
else
  CHOSEN_GPU=$(printf '%s\n' "$GPU_UUIDS" | sed -n '1p')
fi

NODE_NAME=$(hostname 2>/dev/null || cat /proc/sys/kernel/hostname 2>/dev/null || printf node)
NODE_NAME=$(printf '%s' "$NODE_NAME" | tr '[:upper:]' '[:lower:]' | tr -cd 'a-z0-9.-')
[[ -n $NODE_NAME ]] || NODE_NAME=node
QUEUE="gpu-$NODE_NAME"

TZ_VALUE="UTC"
if [[ -r /etc/timezone ]]; then
  tz_candidate=$(head -n1 /etc/timezone | tr -d '[:space:]')
  if [[ $tz_candidate =~ ^[A-Za-z0-9_+./-]+$ ]]; then TZ_VALUE=$tz_candidate; fi
fi

# Derived ClearML endpoints (Ventero/infra-provided hostnames; override via env).
HOST_PART=${SERVER_URL#*://}
HOST_PART=${HOST_PART%%/*}
HOST_PART=${HOST_PART%%:*}
if [[ $HOST_PART == nodes.* ]]; then BASE_DOMAIN=${HOST_PART#nodes.}; else BASE_DOMAIN=$HOST_PART; fi
CLEARML_API_SERVER=${CLEARML_API_SERVER:-https://clearml-api.$BASE_DOMAIN}
CLEARML_WEB_SERVER=${CLEARML_WEB_SERVER:-https://clearml-app.$BASE_DOMAIN}
CLEARML_FILES_SERVER=${CLEARML_FILES_SERVER:-https://clearml-files.$BASE_DOMAIN}

# -------------------------------------------------------------- consent state
HAD_CONFIG=0
[[ -f $CONFIG_FILE ]] && HAD_CONFIG=1
HAD_IDENTITY=0
[[ -f $STATE_DIR/identity/key.pem ]] && HAD_IDENTITY=1
CONSENT_CURRENT=0
FRESH_CONSENT=0
MODE_KIND="install"

# Rollback = instalar un binario anterior. Sigue el flujo de instalación (sin
# tocar config/consentimiento/identidad) y sustituye la versión, no se reanuda.
if [[ -n $ROLLBACK_TAG ]]; then
  MODE_KIND="rollback"
  if [[ -n $VERSION ]]; then die "usa --version o --rollback, no ambos"; fi
  [[ -f $CONFIG_FILE ]] || die "rollback: no hay instalación existente ($CONFIG_FILE); ejecuta una instalación normal"
fi

print_terms() {
  local gpu_line
  if [[ -n $GPU_UUIDS ]]; then
    gpu_line=$(printf '%s' "$GPU_UUIDS" | tr '\n' ' ')
  elif [[ -n $CHOSEN_GPU ]]; then
    gpu_line=$CHOSEN_GPU
  else
    gpu_line="ninguna GPU NVIDIA detectada todavia (el nodo permanece en pausa hasta configurar driver/GPU)"
  fi
  cat <<EOF
Condiciones de contribucion a CervantesLabs (terminos $TERMS_VERSION)

1. Finalidad: CervantesLabs es una plataforma de investigacion comunitaria.
   Ventero valida las solicitudes y las encola en ClearML; tu nodo aporta
   capacidad de computo GPU para ejecutar esos trabajos de investigacion
   autorizados.
2. Recursos GPU compartidos: $gpu_line
   Cada trabajo se ejecuta en contenedor rootless (Podman + CDI) aislado con
   --cap-drop=ALL y --no-new-privileges; la GPU se asigna por UUID.
3. Disponibilidad y limites: el nodo arranca EN PAUSA y solo participa tras
   aprobacion de un administrador de Ventero y \`maritornes resume\`.
   Limites configurados: memoria ${MAX_MEMORY_MB} MiB, PIDs ${PIDS_LIMIT},
   CPU ${MAX_CPUS} (0 = sin cuota); ventana horaria: sin restriccion por
   defecto; pausa local y drain prevalecen siempre sobre cualquier
   instruccion remota.
4. Consumo de energia/recursos: una GPU NVIDIA bajo carga consume
   aproximadamente 50-250 W segun modelo; $POWER_INFO. El instalador no
   puede medir tu consumo exacto; los trabajos estan acotados por los
   limites anteriores.
5. Que sale de tu maquina: nombre de host, inventario de GPU (UUID, modelo,
   VRAM, version de driver), estado local/heartbeat, estado del agente
   ClearML y resultados de tareas en ClearML. NO sale tu clave privada, ni
   credenciales ClearML, ni datos personales mas alla de la identidad Discord
   del propietario.
6. Trabajos autorizados: solo se ejecutaran trabajos de investigacion
   autorizados por Ventero en la cola ClearML "${QUEUE}".
7. Pausa, revocacion y baja: \`maritornes pause\` (inmediato y persistente),
   \`maritornes stop --now\`, \`maritornes uninstall --confirm\`, o
   \`install.sh --uninstall [--purge]\`. La revocacion local prevalece siempre
   sobre cualquier instruccion remota.
EOF
}

ask_consent() {
  print_terms
  printf '\n'
  local answer=""
  if tty_input && [[ -r /dev/tty ]]; then
    printf '¿Aceptas contribuir con los recursos seleccionados a CervantesLabs bajo estas condiciones? [y/N] ' >/dev/tty
    IFS= read -r answer </dev/tty || answer=""
  else
    printf '¿Aceptas contribuir con los recursos seleccionados a CervantesLabs bajo estas condiciones? [y/N] '
    IFS= read -r answer || answer=""
  fi
  case $answer in y|Y) return 0 ;; *) return 1 ;; esac
}

# Consent is required for install and rollback; valid current consent skips
# re-prompting. A terms_version bump forces fresh consent.
if [[ $MODE_KIND == "install" || $MODE_KIND == "rollback" ]]; then
  if is_current_consent "$CONSENT_FILE"; then
    CONSENT_CURRENT=1
    note "Consentimiento vigente (terminos $TERMS_VERSION) en $CONSENT_FILE; no se solicita de nuevo."
  else
    FRESH_CONSENT=1
    if [[ $YES == 1 ]]; then
      if [[ $ACCEPT_TERMS != 1 ]]; then
        die "modo no interactivo (--yes) requiere consentimiento vigente o --accept-terms explícito; sin él no se instala nada"
      fi
      print_terms
      note "Aceptación explícita registrada (--yes --accept-terms)."
    else
      if ! ask_consent; then
        printf 'No aceptado. No se han iniciado servicios ni compartido recursos.\n' >&2
        exit 1
      fi
    fi
  fi
fi

# -------------------------------------------------------- resolve + download
WORK=$(mktemp -d "${TMPDIR:-/tmp}/maritornes-install.XXXXXXXX")
TAG=${ROLLBACK_TAG:-$VERSION}
if [[ -z $TAG ]]; then
  fetch "$LATEST_API" "$WORK/release.json" || die "no se pudo consultar la última release en $LATEST_API; usa --version vX.Y.Z"
  TAG=$(grep -o '"tag_name"[[:space:]]*:[[:space:]]*"[^"]*"' "$WORK/release.json" | head -n1 | sed -E 's/.*"([^"]+)"$/\1/') || true
  [[ -n $TAG && $TAG =~ ^v[0-9A-Za-z._-]+$ ]] || die "la API no devolvió un tag estable válido; usa --version vX.Y.Z"
  note "Última release estable: $TAG"
fi

case $ARCH_NAME in
  x86_64|amd64) CANDIDATES=(x86_64-unknown-linux-gnu x86_64-unknown-linux-musl) ;;
  aarch64|arm64) CANDIDATES=(aarch64-unknown-linux-gnu aarch64-unknown-linux-musl) ;;
  *) die "arquitectura no soportada: $ARCH_NAME (se publican x86_64 y aarch64 Linux)" ;;
esac
if [[ -n $TARGET ]]; then
  CANDIDATES=("$TARGET")
fi

fetch "$RELEASE_BASE/$TAG/SHA256SUMS" "$WORK/SHA256SUMS" \
  || die "no se pudo descargar SHA256SUMS de $TAG en $RELEASE_BASE/$TAG"

SELECTED=""
for candidate in "${CANDIDATES[@]}"; do
  candidate_asset="maritornes-$TAG-$candidate.tar.gz"
  if awk -v f="$candidate_asset" '$2 == f {found=1} END {exit !found}' "$WORK/SHA256SUMS"; then
    SELECTED=$candidate
    break
  fi
done
if [[ -z $SELECTED ]]; then
  available=$(awk '{print $2}' "$WORK/SHA256SUMS" | tr '\n' ' ')
  die "no hay artefacto Linux para $ARCH_NAME en $TAG; publicados: $available"
fi
if [[ $SELECTED != "${CANDIDATES[0]}" ]]; then
  warn "artefacto preferido ${CANDIDATES[0]} no publicado en $TAG; usando $SELECTED (musl estático: sin dlopen/NVML; ver docs/releases.md)"
fi
TARGET=$SELECTED

ASSET="maritornes-$TAG-$TARGET.tar.gz"
fetch "$RELEASE_BASE/$TAG/$ASSET" "$WORK/$ASSET" || die "no se pudo descargar $ASSET"
EXPECTED=$(awk -v f="$ASSET" '$2 == f {print $1}' "$WORK/SHA256SUMS" | head -n1)
[[ $EXPECTED =~ ^[0-9a-f]{64}$ ]] || die "SHA256SUMS no contiene un digest SHA-256 válido para $ASSET"
ACTUAL=$(sha256sum "$WORK/$ASSET" | awk '{print $1}')
if [[ $ACTUAL != "$EXPECTED" ]]; then
  die "SHA-256 no coincide para $ASSET (esperado $EXPECTED, calculado $ACTUAL); se rechaza la instalación"
fi
note "SHA-256 verificado: $ASSET"

RELEASE_DIR="maritornes-$TAG-$TARGET"
tar -xzf "$WORK/$ASSET" -C "$WORK" "$RELEASE_DIR/maritornes" || die "no se pudo extraer el binario de $ASSET"
[[ -f $WORK/$RELEASE_DIR/maritornes ]] || die "el tarball no contiene $RELEASE_DIR/maritornes"

# ------------------------------------------------------------- install binary
mkdir -p "$BIN_DIR"
TMP_BIN="$BIN_DIR/.maritornes.new.$$"
install -m 0755 "$WORK/$RELEASE_DIR/maritornes" "$TMP_BIN"
mv -f "$TMP_BIN" "$BIN"
note "Binario instalado: $BIN (release $TAG, target $TARGET)"

# ------------------------------------------------------------- config + consent
mkdir -p "$CONFIG_DIR"
chmod 700 "$CONFIG_DIR"
mkdir -p "$STATE_DIR"
chmod 700 "$STATE_DIR"

write_config() {
  local clearml_enabled="false"
  [[ -n $CHOSEN_GPU ]] && clearml_enabled="true"
  local tmp="$CONFIG_FILE.tmp.$$"
  cat >"$tmp" <<EOF
# Maritornes config — generated by install.sh (terms $TERMS_VERSION)
# Revisa este archivo; \`maritornes doctor\` comprueba driver, Podman, CDI y limites.
server_url = "$SERVER_URL"
node_name = "$NODE_NAME"
state_dir = "$STATE_DIR"

[policy]
timezone = "$TZ_VALUE"
windows = []
max_observation_age_secs = 120

[clearml]
enabled = $clearml_enabled
queue = "$QUEUE"
gpu_uuid = "$CHOSEN_GPU"
agent_version = "$AGENT_VERSION"
image_ref = "$DEFAULT_IMAGE"
max_memory_mb = $MAX_MEMORY_MB
pids_limit = $PIDS_LIMIT
max_cpus = $MAX_CPUS
EOF
  chmod 600 "$tmp"
  mv -f "$tmp" "$CONFIG_FILE"
}

if [[ $HAD_CONFIG == 0 ]]; then
  write_config
  note "Configuración creada: $CONFIG_FILE (0600)"
else
  note "Configuración existente conservada: $CONFIG_FILE"
fi

write_consent() {
  local gpu_json=""
  local visible_json=""
  if [[ -n $CHOSEN_GPU ]]; then gpu_json="\"$CHOSEN_GPU\""; fi
  while IFS= read -r uuid; do
    [[ -n $uuid ]] || continue
    if [[ -n $visible_json ]]; then visible_json="$visible_json, \"$uuid\""; else visible_json="\"$uuid\""; fi
  done <<<"$GPU_UUIDS"
  local owner_json="null"
  if [[ -n $OWNER_DISCORD ]]; then owner_json="\"$OWNER_DISCORD\""; fi
  local accepted_at
  accepted_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  local tmp="$CONSENT_FILE.tmp.$$"
  cat >"$tmp" <<EOF
{
  "schema": "maritornes.consent.v1",
  "terms_version": "$TERMS_VERSION",
  "accepted": true,
  "accepted_at": "$accepted_at",
  "scope": "linux-gpu-node",
  "owner_discord_id": $owner_json,
  "resources": {
    "gpu_uuid": $(if [[ -n $CHOSEN_GPU ]]; then printf '"%s"' "$CHOSEN_GPU"; else printf 'null'; fi),
    "gpu_uuids": [${gpu_json}],
    "visible_gpu_uuids": [${visible_json}],
    "max_memory_mb": $MAX_MEMORY_MB,
    "max_cpus": $MAX_CPUS,
    "pids_limit": $PIDS_LIMIT,
    "queue": "$QUEUE"
  },
  "platform": {
    "os": "Linux",
    "arch": "$ARCH_NAME",
    "target": "$TARGET",
    "release": "$TAG"
  },
  "revocation": "maritornes pause (inmediato y persistente) / maritornes uninstall --confirm / install.sh --uninstall --purge"
}
EOF
  chmod 600 "$tmp"
  mv -f "$tmp" "$CONSENT_FILE"
  note "Consentimiento registrado: $CONSENT_FILE (0600, términos $TERMS_VERSION)"
}

if [[ $FRESH_CONSENT == 1 ]]; then
  write_consent
fi

# --------------------------------------------------------------- pause + unit
if ! "$BIN" --config "$CONFIG_FILE" pause; then
  die "no se pudo dejar el nodo en pausa; se aborta para no arrancar participación"
fi
note "Nodo en PAUSA local."

start_unit_if_possible() {
  if command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; then
    if systemctl --user enable --now maritornes.service; then
      note "Servicio de usuario habilitado: maritornes.service"
    else
      warn "no se pudo habilitar maritornes.service; ejecuta manualmente: systemctl --user enable --now maritornes.service"
    fi
  else
    note "Sin systemd de usuario en esta sesión. Para supervisión continua:"
    note "  systemctl --user enable --now maritornes.service"
    note "  (o ejecuta en segundo plano: $BIN --config $CONFIG_FILE run)"
  fi
}

write_unit() {
  mkdir -p "$UNIT_DIR"
  if [[ -e $UNIT_FILE ]] && ! grep -Fxq '# Managed by Maritornes install.sh' "$UNIT_FILE"; then
    warn "unidad systemd existente no gestionada por este instalador; no se sobrescribe: $UNIT_FILE"
    return 0
  fi
  cat >"$UNIT_FILE" <<UNIT
# Managed by Maritornes install.sh
[Unit]
Description=Maritornes ClearML Agent supervisor
After=network-online.target
[Service]
ExecStart=$BIN --config $CONFIG_FILE run
KillMode=control-group
TimeoutStopSec=15
Restart=on-failure
RestartSec=15
UMask=0077
[Install]
WantedBy=default.target
UNIT
  chmod 600 "$UNIT_FILE"
  if command -v systemctl >/dev/null 2>&1; then systemctl --user daemon-reload >/dev/null 2>&1 || true; fi
}
write_unit

# ----------------------------------------------------- supervised ClearML conf
if [[ -n ${CLEARML_ACCESS_KEY:-} && -n ${CLEARML_SECRET_KEY:-} ]]; then
  export CLEARML_API_SERVER CLEARML_WEB_SERVER CLEARML_FILES_SERVER
  if [[ -f $CLEARML_CONF ]] && grep -Fq 'REPLACE_WITH_CLEARML_' "$CLEARML_CONF"; then
    rm -f -- "$CLEARML_CONF"
  fi
  note "Preparando clearml-agent supervisado (venv fijado, clearml.conf 0600, shim docker->podman)..."
  if ! "$BIN" --config "$CONFIG_FILE" install --json; then
    die "maritornes install falló; el nodo permanece en PAUSA (revisa credenciales/red y repite el instalador)"
  fi
else
  if [[ ! -f $CLEARML_CONF ]]; then
    tmp="$CLEARML_CONF.tmp.$$"
    cat >"$tmp" <<EOF
# Generado por install.sh (0600): endpoints de Ventero/ClearML.
# NO hay credenciales reales aqui. Exporta CLEARML_ACCESS_KEY y CLEARML_SECRET_KEY
# y ejecuta: maritornes --config $CONFIG_FILE install
# Ese comando sobrescribe este archivo con clearml.conf real (0600).
# El nodo permanece en PAUSA hasta entonces.
api {
    api_server: "$CLEARML_API_SERVER"
    web_server: "$CLEARML_WEB_SERVER"
    files_server: "$CLEARML_FILES_SERVER"
    credentials {
        access_key: "REPLACE_WITH_CLEARML_ACCESS_KEY"
        secret_key: "REPLACE_WITH_CLEARML_SECRET_KEY"
    }
}
agent {
    disable_task_docker_override: true
    disable_ssh_mount: true
    disable_agent_update_check: true
}
EOF
    chmod 600 "$tmp"
    mv -f "$tmp" "$CLEARML_CONF"
  fi
  note "clearml.conf preparado con endpoints ($CLEARML_API_SERVER, $CLEARML_WEB_SERVER, $CLEARML_FILES_SERVER) y credenciales placeholder (0600)."
  note "Sin CLEARML_ACCESS_KEY/CLEARML_SECRET_KEY no se inventan credenciales; el nodo permanece en PAUSA."
  note "Tras exportar las credenciales del nodo: $BIN --config $CONFIG_FILE install"
fi

# ------------------------------------------------------------------- enroll
ENROLLED=$HAD_IDENTITY
if [[ $MODE_KIND == "rollback" ]]; then
  note "Rollback: binario anterior instalado; identidad, consentimiento y estado conservados; nodo en PAUSA (no se reanuda)."
elif [[ $HAD_IDENTITY == 1 ]]; then
  note "Identidad existente conservada ($STATE_DIR/identity/key.pem); no se re-enrola."
else
  note "Iniciando enrolamiento con Ventero (aprobación de administrador pendiente)..."
  if "$BIN" --config "$CONFIG_FILE" enroll --wait "$ENROLL_WAIT"; then
    ENROLLED=1
    note "Enrolamiento activado."
  else
    ENROLLED=0
    warn "Aprobación del administrador pendiente: el nodo permanece en PAUSA."
    printf '  Muestra el código de arriba al administrador (dashboard /enroll de Ventero).\n'
    printf '  Cuando apruebe, completa el alta:\n'
    printf '    %s --config %s enroll\n' "$BIN" "$CONFIG_FILE"
    printf '    %s --config %s doctor && %s --config %s resume\n' "$BIN" "$CONFIG_FILE" "$BIN" "$CONFIG_FILE"
    printf '    systemctl --user enable --now maritornes.service\n'
  fi
fi

# ------------------------------------- auto-start only on fresh acceptance
if [[ $MODE_KIND == "install" && $ENROLLED == 1 && $CONSENT_CURRENT == 0 ]]; then
  if [[ ! -f $CLEARML_CONF ]] || grep -Fq 'REPLACE_WITH_CLEARML_' "$CLEARML_CONF"; then
    warn "clearml.conf sin credenciales reales: el nodo permanece en PAUSA. Exporta CLEARML_ACCESS_KEY/CLEARML_SECRET_KEY, ejecuta \`$BIN --config $CONFIG_FILE install\` y luego doctor + resume."
  else
    note "Ejecutando doctor antes de reanudar..."
    doctor_out=$("$BIN" --config "$CONFIG_FILE" doctor 2>&1 || true)
    printf '%s\n' "$doctor_out"
    if grep -Fq 'healthy: false' <<<"$doctor_out" || grep -Fq '[FAIL]' <<<"$doctor_out"; then
      warn "doctor reporta fallos: el nodo permanece en PAUSA hasta corregir (luego: maritornes doctor && maritornes resume)."
    else
      if "$BIN" --config "$CONFIG_FILE" resume; then
        note "Participación reanudada tras aprobación y doctor sano (siempre respetando la política local)."
        start_unit_if_possible
      else
        warn "no se pudo reanudar; el nodo permanece en PAUSA. Ejecuta: $BIN --config $CONFIG_FILE resume"
      fi
    fi
  fi
elif [[ $MODE_KIND == "install" && $CONSENT_CURRENT == 1 ]]; then
  note "Actualización completada: consentimiento e identidad intactos; el nodo permanece en PAUSA (no se reanuda en una actualización)."
  note "Para reanudar manualmente: $BIN --config $CONFIG_FILE doctor && $BIN --config $CONFIG_FILE resume"
elif [[ $MODE_KIND == "rollback" ]]; then
  note "Rollback completado: nodo en PAUSA; identidad y consentimiento intactos."
fi

note ""
note "Instalación Maritornes completada (release $TAG):"
note "  binario:       $BIN"
note "  configuración: $CONFIG_FILE"
note "  consentimiento: $CONSENT_FILE"
note "  estado:        PAUSA local (por defecto)"
note "Comandos: maritornes status | doctor | availability | pause | resume | drain | stop --now | uninstall --confirm"
note "Revisa y controla la participación con \`maritornes pause\`; baja: \`install.sh --uninstall [--purge]\`."
