# Floor folder format

A Floor folder describes one Revision. Use `matara floor load <folder>` to load it, or `matara floor export <Floor> --out <folder>` to write a Revision to a new or empty folder.

```text
<folder>/
  floor.yaml
  stations/<station>/prompt.md
  stations/<station>/job.md
  skills/<skill>/SKILL.md
```

`floor.yaml` is required. A Station's optional prompt and job go in its own folder as UTF-8 text. Matara keeps their contents byte for byte, including a trailing newline. A Skill is an entire folder with a regular `SKILL.md` at its top. The CLI ignores `.DS_Store` and `._*` entries.

The CLI rejects unknown keys in `floor.yaml`. The harness interprets the contents of `harness_settings`. Matara validates domain rules such as field lengths, handoff rounds, and profile recommendations when the CLI applies the Revision.

A Key starts with a lowercase ASCII letter and contains only lowercase ASCII letters, digits and hyphens, up to 64 characters.

## Floor and Revision

| Key | Type | Meaning |
|---|---|---|
| `floor` | string | Required Floor name. |
| `handoff_rounds` | nonnegative integer | Maximum push backs in handoff. Defaults to 5. |
| `load_on_start` | list of Keys | Skill names in startup order. A run loads the names that are also in its Station's Skills. At most 25 distinct names. Defaults to an empty list. |
| `runtime.docker.image` | string | Docker image supplying the tools and userland for this Revision's Stations. Omit it or leave it blank to use the runtime's default Station image. |
| `top_group` | group | Required top Station Group. Its name is set when the Floor is created. |

### Docker Station image

Build a custom image with the tools your Stations need for their work. The installed Matara release supplies the Runner, the Codex and Claude Code adapters, and their private Node runtime through a read-only mount at `/opt/matara`. Matara ignores any Runner or adapter copies baked into older Station images and disables the image's healthcheck. Station commands still use the image's tools on its `PATH`.

Matara starts the Runner itself, so the image's `ENTRYPOINT` and `CMD` do not run. Move any initialization or service startup they performed into the Station's setup script (`setup`). Matara mounts volumes at `/home/matarunner` and `/work`, hiding any files the image stores in those directories.

Omit the image to use the installed release's `matarunner` image. It includes Git and Git LFS, common shell and build tools, mise-managed Node, Python, Rust and uv, and Playwright with Chromium. A custom image supplies its own project tools. Updating Matara supplies the new Runner and adapters to the next container creation, without rebuilding your custom image. Healthy running containers keep their current payload.

A minimal Dockerfile for a custom Station image uses Debian stable slim and Git. This example explicitly installs the public CA bundle for HTTPS.

```dockerfile
FROM debian:stable-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends git ca-certificates \
 && rm -rf /var/lib/apt/lists/*
```

Build it as `my-station:latest` in the runtime's Docker daemon, or publish it to a registry the runtime can pull from, then reference it in `floor.yaml`.

```yaml
runtime:
  docker:
    image: my-station:latest
```

- Use Linux on the same architecture as the release payload (`amd64` or `arm64`). Use a Debian-stable-compatible glibc userland with its platform loader, `libstdc++.so.6` and `libgcc_s.so.1`. Stock Alpine uses musl and is incompatible with this release. Choose a supported glibc image for the Station if your project normally targets Alpine.
- Provide an executable `/bin/sh`, working Git on `PATH`, and a `/tmp` writable by UID/GID `1000:1000`.
- The runtime uses numeric UID/GID `1000:1000` regardless of the image's default user and sets `HOME=/home/matarunner`. It starts in `/work` and prepares writable item volumes for both directories, preserving their contents on retry or replacement. Give any other paths your tools need permissions for that numeric identity. If your tools look up the user by UID, make sure the identity resolves to an account. Keep an executable shell for tools that use `SHELL`. Git uses an existing author identity when configured and otherwise gets the fallback `Matara Agent <agent@matara.invalid>`.
- Configure the Station's trust store for any HTTPS Git servers, Matara endpoints or model proxy endpoints it connects to through that store. Install any private CA roots those connections need. The preflight runs offline. HTTPS trust and reachability are checked when a connection is made, and an HTTP-only installation has no CA-file requirement.

The runtime reuses a locally available image and pulls it when missing. If you publish new content under an existing tag, refresh that tag in the runtime's Docker daemon or use a new tag in a Revision.

Before starting a Station, the runtime checks the image platform, shell, Git, the libraries needed to start the private Node runtime, and temporary-file access. A confirmed image incompatibility, including a confirmed failure to execute the Runner, blocks the Work Item immediately with a specific reason in `matara wo show` and `matara wo show --watch`. Correct the image and explicitly retry to run the checks again. Pull failures, missing or damaged payloads, mount failures, probe timeouts, and other Docker errors follow the runtime's normal infrastructure retry or backoff.

## Groups and Stations

| Group key | Type | Meaning |
|---|---|---|
| `name` | Key | Required and unique among groups in the Revision. |
| `position` | nonnegative integer | Order among siblings, then by name. Defaults to 0. |
| `root_station` | Station name | Required when the group has Stations. Names one of its direct Stations. Every group needs a Root Station before Matara can use the Revision as the Default Revision or submit a Work Order to it. |
| `stations` | list of Stations | Direct Stations. Defaults to an empty list. |
| `groups` | list of groups | Direct subgroups. Defaults to an empty list. |

A Root Station sends to the other Stations in its own group and the Root Stations of its direct subgroups. Matara derives those destinations from the topology.

| Station key | Type | Meaning |
|---|---|---|
| `name` | Key | Required and unique among Stations in the Revision. |
| `position` | nonnegative integer | Order in the group, then by name. Defaults to 0. |
| `title` | string | Optional display name, up to 200 characters. |
| `worker` | map | How the Station's work is done. Optional; without it the Station runs the Ducktory Harness. See Worker below. |
| `profiles` | list of profiles | Run profiles in order. A non-empty list has exactly one recommended profile. |
| `skills` | list of Keys | Names of Skill folders in the Revision. At most 100 distinct names. |
| `mcp_servers` | list of HTTP MCP servers | Shared by the Station's Codex and Claude Code profiles. Defaults to an empty list. |
| `extensions` | map of Extension identifiers to objects | Opaque Station data passed to each named Extension. Defaults to an empty map. |
| `setup` | string or null | Shell script run before the Station's local harness starts. A null or omitted value means no script. An empty string declares a no-op script. |

A Station's `prompt.md` can hold up to 10,000 characters. Its `job.md` can hold up to 500.

## Worker

```yaml
worker:
  llm:
    harness:
      claude-code: { model: claude-sonnet-5-5 }
    workbench:
      requires: { gpu: nvidia }
```

| Key | Type | Meaning |
|---|---|---|
| `llm` | map | The only key of `worker`. |
| `llm.harness` | map | Required, with exactly one key: the Harness's name, such as `ducktory`, `claude-code` or `codex`. Its value is that Harness's settings, which Matara stores as written and doesn't check. |
| `llm.workbench` | map | Optional. |
| `llm.workbench.requires` | map of strings | Labels a Workbench Offer must carry, each with the same value. Defaults to none. At most 50 labels; a name has 1 to 100 characters and a value up to 200. |

Loading replaces a Station's `worker` whole: leaving out `workbench`, or `worker`, clears what the base Revision declared. A Station without `worker` runs the Ducktory Harness with no settings and no requirements. `matara floor export` omits a `worker` that says exactly that, and a `worker` you spell out as the default loads without a difference.

## Profiles

| Key | Type | Meaning |
|---|---|---|
| `name` | Key | Required and unique in this Station. |
| `harness` | string | Required, up to 64 characters. The runner supports `codex`, `claude-code` (also `claude_code`), and `remote-acp`. |
| `harness_settings` | object | Settings interpreted by the harness. Defaults to `{}`, up to 64 KiB as JSON. Codex accepts `fast` and `mcp_approvals`. Claude Code accepts `settings_json` and `subagents`. |
| `model` | string | Required model name, up to 200 characters. |
| `effort` | string | Optional effort level, up to 32 characters. |
| `when` | string | Required guidance for the Station choosing the profile, up to 500 characters. |
| `cost_hint` | string | Optional cost guidance, up to 200 characters. |
| `recommended` | boolean | Used when nobody specifies a profile. Defaults to false. |

## Extensions and Station setup

An Extension identifier is a lowercase reverse-domain name such as `com.example.tickets`. Use at least two dot-separated labels of 1 to 63 ASCII characters, with at most 253 bytes total. Each label starts and ends with a lowercase letter or digit and can contain hyphens inside it.

Each Extension's data is an object with string keys. It can contain nested objects, arrays, strings, numbers, booleans and null. Matara preserves these values and passes them to the Extension. The setup script is UTF-8 text without NUL. YAML block strings preserve the script's line breaks according to their chomping indicator.

In a Station entry under `stations`, add these fields.

```yaml
- name: clerk
  extensions:
    com.example.tickets:
      queues: [billing, returns]
      may: { read: true, close: false }
  setup: |
    set -e
    mkdir -p ~/.config/tickets
    curl -fsS -H "Authorization: Bearer $MATARA_TOKEN" \
      "$MATARA_URL/work_items/$MATARA_WORK_ITEM_ID/extensions/com.example.tickets/session" \
      > ~/.config/tickets/session.json
    printf 'TICKETS_SESSION_FILE=%s\n' "$HOME/.config/tickets/session.json" >> "$MATARA_ENV_FILE"
```

Both fields work with Codex and Claude Code. The setup script can write `NAME=value` assignments to `MATARA_ENV_FILE` to pass variables to the harness and its shell. Omit both keys entirely when any profile uses `remote-acp`, including when the map would be empty or the script null. On load, dropping fields from a Station clears declarations inherited from the base Revision. On a local Station, `extensions: {}` and `setup: null` also clear them.

A Floor can load before its Extensions are registered. Use `matara floor extension status FLOOR [--revision ID]` to see registered and missing identifiers. Matara refuses Work Order submission if the selected Revision names a missing Extension. See the registry commands and setup environment in the CLI README. [README.md](README.md#register-an-extension-and-set-up-a-station)

## HTTP MCP servers and Floor secrets

Each `mcp_servers` entry has a `name`, a `url`, and optional `headers`. The name is a Key, unique in the Station. The name `matara` is reserved. Use an absolute HTTP or HTTPS URL with a host and optional path and query. Userinfo and fragments are invalid. Server order follows the list.

Header names are case-insensitive HTTP field names. Proxy-controlled fields such as `Host`, `Content-Length`, `Connection`, `Mcp-Session-Id` and `MCP-Protocol-Version` are reserved. Each header value is a literal string or a mapping with one `secret` Key. A secret holds the entire header value. Literal header values and stored secrets use ASCII. Control characters and leading or trailing spaces or tabs are invalid. An internal tab is allowed. The `headers` map defaults to empty.

Codex and Claude Code (`claude_code` or `claude-code`) support these declarations. Omit `mcp_servers` altogether on a Station with any `remote-acp` profile. A Codex profile can put per-server approvals under `harness_settings.mcp_approvals`, keyed by a declared server name. Set `default_tools_approval_mode` on the server or `tools.TOOL.approval_mode` on a specific tool. Native modes are `auto`, `writes`, `prompt` and `approve`. Matara's built-in server is always allowed.

Save this as `floors/crm/floor.yaml`.

```yaml
floor: CRM
top_group:
  name: crm
  root_station: sales
  stations:
    - name: sales
      mcp_servers:
        - name: crm
          url: http://host.docker.internal:8787/mcp
          headers:
            Authorization: { secret: crm-token }
            X-Tenant: acme
      profiles:
        - name: codex
          harness: codex
          model: gpt-6.2-sol
          when: Use Codex
          recommended: true
        - name: claude
          harness: claude_code
          model: claude-sonnet-4-6
          when: Use Claude Code
```

Start the stack with `matara docker up` and run the CRM MCP server on host port 8787. On macOS, Docker Desktop supplies `host.docker.internal`. On native Linux, the generated Compose file maps it to `host-gateway` for the Matara service. Bind the CRM listener to the host gateway address or another interface reachable from the Docker bridge, such as `0.0.0.0`. Native Linux loopback alone is insufficient.

Put a request to call the CRM `lookup` tool in `crm-check.md`. As a Floor Owner, supply the full Authorization value including `Bearer ` in a private file, or via `printf %s "$CRM_AUTHORIZATION" | matara floor secret set CRM crm-token --stdin`. A secret must hold 1 to 8192 bytes. The CLI sends ASCII input without trimming, so omit a trailing newline. Run `set` again to replace the value.

```sh
matara floor load floors/crm --make-default
matara floor secret status CRM -o text
matara floor secret set CRM crm-token --file ./crm-header.txt
matara floor secret list CRM -o text
matara floor secret status CRM -o text
matara wo create crm-check.md --floor CRM --profile codex --budget 2.00 --yes
matara wo create crm-check.md --floor CRM --profile claude --budget 2.00 --yes
matara floor export CRM --out floors/crm-exported
matara floor secret delete CRM crm-token
matara floor secret status CRM -o text
```

Exports carry the literals and references from the definition. Secret values are stored separately on the Floor, and Matara resolves the references when forwarding calls. Load can succeed with missing references. Matara requires every referenced secret to be set for a new Work Order, and `status` shows which ones are missing on the Default Revision or on the same Floor's `--revision ID`.

## Skills

The CLI uploads each Skill folder as a gzip-compressed tar archive. A Skill can hold up to 1,000 entries and 32 MiB unpacked. The CLI preserves file contents, executable status, in-folder symbolic links and empty directories. It refuses archive paths or links that lead outside the Skill folder.

## Default Revision

The CLI forks the Floor's default Revision, or the same Floor's Revision named by `--from-revision`, and fills the fork. A new Floor starts with an empty default Revision. A successful load makes its fork the default when it was based on the empty default Revision or when you pass `--make-default`. Existing Work Orders keep their Revision. Export selects the default Revision unless you pass `--revision`.
