# dgate Roadmap & TODO

## Onboarding, Guides & Manuals — Ten-Round Gate (`10×10`, Isolated)

Frozen boundary (`BASELINE_SHA=9df17844ea84cbb7409cdc615ab9e67adae1a4ea`): `crates/`, `Cargo.*`, `package.json`, `tsconfig.json`, `.github/`, `.agents/`, runtime scripts (`scripts/install-global.ts`, `scripts/pi-extensions/`), `tests/install-global.test.ts`, and SQLite DB (`decision.db`).

- [x] `ONB-00` Hard Isolation Gate (`scripts/onboarding_gate.sh`, exit codes 10–15, negative test verified, `CLONE_COUNT=0`)
- [x] `ONB-R01` Core README Accuracy, Bilingual Parity & 60-Second Quickstart (#4) — Track A (`5d29178`, `329a15d`)
- [x] `ONB-R02` Diátaxis Documentation Hub & AI-Readable Manuals (`llms.txt` / `llms-full.txt`) (#5) — Track A (`5d29178`, `329a15d`, `87062d0`)
- [x] `ONB-R03` Zero-to-Success Onboarding Tutorials (`docs/tutorials/*`) (#6) — Track B (`7ce43d6`, `329a15d`)
- [x] `ONB-R04` Monitoring & Remote Control How-To Guides (TUI, GUI, Web) (#7) — Track B (`7ce43d6`, `329a15d`)
- [x] `ONB-R05` Configuration, Pipeline, Security & Companion Skills How-To Guides (#8) — Track B (`7ce43d6`, `329a15d`, `87062d0`)
- [x] `ONB-R06` Authoritative CLI, Flag, Env-Var & Schema Reference (`docs/reference/*`, `docs/explanation/*`) (#9) — Track C (`315d837`, `329a15d`, `2368560`, `87062d0`)
- [x] `ONB-R07` Comprehensive Troubleshooting, FAQ & Recovery Runbook (`docs/reference/troubleshooting.md`) (#10) — Track C (`315d837`, `329a15d`, `87062d0`)
- [x] `ONB-R08` Agent Skill (`skills/dgate/`) & Role Playbooks (`.herdr/roles/`) Alignment (#11) — Track D (`f50e83b`, `329a15d`, `87062d0`)
- [x] `ONB-R09` Legacy Design Doc Hygiene, Dead-Link Repair & Historical Banners (#12) — Track D (`f50e83b`, `329a15d`)
- [x] `ONB-R10` Automated Docs Quality Suite & Drift Regression Tests (`tests/onboarding-docs.test.ts`) (#13) — Track D (`f50e83b`, `329a15d`, `87062d0`)
