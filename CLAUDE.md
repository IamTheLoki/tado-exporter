# Project Rules for tado-exporter

## Before the First Change (every session)

- Before the first writing action (editing a file, commit, push) run `git fetch` and check whether `origin` has new commits (`git status -sb`, `git log HEAD..@{u}`). The default branch here is `master`
- If there are new commits: summarize briefly what is new and ask the user whether to pull. Never pull without asking
- Reason: the user works on the same repos from several machines (Mac and Windows PC). Without the check, conflicts or rejected pushes follow. Bots (Dependabot, GitHub Actions) also push here regularly
- Once per repo and session is enough. Read-only access does not need it

## Automatic File Updates on Changes
- **Cargo.toml / Versioning:** On code changes, new features or bug fixes, always update the version number in `Cargo.toml` according to the SemVer convention.
- **Versioning:** Follow the SemVer convention for new releases:
  - **MAJOR:** Breaking changes or incompatible API changes
  - **MINOR:** New features (backwards compatible)
  - **PATCH:** Bug fixes and minor adjustments (backwards compatible)
- **CHANGELOG.md:** On every functional change or release, automatically update `CHANGELOG.md`. Add new features under `[Unreleased]` or the new version number.
- **Badges:** Keep the badges directly below the README title (Docker Pulls, Docker Hub, GHCR, Rust, Grafana) up to date, e.g. on a new Rust edition (see `Cargo.toml`), changed image names or a new Grafana dashboard ID
- **Code style:** Strictly follow idiomatic Rust (Rust 2024 edition).
- **Notification:** Explicitly inform the user about all automatic updates to Cargo.toml, CHANGELOG.md and other files according to these rules.
