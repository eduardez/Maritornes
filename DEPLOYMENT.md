# Deployment

The canonical deployment manual for the whole CervantesLabs 2.0 platform
(Cloudflare, ADAM/K3s, Ventero, Maritornes, Discord, GitHub, secrets,
backup/rollback, health) lives in the infra repository:

**`cervanteslabs/infra` → `DEPLOYMENT.md`**

That file is the authority. Maritornes-specific procedures (node enrollment
with RFC 9421 proof-of-possession, rotate-key, install/rollback) live in
`docs/architecture.md` and `docs/releases.md` here; the signing contract is
https://github.com/eduardez/Ventero/blob/main/contracts/rfc9421/PROFILE.md
(profile `rfc9421-p256-v1`). Do not duplicate the sequence here.

Pre-existing mTLS-era nodes must re-enroll after the platform upgrade (see the
infra runbook `docs/runbooks/node-auth-rfc9421.md`).
