# Changelog

All notable changes to matara-cli are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/). All Matara components share one version number; a summary for each Matara release is in [matara-ce](https://github.com/arig-si/matara-ce/blob/main/CHANGELOG.md).

## [Unreleased]

### Removed

- `matara wo answer-approval`, and what `matara wo show` and `wo resume` read of Runs and ApprovalRequests: what each agent is doing, runner trouble, setup output and waiting ApprovalRequests. In `matara wo show -o json`, items have no `activity` and trouble has no `setup_output`. Blockers, Asks and History show as before. (#34)
- Profiles: the `profiles` key of a Station in `floor.yaml`, `matara wo create --profile` and the `profile` front matter key. A Floor file or Work Order that still has them is refused. (#33)

### Changed

- `matara extension register` takes the title Matara shows for the Extension with the required `--title`, and the Extension commands show it after the identifier. It needs a Matara that stores Extension titles. (#35)
- `matara extension register` takes the `ws://` or `wss://` URL Matara connects to instead of an HTTP address, and the Extension commands show it. It needs a Matara that speaks Extension protocol version 1. (#31)
- `matara wo accept`, `reject`, `amend`, `cancel`, `retry` and `budget` call Matara's per-command Work Item routes such as `/rest/v1/items/{id}/cancel`, which replace `/actions/{action}`. They need a Matara that has the new routes. (#26)

### Fixed

- When Matara omits a budget or spend amount or sends it in the wrong format, the CLI names the affected field instead of showing a misleading amount. (#36)
- A Floor file that spells out the default `worker` no longer shows as a difference on each load. `matara floor load` refuses an empty label name, a label value over 200 characters or more than 50 labels in `requires` before connecting, and a Station whose `worker` or `workbench` is removed from the file is reset on load. (#29)
- `matara wo show`, `wo list`, `wo resume`, `wo create` and the review commands follow Matara's current REST API: a Work Order's title, state and spend come from its root Work Item, runs and waiting approvals are read from their own routes, and History actors are named by looking up users and Stations, since Matara's History now carries only their ids. Approval History is read from its own route. Someone who may not see a user sees that user's id. (#27)
- `matara wo show` no longer fails against the current Matara by asking for the `retried` History kind, which Matara refuses. Recent now also shows Blockers raised and cleared (a retry clears one), new repositories and untranslatable approval requests. (#18)
- `matara wo show`, `wo list` and `wo resume` read the Work fields Matara sends today, so trouble shows again. A blocked Work Item shows each open Blocker with its reason, detail, setup output and `matara wo retry` command, a `held` Work Order is now `blocked`, and a suspended, stopped or silent runner is reported. (#19)

### Added

- `matara extension enable` and `disable` turn a registered Extension on and off without removing it, and the Extension commands show whether it is enabled. (#31)
- A Station in `floor.yaml` can declare its `worker`: the Harness it runs and the labels its Workbench requires. `matara floor load`, `export` and the diff handle it, and `FORMAT.md` describes it. It needs a Matara that stores `worker`. (#28)
- Every commit on `main` publishes the three release tarballs at `ghcr.io/arig-si/matara-cli:<commit SHA>`, for anyone to download with `oras pull`. Such a build reports a version like `0.3.0-dev.abc1234`. (#15)
- `--target NAME` (or `MATARA_TARGET`) uses a saved target for one command and leaves the selected target as it is. (#13)

### Changed

- Call the Station Group routes by their domain name, `station-groups`; this needs a Matara that serves them (#25)
- `matara wo show` no longer lists what waits on the user, and `--watch` stops only when the Work Order ends (#21)
- `matara wo show`, `wo resume` and `wo result` read History texts where Matara now sends them. This release needs the matching Matara: with an older one, push back reasons, delivery messages and Recent texts are missing. (#20)
- Say user instead of person in the help, README and code, following Matara's rename; `--customer` takes a user id or an email (#16)

### Removed

- `matara docker` and its subcommands. To run a Matara on your machine, use [matara-ce](https://github.com/arig-si/matara-ce). (#32)

### Changed

- The CLI config holds named targets, each with a `url` and a `token_file`, and no longer holds tokens. `matara use` takes a target's name. A config written by 0.3.0 or earlier is not read: remove or rewrite it. (#12)
- The Work Order CLI uses Asks, and `matara wo answer -o json` reports `ask_id`. (#11)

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
