# Changelog

All notable changes to matara-cli are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/). All Matara components share one version number; a summary for each Matara release is in [matara-ce](https://github.com/arig-si/matara-ce/blob/main/CHANGELOG.md).

## [Unreleased]

### Changed

- `matara extension register` takes the `ws://` or `wss://` URL Matara connects to instead of an HTTP address, and the Extension commands show it. `matara docker up` and `matara docker extension enable` register the GitHub Extension that way. It needs a Matara and a GitHub Extension that speak Extension protocol version 1. (#31)
- `matara wo accept`, `reject`, `amend`, `cancel`, `retry` and `budget` call Matara's per-command Work Item routes such as `/rest/v1/items/{id}/cancel`, which replace `/actions/{action}`. They need a Matara that has the new routes. (#26)

### Fixed

- A Floor file that spells out the default `worker` no longer shows as a difference on each load. `matara floor load` refuses an empty label name, a label value over 200 characters or more than 50 labels in `requires` before connecting, and a Station whose `worker` or `workbench` is removed from the file is reset on load. (#29)
- `matara wo show`, `wo list`, `wo resume`, `wo create` and the review commands follow Matara's current REST API: a Work Order's title, state and spend come from its root Work Item, runs and waiting approvals are read from their own routes, and History actors are named by looking up users and Stations, since Matara's History now carries only their ids. Approval History is read from its own route. Someone who may not see a user sees that user's id. (#27)
- `matara wo show` no longer fails against the current Matara by asking for the `retried` History kind, which Matara refuses. Recent now also shows Blockers raised and cleared (a retry clears one), Profile changes, new repositories and untranslatable approval requests. (#18)
- `matara wo show`, `wo list` and `wo resume` read the Work fields Matara sends today, so trouble shows again. A blocked Work Item shows each open Blocker with its reason, detail, setup output and `matara wo retry` command, a `held` Work Order is now `blocked`, and a suspended, stopped or silent runner is reported. (#19)

### Added

- `matara extension enable` and `disable` turn a registered Extension on and off without removing it, and the Extension commands show whether it is enabled. (#31)
- A Station in `floor.yaml` can declare its `worker`: the Harness it runs and the labels its Workbench requires. `matara floor load`, `export` and the diff handle it, and `FORMAT.md` describes it. It needs a Matara that stores `worker`. (#28)
- Every commit on `main` publishes the three release tarballs at `ghcr.io/arig-si/matara-cli:<commit SHA>`, for anyone to download with `oras pull`. Such a build reports a version like `0.3.0-dev.abc1234`. (#15)
- `matara docker status --output json` prints the stack's name, address, services and whether it is `running`, with its Extensions, external model proxy and provider sign-ins, for programs to read. Without `--output`, status prints text as before. (#14)
- `matara docker --name NAME` (or `MATARA_STACK_NAME`) names a local stack, so several stacks can run on one machine. The name gives the stack's folder `~/.matara/NAME`, its Docker project and its target; without it the stack is `docker`, as before. `matara docker status` shows the name. (#13)
- `--target NAME` (or `MATARA_TARGET`) uses a saved target for one command and leaves the selected target as it is. (#13)

### Changed

- Call the Station Group routes by their domain name, `station-groups`; this needs a Matara that serves them (#25)
- `matara wo show` no longer lists what waits on the user, and `--watch` stops only when the Work Order ends (#21)
- `matara wo show`, `wo resume` and `wo result` read History texts where Matara now sends them. This release needs the matching Matara: with an older one, push back reasons, delivery messages and Recent texts are missing. (#20)
- Say user instead of person in the help, README and code, following Matara's rename; `--customer` takes a user id or an email (#16)
- `matara docker up` no longer selects the stack's target, even when none is selected: run `matara use docker` once, or pass `--target docker`. (#13)
- `matara docker up` remembers the model proxy's port, like Matara's, and reuses both when no port flag is given. (#13)
- `matara docker down --remove-data` also removes the stack's target and its folder, keeping files the CLI did not put there. (#13)

### Removed

- The hidden `--project` flag and `MATARA_STACK_PROJECT`: the stack's name gives its project. A stack keeps the project it was made with. (#13)

### Changed

- The CLI config holds named targets, each with a `url` and a `token_file`, and no longer holds tokens. `matara use` takes a target's name. A config in the old format is converted the first time it is read. (#12)
- `matara docker up` keeps the owner API token in the stack folder as `secrets/owner-token`, so changing the stack's port no longer loses the login. (#12)

### Fixed

- `matara docker down --remove-data` also deletes the saved owner API token. (#12)

### Changed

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
