# 2026-12-31 — PR04 enrolamiento mTLS

- CA: descartado node-forge para firmar porque no parsea claves/CSR ECDSA P-256
  (las que genera rcgen). Firma por CLI `openssl x509 -req` con argumentos fijos
  sin shell, temporales 0600 y limpieza; huellas con node:crypto.
- Código de enrolamiento se consume después de firmar (transacción atómica);
  un fallo de CA nunca quema el código.
- `requireNodeCert` ignora cabeceras de identidad (`X-Node-Id`, etc.) y solo
  acepta `Client-Cert`/DER/huella verificada contra `node_credentials`.
- Prueba DB local: ciclo completo incluye revocar y siguiente petición 403.
- Pendiente físico: Israfel/Cloudflare no accesibles aquí; `scripts/acceptance-pr04.sh`.
