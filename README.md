# matara-cli

> Found a bug or have an idea for this component? Open an issue in [arig-si/matara-ce](https://github.com/arig-si/matara-ce/issues). This repository does not take issues; report security problems privately through its Security tab.

[Install the `matara` command](#install), then [connect it to a Matara](#connect-to-a-matara). To run a Matara on your machine, see [matara-ce](https://github.com/arig-si/matara-ce).

Use the CLI to load Floors, submit and follow Work Orders, and act on deliveries. For definitions of these terms, see Matara's [Concepts section](https://github.com/arig-si/matara#concepts).

## Install

On Linux or macOS (x86-64 or ARM64), install the latest release:

```sh
curl -fsSL https://raw.githubusercontent.com/arig-si/matara-cli/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
matara --version
```

The installer verifies the release archive against its published checksum. Set `MATARA_VERSION` to select a release or `MATARA_INSTALL_DIR` to use another directory.

To install from a source checkout, use the Rust toolchain pinned for this repository. [rust-toolchain.toml](rust-toolchain.toml)

```sh
cargo install --locked --path .
```

## Connect to a Matara

Use the Matara address and an API token it issued. For example, to list Work Orders:

```sh
matara --url https://matara.example.com --token-file "$HOME/.config/matara/remote-token" wo list
```

| Setting | Flag | Environment |
|---|---|---|
| Matara address (`/rest/v1` is added when missing) | `--url` | `MATARA_URL` |
| A saved target, for this command only | `--target` | `MATARA_TARGET` |
| API token | `--token` or `--token-file` | `MATARA_TOKEN` |

Flags take precedence over the environment. Give the Matara once, with `--url` or `--target`. Use HTTPS for remote targets. Plain HTTP works only for loopback addresses. Prefer a token file or `MATARA_TOKEN` to passing the token as a command-line argument.

By default, the CLI reads `~/.config/matara/config.yaml` (or `$XDG_CONFIG_HOME/matara/config.yaml`). Set `MATARA_CONFIG` to use a different file. The file holds named targets, each the address of a Matara and the file with its token, and the name of the current one:

```yaml
current: local
targets:
  local:
    url: http://localhost:4000
    token_file: /home/ada/.config/matara/local-token
  production:
    url: https://matara.example.com
    token_file: production-token
```

`token_file` names a file holding only the token. A relative path starts at the config file's folder. Keep token files and the config at mode 0600. Add targets by hand. Run `matara use <target>` to select one, or pass `--target <target>` to use one for a single command and leave the selected target as it is. With `--url` or `MATARA_URL` and no token given, the CLI uses the token of a target with the same address, and never sends a target's token anywhere else.

## Create a Work Order

```sh
matara wo create work-orders/example/ --floor product-development --budget 12.50
matara wo create brief.md -f product-development -b 5 -i spec.pdf -i data/ --yes --detach -o text
```

Give a Markdown file or a folder with `work-order.md` and optional `inputs/`. YAML front matter accepts `floor`, `title`, `budget`, `customer`, `acceptance`, `due` and `profile`. Flags override front matter. The Floor accepts a name or id and falls back to `MATARA_FLOOR`. The first Markdown heading is the default title. The Markdown body is the request.

Give the budget in dollars and cents, using up to two decimal places. `--customer` accepts a user id or an email visible to the submitting token. The submitter receives Asks from the root Station and reviews deliveries. An Ask can carry a question or a direction. `--due` takes a date in `YYYY-MM-DD` format, and `--profile` selects the root Station's run profile.

Each `--input` adds a file or folder and takes precedence over the Work Order folder's `inputs/`. Folder inputs use paths relative to the selected folder as labels. Hidden entries within folders are skipped, and symbolic links are refused. Files are uploaded as multipart data to `POST /floors/{floor}/files` and attached by digest when the CLI submits `POST /orders`.

`--dry-run` prints the proposed uploads and submit body without writing. Otherwise, the CLI prints a summary and asks for confirmation. Pass `--yes` to skip confirmation, including in scripts. The result goes to stdout as JSON, or as the Work Order id with `-o text`.

After creating the Work Order, the CLI monitors it on stderr every two seconds until it ends or needs the customer. Pass `--detach` to exit as soon as the order is created. Ctrl-C detaches while it is being monitored.

## Follow, show and list Work Orders

```sh
matara wo resume <id>
matara wo answer <ask id> --text TEXT
matara wo answer <ask id> --file PATH
matara wo answer-approval <approval request id> <action>
matara wo show <id> [--watch]
matara wo list [--floor FLOOR] [--all]
```

`resume` shows the state, spend, open Asks and waiting ApprovalRequests returned by Matara, polling every two seconds. To answer an Ask addressed to you, type its number, enter an answer, then enter a line containing only `.` to send it. To answer an ApprovalRequest, type its choice (such as `a1`), then enter one of the offered actions exactly as shown. Returned work includes the delivery message, attachments and review commands. A push back includes the Floor's reasons and the amend command. Ctrl-C detaches.

`answer` sends the text or the contents of a UTF-8 file as written. It prints a one-line result and exits without opening the interactive view. With `-o json`, success returns `{"ask_id":"<id>","answered":true}`.

`answer-approval` sends an action for the ApprovalRequest ID shown by `resume`. The wire names are `allow_once`, `reject` and `allow_for_work_item`. Matara determines which are offered for each request and reports the available actions if it refuses your choice.

`show` displays state, spend, the Floor's commitment, the item tree, **Trouble** and **Recent**. The item tree shows Station, state, elapsed time and spend where available. Trouble reflects what Matara has reported, such as a Blocker, a runner crash, a wait for infrastructure or a runner that is no longer responding. Recent shows the eight latest History events in descending order, leaving out closed Asks. `--watch` refreshes every two seconds until the Work Order ends.

`list` shows the latest 20 Work Orders, newest first, with state, spend, age, title and id. `--all` follows every page. Both `show` and `list` default to text. Use `-o json` for structured output, with one compact object per poll for `show --watch`.

## Retry or add budget

```sh
matara wo retry <item id> [--reason TEXT]
matara wo budget <work order id> --add <USD>
```

`retry` sends Matara a request to clear the Blocker on the given Work Item, with an optional reason. `budget` applies the dollar amount to the Work Order's root item. You can also give a Work Item id directly. Use a decimal amount such as `0.30` with up to two decimal places. Both commands send the action without a prompt. Matara decides whether to allow it and the CLI prints any refusal.

## Download and review a delivery

```sh
matara wo download <id> [--out DIR] [--round N] [--force]
matara wo accept <id>
matara wo reject <id> --reason TEXT | --reason-file FILE
matara wo amend <id> --reply TEXT | --reply-file FILE [--title TITLE] [--request-file FILE]
matara wo cancel <id> [--reason TEXT | --reason-file FILE]
```

`download` saves the latest delivery or the selected round. The default output directory is `./<last 8 of the id>-round-<N>/`. Use `--force` to add files to an existing nonempty directory. The CLI verifies File digests and clones returned git bundles beside the saved bundles when Git is available. Cloning disables hooks, templates, submodule recursion and Git LFS smudging. The CLI prints delivery links and leaves them unfetched.

`accept` ends the Work Order. `reject` sends it back for another round with your reason. `amend` sends a reply and can replace the title or request. `cancel` stops the remaining work and records an optional reason. These commands show the Work Order and ask before sending the action to Matara. Pass `--yes` to skip confirmation, including in scripts. Matara decides whether the action is allowed.

## `matara floor load <DIR>` and `matara floor export <FLOOR> --out DIR`

A Floor folder describes one Revision with `floor.yaml`, Station prompts and jobs under `stations/`, and Skill folders under `skills/`. The format page lists the keys and archive rules. [FORMAT.md](FORMAT.md)

```sh
matara floor load floors/product-development --make-default
matara floor export "Product Development" --out floors/exported
```

Load matches the Floor name in `floor.yaml` or takes a Floor ID with `--floor`. It creates a Floor when needed, forks its default Revision (or the Revision selected by `--from-revision`), and checks the resulting configuration against the folder. A successful load makes the fork the default when it was based on the empty default Revision or when you pass `--make-default`. A failed load reports the unfinished Revision and leaves the previous default in place.

Export writes to a new or empty folder and uses the Floor's default Revision unless you specify `--revision`. Skills are transferred as archives. The folder also carries the configured Station image reference.

Load prints `floor_id`, `floor`, `floor_created`, `revision_id` and `default` as JSON. With `-o text` it prints the Floor and Revision IDs. Export prints `floor_id`, `revision_id` and `out` as JSON, or the path with `-o text`. Progress goes to stderr.

## Register an Extension and set up a Station

An Extension is shared across the installation. An Owner supplies its reverse-domain identifier and the `ws://` or `wss://` URL Matara connects to. Registering an existing identifier replaces its WebSocket URL and rotates its key, and leaves it enabled.

```sh
(umask 077; set -C; matara extension register com.example.tickets wss://tickets.example/matara -o json > tickets-registration.json)
matara extension list -o text
matara extension disable com.example.tickets
matara extension enable com.example.tickets
```

The registration result includes the key once. Give it to the Extension service so it can verify calls from Matara. `disable` turns an Extension off without removing it, so its key and WebSocket URL stay, and `enable` turns it on again. The Owner-only list, enable, disable and remove commands show the identifier, WebSocket URL, whether it is enabled and the registration time. These commands and Floor Extension status accept `-o json|text`.

Save this as `floors/tickets/floor.yaml`.

```yaml
floor: Tickets
top_group:
  name: tickets
  root_station: clerk
  stations:
    - name: clerk
      profiles:
        - name: default
          harness: codex
          model: gpt-6.2-sol
          when: Handle tickets
          recommended: true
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

```sh
matara floor load floors/tickets --make-default
matara floor extension status Tickets -o text
matara floor export Tickets --out floors/tickets-exported
matara floor load floors/tickets-exported --make-default
matara extension remove com.example.tickets
matara floor extension status Tickets -o text
```

Floor readers can check the Default Revision or pass `--revision ID` to check another Revision of the Floor. The final status above prints `missing` and exits successfully. Loading and exporting work before registration. Submission requires all referenced Extensions to be registered. A Station with any `remote-acp` profile must omit both `extensions` and `setup`.

The runner executes setup once before starting Codex or Claude Code, as the harness user in its home and working directory. The harness can read files the script creates. To pass environment variables to the harness and its shell, write assignments to the private file at `MATARA_ENV_FILE`. Only the setup script receives this path. Use one `NAME=value` assignment per line with a POSIX variable name. The first `=` separates the name from the literal value, and the last assignment to a name wins. A malformed assignment or a name beginning with `MATARA_` fails setup. Setup failure blocks the Work Item before the harness starts. Authorized Work Order viewers can see the last lines of script output with `matara wo show`.

The setup script and local harness shell receive these variables.

| Variable | Value |
| --- | --- |
| `MATARA_URL` | Runner-side Matara origin without a trailing slash |
| `MATARA_FLOOR_NAME` | Floor name |
| `MATARA_FLOOR_ID` | Floor ID |
| `MATARA_REVISION_ID` | Pinned Revision ID |
| `MATARA_STATION_NAME` | Station name |
| `MATARA_STATION_ID` | Station ID |
| `MATARA_WORK_ORDER_ID` | Work Order ID |
| `MATARA_WORK_ITEM_ID` | Work Item ID |
| `MATARA_RUN` | Launch generation |
| `MATARA_TOKEN` | Work Item bearer |

## Give a Station access to an MCP server

Run the CRM MCP server at an address Matara can reach.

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
          url: https://crm.example.com/mcp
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

Both profiles use the same declaration. Literal and stored header values must be ASCII. Each harness receives a server named `crm` at Matara's address. Matara adds the declared headers when it forwards a call. A Station with a `remote-acp` profile must omit `mcp_servers`, even an empty list.

Load the definition and check its named references. The first status reports `crm-token` as `missing` on a new Floor.

```sh
matara floor load floors/crm --make-default
matara floor secret status CRM -o text
```

As a Floor Owner, set `crm-token` from a private file containing the full Authorization header value, including the `Bearer ` prefix and with no trailing newline.

```sh
matara floor secret set CRM crm-token --file ./crm-header.txt
matara floor secret list CRM -o text
matara floor secret status CRM -o text
```

Run `set` again to replace the value. For example, with the new full header in the shell variable `CRM_AUTHORIZATION`, pipe it with `printf %s "$CRM_AUTHORIZATION" | matara floor secret set CRM crm-token --stdin`. The CLI passes the ASCII input as written. A secret must be 1 to 8192 bytes. Use a single line with no trailing newline or surrounding spaces or tabs. Use a pipe or file redirection with `--stdin` to avoid terminal echo.

With `crm-token` set, write a request and submit it using either profile.

```sh
cat > crm-check.md <<'EOF'
# Check CRM access

Call the crm lookup tool and report the result.
EOF
matara wo create crm-check.md --floor CRM --profile codex --budget 2.00 --yes
matara wo create crm-check.md --floor CRM --profile claude --budget 2.00 --yes
matara floor export CRM --out floors/crm-exported
matara floor secret delete CRM crm-token
matara floor secret status CRM -o text
```

The export carries the `crm-token` reference. The secret is stored on the Floor and resolved by Matara at call time. Load can create the Revision before the secret is set. After deletion, status reports `missing` and Matara refuses new submissions to Revisions that need the secret.

All four secret commands accept the Floor's exact name or UUID and the global connection and output flags. `status` checks the Default Revision or an explicit `--revision ID` belonging to the Floor. It exits successfully when it reports a missing reference. Text output shows names and timestamps for `list`, `set` and `delete`, and names and `set` or `missing` for `status`. JSON output wraps the complete list or the mutation's metadata in `data`.

## Tests

```sh
cargo test
```

The CLI integration tests use a mock REST API.
