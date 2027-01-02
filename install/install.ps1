#Requires -Version 7.0
<#
Maritornes one-command installer for Windows (PowerShell 7+).

State clearly on screen: Windows-native training-GPU support is NOT validated.
The repository publishes x86_64/aarch64 Linux GNU binaries only (see
docs/releases.md). Windows installs CLI/identity only; training requires a
supported Linux host (Rocky/RHEL 9 proven). When WSL2 works, this installer
offers to run install/install.sh inside WSL2 (same Linux release path).

Same flow as install.sh: prerequisite checks, GitHub Release download +
SHA256SUMS verification, install to $env:MARITORNES_HOME or ~/.local/bin,
config/consent (terms version owned here, file mode enforced where the
filesystem supports it), enrollment guidance, doctor, uninstall plan.
#>
[CmdletBinding()]
param(
  [string]$Version = '',
  [string]$Rollback = '',
  [string]$Target = '',
  [switch]$Yes,
  [switch]$AcceptTerms,
  [switch]$Doctor,
  [switch]$Uninstall,
  [switch]$Purge,
  [switch]$CliOnly,
  [int]$EnrollWait = 600,
  [switch]$Help
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$TermsVersion = '2027-01-02.1'
$ReleaseBase = if ($env:MARITORNES_RELEASE_URL) { $env:MARITORNES_RELEASE_URL } else { 'https://github.com/eduardez/Maritornes/releases/download' }
$LatestApi = if ($env:MARITORNES_RELEASE_API) { $env:MARITORNES_RELEASE_API } else { 'https://api.github.com/repos/eduardez/Maritornes/releases/latest' }
$DefaultServerUrl = 'https://nodes.cervanteslabs.com/api/v1'
$AgentVersion = '4.0.19'
$MaxMemoryMb = 8192
$PidsLimit = 512
$MaxCpus = 0

if ($Help) {
  @'
Uso: install.ps1 [opciones]
  -Version vX.Y.Z     Instalar versión concreta (por defecto: última estable)
  -Rollback vX.Y.Z    Instalar versión anterior conservando identidad/consentimiento
  -Target TARGET      Forzar target Linux (x86_64|aarch64)-unknown-linux-(gnu|musl)
  -Yes                No interactivo (requiere -AcceptTerms si falta consentimiento vigente)
  -AcceptTerms        Acepta explícitamente las condiciones (solo con -Yes)
  -Doctor             Diagnosticar instalación incompleta
  -Uninstall          Plan de baja y retirada del binario
  -Purge              Con -Uninstall: borrar también config/consentimiento/estado
  -CliOnly            Solo CLI/identidad (Windows no es plataforma de entrenamiento GPU)
  -EnrollWait N       Segundos esperando aprobación admin tras enroll (defecto 600)
  -Help               Esta ayuda
'@ | Write-Host
  exit 0
}

function Die([string]$msg) { Write-Error "error: $msg"; exit 1 }
function Warn([string]$msg) { Write-Warning "aviso: $msg" }
function Note([string]$msg) { Write-Host $msg }

if ($AcceptTerms -and -not $Yes) { Die '-AcceptTerms solo es válido junto con -Yes' }
if ($Purge -and -not $Uninstall) { Die '-Purge solo es válido con -Uninstall' }
if ($Version -and $Rollback) { Die 'usa -Version o -Rollback, no ambos' }
if ($Version -and $Version -notmatch '^v[0-9A-Za-z._-]+$') { Die "tag inválido: $Version (esperado vX.Y.Z)" }
if ($Rollback -and $Rollback -notmatch '^v[0-9A-Za-z._-]+$') { Die "tag de rollback inválido: $Rollback (esperado vX.Y.Z)" }
if ($Target -and $Target -notmatch '^(x86_64|aarch64)-unknown-linux-(gnu|musl)$') { Die "target inválido: $Target" }
if ($EnrollWait -lt 0) { Die '-EnrollWait debe ser >= 0' }

$HomeDir = if ($env:HOME) { $env:HOME } else { $env:USERPROFILE }
$BinDir = if ($env:MARITORNES_HOME) { $env:MARITORNES_HOME } else { Join-Path $HomeDir '.local\bin' }
$ConfigDir = if ($env:XDG_CONFIG_HOME) { Join-Path $env:XDG_CONFIG_HOME 'maritornes' } elseif ($env:APPDATA) { Join-Path $env:APPDATA 'maritornes' } else { Join-Path $HomeDir '.config\maritornes' }
$StateDir = if ($env:XDG_STATE_HOME) { Join-Path $env:XDG_STATE_HOME 'maritornes' } elseif ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'maritornes' } else { Join-Path $HomeDir '.local\state\maritornes' }
$Bin = Join-Path $BinDir 'maritornes'
$ConfigFile = Join-Path $ConfigDir 'config.toml'
$ConsentFile = Join-Path $ConfigDir 'consent.json'
$ClearMlConf = Join-Path $ConfigDir 'clearml.conf'
$ServerUrl = if ($env:MARITORNES_SERVER_URL) { $env:MARITORNES_SERVER_URL } else { $DefaultServerUrl }
$OwnerDiscord = if ($env:MARITORNES_OWNER_DISCORD) { $env:MARITORNES_OWNER_DISCORD } else { '' }

if ($ServerUrl -notmatch '^https?://[A-Za-z0-9._:-]+(/[A-Za-z0-9._/-]*)?$') { Die "MARITORNES_SERVER_URL inválida: $ServerUrl" }
if ($OwnerDiscord -and $OwnerDiscord -notmatch '^[0-9]{5,25}$') { Die 'MARITORNES_OWNER_DISCORD debe ser un ID numérico de Discord' }

$IsWindowsPlatform = $true
if ($PSVersionTable.Platform -and $PSVersionTable.Platform -ne 'Win32NT') { $IsWindowsPlatform = $false }

function Show-WindowsNotice {
  Note 'AVISO IMPORTANTE: el soporte Windows-native para entrenamiento GPU NO está validado.'
  Note 'El repositorio publica binarios Linux x86_64/aarch64 GNU/musl (docs/releases.md).'
  Note 'En Windows solo se instala CLI/identidad; el entrenamiento requiere un host Linux soportado (Rocky/RHEL 9 probado).'
}

function Has-Wsl2 {
  if (-not $IsWindowsPlatform) { return $false }
  if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) { return $false }
  try {
    $out = & wsl.exe -l -q 2>$null
    $names = @($out | Where-Object { $_ -and $_.ToString().Trim() -ne '' })
    return ($LASTEXITCODE -eq 0 -and $names.Count -gt 0)
  } catch { return $false }
}

function Invoke-WslInstaller {
  $scriptPath = Join-Path $PSScriptRoot 'install.sh'
  if (-not (Test-Path $scriptPath)) { Die "no se encuentra install.sh junto a install.ps1: $scriptPath" }
  $wslPath = (& wsl.exe wslpath -a $scriptPath) 2>$null
  if (-not $wslPath) { Die 'no se pudo resolver la ruta de install.sh en WSL2 (wslpath falló)' }
  $argsList = @('bash', $wslPath)
  if ($Version) { $argsList += @('--version', $Version) }
  if ($Rollback) { $argsList += @('--rollback', $Rollback) }
  if ($Target) { $argsList += @('--target', $Target) }
  if ($Yes) { $argsList += '--yes' }
  if ($AcceptTerms) { $argsList += '--accept-terms' }
  if ($Doctor) { $argsList += '--doctor' }
  if ($Uninstall) { $argsList += '--uninstall' }
  if ($Purge) { $argsList += '--purge' }
  $argsList += @('--enroll-wait', "$EnrollWait")
  Note "Ejecutando el instalador Linux dentro de WSL2: $wslPath"
  & wsl.exe @argsList
  exit $LASTEXITCODE
}

function Get-FileMode([string]$path) {
  try {
    if ($IsWindowsPlatform) {
      $acl = Get-Acl $path
      $others = $acl.Access | Where-Object { $_.IdentityReference -notmatch 'OWNER RIGHTS|NT AUTHORITY|BUILTIN|Admin|SYSTEM' -and $_.FileSystemRights -match 'Read' }
      if ($others) { return 'broad' }
      return 'private'
    }
    return (stat -c %a $path)
  } catch { return '?' }
}

function Set-PrivateFile([string]$path) {
  if ($IsWindowsPlatform) {
    try {
      $acl = Get-Acl $path
      $acl.SetAccessRuleProtection($true, $false)
      $me = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
      $rule = New-Object System.Security.AccessControl.FileSystemAccessRule($me, 'FullControl', 'Allow')
      $acl.SetAccessRule($rule)
      Set-Acl $path $acl
    } catch { Warn "no se pudo restringir ACL de $path (revisa permisos manualmente)" }
  } else {
    & chmod 600 $path 2>$null
  }
}

function Set-PrivateDir([string]$path) {
  if ($IsWindowsPlatform) {
    try {
      $acl = Get-Acl $path
      $acl.SetAccessRuleProtection($true, $false)
      $me = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
      $rule = New-Object System.Security.AccessControl.FileSystemAccessRule($me, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow')
      $acl.SetAccessRule($rule)
      Set-Acl $path $acl
    } catch { Warn "no se pudo restringir ACL de $path" }
  } else {
    & chmod 700 $path 2>$null
  }
}

function Test-CurrentConsent([string]$path) {
  if (-not (Test-Path $path)) { return $false }
  try {
    $obj = Get-Content -Raw $path | ConvertFrom-Json
    return ($obj.terms_version -eq $TermsVersion -and $obj.accepted -eq $true)
  } catch { return $false }
}

function Confirm-Prompt([string]$text) {
  $answer = Read-Host "$text [y/N]"
  return ($answer -match '^[yY]$')
}

# --------------------------------------------------------------- OS / platform
if (-not $IsWindowsPlatform) {
  # On Linux/macOS with pwsh: delegate to install.sh for identical behavior.
  $sh = Join-Path $PSScriptRoot 'install.sh'
  if (Test-Path $sh) {
    $argsList = @($sh)
    if ($Version) { $argsList += @('--version', $Version) }
    if ($Rollback) { $argsList += @('--rollback', $Rollback) }
    if ($Target) { $argsList += @('--target', $Target) }
    if ($Yes) { $argsList += '--yes' }
    if ($AcceptTerms) { $argsList += '--accept-terms' }
    if ($Doctor) { $argsList += '--doctor' }
    if ($Uninstall) { $argsList += '--uninstall' }
    if ($Purge) { $argsList += '--purge' }
    $argsList += @('--enroll-wait', "$EnrollWait")
    & bash @argsList
    exit $LASTEXITCODE
  }
  Die 'plataforma no Windows y install.sh no está junto a install.ps1'
}

Show-WindowsNotice

# Windows: training requires a supported Linux host.

if (-not $CliOnly -and -not $Doctor -and -not $Uninstall) {
  Note ''
  if (Has-Wsl2) {
    Note 'Se detectó WSL2 con una distribución Linux. WSL2 es la vía soportada para ejecutar el nodo de entrenamiento Linux (usa el mismo release GitHub x86_64/aarch64 GNU/musl y install/install.sh).'
    if ($Yes -or (Confirm-Prompt '¿Ejecutar el instalador Linux dentro de WSL2?')) {
      Invoke-WslInstaller
    }
    Note 'Sin WSL2: se continúa con instalación CLI/identidad en Windows (sin entrenamiento GPU).'
  } else {
    Note 'WSL2 no disponible o sin distribución Linux instalada.'
    Note 'Instalar WSL2 (PowerShell admin): wsl --install -d Ubuntu   # luego: wsl -e bash ./install/install.sh'
    Note 'Alternativa: host Linux soportado (Rocky/RHEL 9) para entrenamiento GPU.'
    Note 'Ahora: instalación CLI/identidad en Windows; el nodo de entrenamiento NO se activa aquí.'
  }
}

# ------------------------------------------------------------- doctor mode
if ($Doctor) {
  $failures = 0
  function Report-Ok([string]$m) { Write-Host "[ok] $m" }
  function Report-Fail([string]$m) { Write-Host "[FAIL] $m"; $script:failures++ }
  function Report-Info([string]$m) { Write-Host "[info] $m" }
  Note 'Doctor de instalación Maritornes (Windows CLI/identidad)'
  if (Test-Path $Bin) { Report-Ok "binario presente: $Bin" } else { Report-Fail "binario ausente: $Bin — re-ejecuta install.ps1" }
  if (Test-Path $ConfigDir) { Report-Ok "directorio config: $ConfigDir (modo $(Get-FileMode $ConfigDir))" } else { Report-Fail "falta directorio config: $ConfigDir" }
  if (Test-Path $ConfigFile) { Report-Ok "config.toml: $ConfigFile (modo $(Get-FileMode $ConfigFile))" } else { Report-Fail "falta config.toml: $ConfigFile" }
  if (Test-Path $ConsentFile) {
    if (Test-CurrentConsent $ConsentFile) { Report-Ok "consentimiento vigente ($TermsVersion)" } else { Report-Fail "consentimiento ausente/desactualizado para términos $TermsVersion" }
  } else { Report-Fail "falta consentimiento: $ConsentFile" }
  if ($failures -gt 0) { Note "Resultado: $failures problema(s) detectado(s)."; exit 1 }
  Note 'Resultado: instalación CLI/identidad completa y sana.'
  exit 0
}

# ---------------------------------------------------------- uninstall mode
if ($Uninstall) {
  Note 'Plan de desinstalación de Maritornes (Windows CLI/identidad):'
  Note "  - eliminar binario: $Bin"
  if ($Purge) {
    Note "  - -Purge: borrar $ConfigDir y $StateDir (config, consentimiento, estado; en Windows no hay identidad de nodo activa)"
  } else {
    Note "  - conservar $ConfigDir y $StateDir (usar -Purge para borrarlos)"
  }
  if (-not $Yes) {
    if (-not (Confirm-Prompt '¿Desinstalar Maritornes según este plan?')) { Note 'Desinstalación cancelada; nada modificado.'; exit 1 }
  }
  if (Test-Path $Bin) { Remove-Item -Force $Bin }
  if ($Purge) {
    if ($ConfigDir -and (Split-Path -Leaf $ConfigDir) -eq 'maritornes') { Remove-Item -Recurse -Force $ConfigDir -ErrorAction SilentlyContinue }
    if ($StateDir -and (Split-Path -Leaf $StateDir) -eq 'maritornes') { Remove-Item -Recurse -Force $StateDir -ErrorAction SilentlyContinue }
    Note 'Binario, config, consentimiento y estado eliminados.'
  } else {
    Note 'Binario retirado. Config, consentimiento y estado conservados.'
  }
  exit 0
}

# -------------------------------------------------------------- consent state
$ConsentCurrent = Test-CurrentConsent $ConsentFile
$FreshConsent = $false

function Show-Terms {
  Note "Condiciones de contribucion a CervantesLabs (terminos $TermsVersion) — Windows CLI/identidad"
  Note '1. Finalidad: CervantesLabs es una plataforma de investigacion comunitaria; Ventero valida y encola en ClearML y tu host aporta computo GPU para trabajos autorizados.'
  Note '2. Recursos GPU compartidos: en Windows NO se comparte GPU ni se ejecuta entrenamiento (no validado). Si ejecutas el instalador Linux en WSL2/host Linux, se aplican alli los recursos y limites configurados.'
  Note "3. Disponibilidad y limites: nodo en PAUSA hasta aprobacion admin + doctor + resume; memoria ${MaxMemoryMb} MiB, PIDs $PidsLimit, CPU $MaxCpus (0 = sin cuota); ventana por defecto sin restriccion; pausa local y drain prevalecen siempre."
  Note '4. Consumo de energia/recursos: una GPU NVIDIA bajo carga ~50-250 W segun modelo; en Windows este instalador no inicia cargas GPU.'
  Note '5. Que sale de tu maquina (cuando el nodo corre en Linux): hostname, inventario GPU (UUID, modelo, VRAM, driver), heartbeat/estado local, estado del agente ClearML y resultados de tareas en ClearML; NO sale tu clave privada, ni credenciales ClearML, ni datos personales mas alla de la identidad Discord del propietario.'
  Note '6. Trabajos autorizados: solo trabajos de investigacion autorizados por Ventero en la cola ClearML del nodo.'
  Note '7. Pausa, revocacion y baja: `maritornes pause` (inmediato y persistente), `maritornes stop --now`, `maritornes uninstall --confirm`, o `install.ps1 -Uninstall [-Purge]`. La revocacion local prevalece siempre.'
}

if (-not $ConsentCurrent) {
  $FreshConsent = $true
  if ($Yes) {
    if (-not $AcceptTerms) { Die 'modo no interactivo (-Yes) requiere consentimiento vigente o -AcceptTerms explícito; sin él no se instala nada' }
    Show-Terms
    Note 'Aceptación explícita registrada (-Yes -AcceptTerms).'
  } else {
    Show-Terms
    Note ''
    if (-not (Confirm-Prompt '¿Aceptas contribuir con los recursos seleccionados a CervantesLabs bajo estas condiciones?')) {
      Write-Error 'No aceptado. No se han iniciado servicios ni compartido recursos.'
      exit 1
    }
  }
} else {
  Note "Consentimiento vigente (terminos $TermsVersion) en $ConsentFile; no se solicita de nuevo."
}

# -------------------------------------------------------- prerequisite checks
if (-not (Get-Command Invoke-WebRequest -ErrorAction SilentlyContinue)) { Die 'falta Invoke-WebRequest (PowerShell 7+ requerido)' }
if (-not $env:MARITORNES_RELEASE_URL) {
  Note 'Prerrequisito: descarga desde GitHub Releases requiere acceso HTTPS; sha256 mediante .NET SHA256.'
}
if (-not $Yes -and -not $Doctor) {
  # Windows-native GPU observation is informational only; never enables training.
  if (Get-Command nvidia-smi -ErrorAction SilentlyContinue) {
    try {
      $uuids = & nvidia-smi --query-gpu=uuid --format=csv,noheader 2>$null | Where-Object { $_ -match '^GPU-' }
      if (-not $uuids) { Warn 'nvidia-smi presente sin GPUs visibles (se continúa; Windows no es plataforma de entrenamiento)' }
    } catch { Warn 'nvidia-smi falló (se continúa; Windows no es plataforma de entrenamiento)' }
  } else {
    Warn 'nvidia-smi no encontrado (se continúa; Windows no es plataforma de entrenamiento)'
  }
}

$NodeName = ($env:COMPUTERNAME | ForEach-Object { $_.ToLower() }) -replace '[^a-z0-9.-]', ''
if (-not $NodeName) { $NodeName = 'node' }
$Queue = "gpu-$NodeName"
$HostPart = ($ServerUrl -replace '^https?://', '') -replace '/.*$', '' -replace ':.*$', ''
if ($HostPart -like 'nodes.*') { $BaseDomain = $HostPart.Substring(6) } else { $BaseDomain = $HostPart }
$ClearMlApiServer = if ($env:CLEARML_API_SERVER) { $env:CLEARML_API_SERVER } else { "https://clearml-api.$BaseDomain" }
$ClearMlWebServer = if ($env:CLEARML_WEB_SERVER) { $env:CLEARML_WEB_SERVER } else { "https://clearml-app.$BaseDomain" }
$ClearMlFilesServer = if ($env:CLEARML_FILES_SERVER) { $env:CLEARML_FILES_SERVER } else { "https://clearml-files.$BaseDomain" }

# ------------------------------------------------------ resolve + download
$Work = Join-Path ([System.IO.Path]::GetTempPath()) ("maritornes-install-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $Work | Out-Null
try {
  function Save-Release([string]$url, [string]$out) {
    $local = $null
    if ($url -match '^file://(.+)$') { $local = $Matches[1] }
    elseif ($url -notmatch '^https?://') { $local = $url }
    if ($local) {
      if (-not (Test-Path $local)) { Die "falta archivo local de release: $local" }
      Copy-Item -Force $local $out
      return
    }
    Invoke-WebRequest -Uri $url -OutFile $out -MaximumRedirection 5
  }

  $Tag = if ($Rollback) { $Rollback } elseif ($Version) { $Version } else { '' }
  if (-not $Tag) {
    $apiOut = Join-Path $Work 'release.json'
    try { Save-Release $LatestApi $apiOut } catch { Die "no se pudo consultar la última release en $LatestApi; usa -Version vX.Y.Z" }
    $rel = Get-Content -Raw $apiOut | ConvertFrom-Json
    $Tag = $rel.tag_name
    if (-not $Tag -or $Tag -notmatch '^v[0-9A-Za-z._-]+$') { Die 'la API no devolvió un tag estable válido; usa -Version vX.Y.Z' }
    Note "Última release estable: $Tag"
  }

  $arch = $env:PROCESSOR_ARCHITECTURE
  if ($arch -eq 'AMD64' -or $arch -eq 'x86_64') { $Candidates = @('x86_64-unknown-linux-gnu', 'x86_64-unknown-linux-musl') }
  elseif ($arch -eq 'ARM64' -or $arch -eq 'aarch64') { $Candidates = @('aarch64-unknown-linux-gnu', 'aarch64-unknown-linux-musl') }
  else { Die "arquitectura no soportada: $arch (se publican x86_64 y aarch64 Linux)" }
  if ($Target) { $Candidates = @($Target) }

  $sumsPath = Join-Path $Work 'SHA256SUMS'
  try { Save-Release "$ReleaseBase/$Tag/SHA256SUMS" $sumsPath } catch { Die "no se pudo descargar SHA256SUMS de $Tag en $ReleaseBase/$Tag" }

  $Selected = ''
  foreach ($candidate in $Candidates) {
    $asset = "maritornes-$Tag-$candidate.tar.gz"
    if (Select-String -Path $sumsPath -Pattern ("\s" + [regex]::Escape($asset) + '$') -Quiet) { $Selected = $candidate; break }
  }
  if (-not $Selected) {
    $available = (Get-Content $sumsPath | ForEach-Object { ($_ -split '\s+')[1] }) -join ' '
    Die "no hay artefacto Linux para $arch en $Tag; publicados: $available"
  }
  if ($Selected -ne $Candidates[0]) {
    Warn "artefacto preferido $($Candidates[0]) no publicado en $Tag; usando $Selected (musl estático: sin dlopen/NVML; ver docs/releases.md)"
  }
  $Target = $Selected
  $Asset = "maritornes-$Tag-$Target.tar.gz"
  $AssetPath = Join-Path $Work $Asset
  try { Save-Release "$ReleaseBase/$Tag/$Asset" $AssetPath } catch { Die "no se pudo descargar $Asset" }
  $expectedLine = Get-Content $sumsPath | Where-Object { ($_ -split '\s+')[1] -eq $Asset } | Select-Object -First 1
  $Expected = ($expectedLine -split '\s+')[0]
  if ($Expected -notmatch '^[0-9a-f]{64}$') { Die "SHA256SUMS no contiene un digest SHA-256 válido para $Asset" }
  $Actual = (Get-FileHash -Algorithm SHA256 -Path $AssetPath).Hash.ToLowerInvariant()
  if ($Actual -ne $Expected) { Die "SHA-256 no coincide para $Asset (esperado $Expected, calculado $Actual); se rechaza la instalación" }
  Note "SHA-256 verificado: $Asset"

  $releaseDir = "maritornes-$Tag-$Target"
  $extractDir = Join-Path $Work 'extract'
  New-Item -ItemType Directory -Path $extractDir | Out-Null
  tar -xzf $AssetPath -C $extractDir "$releaseDir/maritornes"
  if ($LASTEXITCODE -ne 0) { Die "no se pudo extraer el binario de $Asset (requiere tar)" }
  $ExtractedBin = Join-Path $extractDir "$releaseDir/maritornes"
  if (-not (Test-Path $ExtractedBin)) { Die "el tarball no contiene $releaseDir/maritornes" }

  # ------------------------------------------------------------- install binary
  New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
  Copy-Item -Force $ExtractedBin $Bin
  Note "Binario (Linux) instalado en $Bin — solo para uso en host/WSL2 Linux."
  if ($IsWindowsPlatform) {
    Note "Windows NO ejecuta este binario directamente (es ELF Linux). No hay soporte Windows-native de entrenamiento."
    Note "Para ejecutarlo: dentro de WSL2 (bash) o en un host Linux soportado, con la misma release."
  }

  # ------------------------------------------------------------- config + consent
  New-Item -ItemType Directory -Force -Path $ConfigDir | Out-Null
  Set-PrivateDir $ConfigDir
  New-Item -ItemType Directory -Force -Path $StateDir | Out-Null
  Set-PrivateDir $StateDir

  if (-not (Test-Path $ConfigFile)) {
    $config = @"
# Maritornes config — generated by install.ps1 (terms $TermsVersion)
# Windows CLI/identidad only: entrenamiento GPU requiere host Linux soportado.
server_url = "$ServerUrl"
node_name = "$NodeName"
state_dir = "$($StateDir -replace '\\','/')"

[policy]
timezone = "UTC"
windows = []
max_observation_age_secs = 120

[clearml]
enabled = false
queue = "$Queue"
gpu_uuid = ""
agent_version = "$AgentVersion"
image_ref = "nvidia/cuda:12.6.3-cudnn-runtime-ubuntu20.04@sha256:d725ef37f6fcdd569b652e7a6432f9b050ff71fa1f858946ea9b705704b1581a"
max_memory_mb = $MaxMemoryMb
pids_limit = $PidsLimit
max_cpus = $MaxCpus
"@
    Set-Content -Path $ConfigFile -Value $config -NoNewline -Encoding utf8
    Set-PrivateFile $ConfigFile
    Note "Configuración creada: $ConfigFile"
  } else {
    Note "Configuración existente conservada: $ConfigFile"
  }

  if ($FreshConsent) {
    $acceptedAt = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    $ownerJson = if ($OwnerDiscord) { "`"$OwnerDiscord`"" } else { 'null' }
    $consent = @"
{
  "schema": "maritornes.consent.v1",
  "terms_version": "$TermsVersion",
  "accepted": true,
  "accepted_at": "$acceptedAt",
  "scope": "windows-cli-identity-only",
  "owner_discord_id": $ownerJson,
  "resources": {
    "gpu_uuid": null,
    "gpu_uuids": [],
    "max_memory_mb": $MaxMemoryMb,
    "max_cpus": $MaxCpus,
    "pids_limit": $PidsLimit,
    "queue": "$Queue"
  },
  "platform": {
    "os": "Windows",
    "arch": "$arch",
    "target": "$Target",
    "release": "$Tag",
    "training_gpu_validated": false
  },
  "revocation": "maritornes pause (host Linux) / maritornes uninstall --confirm / install.ps1 -Uninstall -Purge"
}
"@
    Set-Content -Path $ConsentFile -Value $consent -NoNewline -Encoding utf8
    Set-PrivateFile $ConsentFile
    Note "Consentimiento registrado: $ConsentFile (términos $TermsVersion)"
  }

  # ----------------------------------------------- ClearML config (paused)
  if (-not (Test-Path $ClearMlConf)) {
    $clearml = @"
# Generado por install.ps1 (0600/ACL privada): endpoints de Ventero/ClearML.
# NO hay credenciales reales aqui. En un host Linux/WSL2 exporta
# CLEARML_ACCESS_KEY y CLEARML_SECRET_KEY y ejecuta: maritornes install
# El nodo permanece en PAUSA hasta entonces; Windows no ejecuta cargas GPU.
api {
    api_server: "$ClearMlApiServer"
    web_server: "$ClearMlWebServer"
    files_server: "$ClearMlFilesServer"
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
"@
    Set-Content -Path $ClearMlConf -Value $clearml -NoNewline -Encoding utf8
    Set-PrivateFile $ClearMlConf
  }
  Note "clearml.conf preparado (PAUSA; sin credenciales reales): $ClearMlConf"

  Note ''
  Note 'Instalación CLI/identidad Maritornes completada (Windows):'
  Note "  binario Linux: $Bin (usar en host Linux/WSL2)"
  Note "  configuración: $ConfigFile"
  Note "  consentimiento: $ConsentFile"
  Note '  estado del nodo: PAUSA (no hay participación GPU en Windows)'
  Note 'Enrolamiento (solo en host Linux/WSL2):'
  Note '  maritornes enroll --wait 600   # muestra código; aprobación admin pendiente'
  Note '  maritornes doctor && maritornes resume'
  Note 'Baja: install.ps1 -Uninstall [-Purge]'
} finally {
  if (Test-Path $Work) { Remove-Item -Recurse -Force $Work -ErrorAction SilentlyContinue }
}
