# Releases y verificación

Las releases se publican desde `.github/workflows/release.yml` (tags `v*` o
`workflow_dispatch`), sin auto-update: el nodo nunca descarga ni instala una
versión nueva por su cuenta. Actualizar es siempre una acción manual local.

## Plataformas

| target | libc | notas |
|---|---|---|
| `x86_64-unknown-linux-gnu` | glibc | por defecto en `--from-release` |
| `aarch64-unknown-linux-gnu` | glibc | por defecto en `--from-release` |
| `x86_64-unknown-linux-musl` | musl estático | sin glibc; `dlopen` no disponible |
| `aarch64-unknown-linux-musl` | musl estático | sin glibc; `dlopen` no disponible |

`nvml-wrapper`/`nvml-wrapper-sys` cargan `libnvidia-ml.so` en runtime vía
`libloading` (`dlopen`), y un binario `musl` estático devuelve
`Dynamic loading not supported` en `dlopen`. Por eso el target recomendado es
GNU (glibc) en ambas arquitecturas: requiere el driver NVIDIA del host
(`libnvidia-ml.so`) y una glibc compatible (p. ej. Rocky 9). Los targets musl
se publican para hosts sin driver NVIDIA (`nvidia-smi` como fallback); en un
nodo GPU la inventory NVML fallará y usará `nvidia-smi`.

Los binarios se compilan con `cross` (contenedores con toolchain C para
`rusqlite` bundled y `ring`), no en hardware real. **Ninguna plataforma está
probada en hardware en CI**; el resultado es binario compilado y empaquetado,
no aceptación física.

## Tagging

1. Actualizar `CHANGELOG.md` en `main` (Conventional Commits + SemVer:
   `vMAJOR.MINOR.PATCH`, prerelease `vX.Y.Z-rc.N`/`vX.Y.Z-beta.N`).
2. Tag manual y push:

   ```bash
   git tag -a v0.2.0 -m 'v0.2.0'
   git push origin v0.2.0
   ```

3. `release.yml` no modifica versiones ni `Cargo.toml`; construye, empaqueta,
   genera `SHA256SUMS` y SBOM CycloneDX (`maritornes-<tag>-sbom.json`), atesta
   provenance de los tarballs (`actions/attest-build-provenance`) y publica la
   release. Tag `-rc.N`/`-beta.N` se marca prerelease. Si la release ya existe,
   el job falla a propósito (idempotencia).

## Verificación manual

```bash
gh release download v0.2.0 --repo eduardez/Maritornes \
  --pattern 'maritornes-v0.2.0-x86_64-unknown-linux-gnu.tar.gz' \
  --pattern SHA256SUMS --dir /tmp/maritornes-v0.2.0
cd /tmp/maritornes-v0.2.0
sha256sum -c SHA256SUMS --ignore-missing
tar -xzf maritornes-v0.2.0-x86_64-unknown-linux-gnu.tar.gz
```

Provenance:

```bash
gh attestation verify maritornes-v0.2.0-x86_64-unknown-linux-gnu.tar.gz \
  --repo eduardez/Maritornes
```

## Instalación y actualización

Instalador de un comando con consentimiento integrado, verificación SHA-256 y
guía de enrolamiento: `install/install.sh` (Linux) e `install/install.ps1`
(PowerShell 7+); detalle en [install.md](install.md).

Con `config.toml` revisado y credenciales en entorno privado (instalación
manual por SHA-256):

```bash
scripts/install-user.sh --from-release v0.2.0
```

Descarga el tarball y `SHA256SUMS` de GitHub Releases, verifica el sha256 y
sigue el flujo normal (`install` por SHA-256). Target explícito:
`--from-release v0.2.0 x86_64-unknown-linux-musl`.

Para un binario/checksum independiente sigue disponible:
`scripts/install-user.sh install RUTA_BINARIO SHA256_VERIFICADO`.

Actualizar = repetir `install` o `--from-release` con la versión nueva; queda en
pausa hasta `resume` explícito. Volver atrás = `scripts/install-user.sh
rollback` (verifica el digest del binario anterior). Desinstalar =
`scripts/install-user.sh uninstall`.

## Compatibilidad

Interoperabilidad Ventero↔Maritornes: perfil `rfc9421-p256-v1`
([PROFILE.md](https://github.com/eduardez/Ventero/blob/main/contracts/rfc9421/PROFILE.md)).
