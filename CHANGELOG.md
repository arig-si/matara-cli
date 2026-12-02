# Changelog

All notable changes to matara-cli are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/). All Matara components share one version number; a summary for each Matara release is in [matara-ce](https://github.com/arig-si/matara-ce/blob/main/CHANGELOG.md).

## [Unreleased]

### Changed

- Show Asks (questions or directions) in Work Order views and use `ask_id` in `matara wo answer` JSON output. (#10)

## [0.3.0] - 2026-12-01

### Added

- `matara floor secret set|list|status|delete` manage Floor secrets for Station MCP servers. (#1)
- `matara extension register|list|remove` and `matara floor extension status` manage Extensions. (#5)
- `matara wo show` shows held Work Orders and, to people allowed to see it, the end of a failed Station setup script's output. (#5)
- `matara docker up` generates and keeps `MATARA_SECRETS_KEY` for the local stack. (#1)
- `matara docker up --extension github`, `matara docker extension enable|disable github` and `--extension-image github=<image>` run the GitHub Extension in the local stack. `matara docker status` lists Extensions. (#6)
- `matara wo show` explains a hold for a Station image that cannot run the runner and prints the `matara wo retry <item id>` command for it. FORMAT.md describes how Station images are started. (#8)

## [0.2.0] - 2026-12-01

Changes up to this version are not listed here.
