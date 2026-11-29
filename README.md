# matara-cli

`matara`, the command for working with a Matara from the terminal. It talks only to Matara's public REST API, at the address it is given and with an API Token the user holds; it assumes nothing about where Matara runs.

Work Order, Floor, Station and the other Matara terms are defined in the [engine's Concepts section](https://github.com/arig-si/matara#concepts).

## Install

```sh
cargo install --path .
```

The toolchain is pinned in `rust-toolchain.toml` (`mise install` installs it from `mise.toml`).

## Connecting

| Setting | Flag | Environment |
|---|---|---|
| Matara's address, e.g. `https://matara.example.com` (`/rest/v1` is added when missing) | `--url` | `MATARA_URL` |
| API Token (`mtr_…`) | `--token`, or `--token-file <path>` | `MATARA_TOKEN` |

A flag wins over the environment, and `--token-file` over `MATARA_TOKEN`. Plain `http://` is refused except for `localhost`, `127.0.0.1`, `[::1]` and names ending in `.localhost`, so a token never crosses a network unencrypted. A token holding spaces, line breaks or control characters is refused. Prefer `MATARA_TOKEN` or `--token-file` to `--token`, which other users of the machine can see in the process list.

When neither a flag nor the environment gives them, the address and token come from the config file `~/.config/matara/config.yaml` (`$XDG_CONFIG_HOME/matara/config.yaml`, or the path in `MATARA_CONFIG`), mode 0600, which `matara docker up` writes. It holds `targets` (address to token), `current` (the address used when none is given) and `docker` (the address of the Matara that `matara docker up` runs). A saved token is sent only to the address it is saved under: with `--url` naming another address and no token given, `matara` stops with "no access token". `matara use <url>` makes another saved address the current one. `matara login` does not exist yet.

## `matara docker up | down | status | login`

A complete Matara on this machine's Docker, for one person: Postgres, S3-style storage, the [engine](https://github.com/arig-si/matara), walgit (git storage), the model proxy and [`matara-docker`](https://github.com/arig-si/matara-docker) (which starts [floor-services](https://github.com/arig-si/matara-floor-services) and [runner](https://github.com/arig-si/matarunner) containers for each Floor through the Docker socket). Needs Docker with the Compose plugin and a running daemon.

```sh
matara docker up                  # first run: images must exist (below); later runs take seconds
matara floor load ./my-floor --make-default
matara wo create ...
matara docker login claude        # once, to let runners use your Claude account through the model proxy
matara docker down                # stops; the data stays. --remove-data --yes deletes it
```

- `up` writes the compose file, its config files and the generated secrets to `~/.matara/docker/` (mode 0700; `--dir` or `MATARA_STACK_DIR`; an existing `--dir` must be empty or made by `up`, and is not chmod-ed), runs `docker compose` with the project name `matara-stack`, waits until the engine answers and walgit is healthy, and saves a token (made by the engine's `owner-token` command, named `matara-cli`) for its address in the config file above. The token is never printed. If no address is current yet, this one becomes current; otherwise `up` says how to switch (`matara use <url>`) and changes nothing else. A changed `--port` moves the token to the new address. Running `up` again changes nothing that works. If the engine has the token but the saved copy is gone, `up` says so; `--replace-token` revokes the old one and makes a new one.
- `up` stops with the flag to change when the engine's port or the proxy's is taken by something else.
- `up` makes the Service Account `matara-docker` (role admin) and its token, and delivers it as the file `~/.matara/docker/secrets/matara-docker-token` (mode 0600), bind-mounted read-only into the matara-docker container (`MATARA_TOKEN_FILE`). The file is replaced only when its token no longer works, and the account's older tokens are revoked first. Each install has an id (`INSTANCE` in `docker.env`) that matara-docker puts on everything it makes (`matara.instance`), so `down` removes exactly those and never another install's.
- Only ports on `127.0.0.1` are published: the engine (`--port`, default 18080) and the model proxy's management API (`--proxy-port`, default 18317), which `status` and `login` use; it is protected by a key made once and kept in `docker.env` (mode 0600). The ports a provider's sign-in sends the browser back to (54545 for Claude, 1455 for Codex) are open on 127.0.0.1 only while `matara docker login` runs, so they never block your own `claude` or `codex` login.
- The model proxy signs in by itself and keeps its tokens in its own Docker volume (`proxy-data`), which survives `down` and `up`. `matara docker login <claude|codex>` runs a short-lived container of the proxy image with the callback port published, prints only the provider's sign-in address, and waits until you finish in a browser on the same machine (or paste the callback URL when the browser is elsewhere); Ctrl-C cancels it (exit code 130); the proxy then shows the account (`status` shows it per provider, and a sign-in that expired is shown as such). `--device-code` (Codex) signs in with a code typed at a web page and needs no port. The CLI never reads or prints a provider token.
- Runners reach the proxy with one key made for this install (in `docker.env`, the proxy's config and `secrets/proxy-key`). One key for everything is enough for now; a key per Floor would come later.
- Images of Matara's own are not published: they are named `matara/engine:local`, `matara/floor-services:local`, `matara/matarunner:local`, `matara/walgit:local` and `matara/matara-docker:local`, are never pulled, and can be named with `--engine-image`, `--floor-services-image`, `--runner-image`, `--walgit-image`, `--docker-image` (or `MATARA_STACK_*_IMAGE`; the other settings are `MATARA_STACK_PORT`, `MATARA_STACK_PROXY_PORT` and `MATARA_STACK_DIR`). A missing one is named, with how it is made. Developers build them from checkouts of the component repositories with `scripts/build-local-images.sh [SOURCES_DIR]` (`ONLY="engine runner"` builds some: engine, floor-services, runner, docker, walgit). walgit has no checkout next to the others: its image is built from a `walgit` checkout in SOURCES_DIR when there is one, otherwise from github at a pinned commit (needs the network), and an existing `matara/walgit:local` is kept, not rebuilt. Postgres, the storage and the proxy are public images that Docker pulls when missing.
- `down` stops matara-docker, then runs `docker compose down --remove-orphans`: matara-docker's floor-services and runner containers are listed under the compose project (`status` shows them by name), so they go with the stack and the network is removed. The volumes are kept; `--remove-data` also deletes the volumes (the runners' disks included, found by the install's label), the database and the git storage included, after a typed `yes` or `--yes`.

## `matara wo create`

Creates a Work Order on a Floor from a Markdown file, or from a folder holding `work-order.md` and `inputs/`, and sends its input files with it.

```
matara wo create [OPTIONS] <WORK_ORDER>
```

The file may start with YAML front matter. Its keys are `floor`, `title`, `budget`, `customer`, `acceptance`, `due` and `profile`; any other key is refused, so a misspelt one is not silently dropped. Everything after the front matter is the request, sent byte for byte (the blank lines right after the front matter are dropped). The title is the first heading unless `--title` or `title:` gives one.

- A flag wins over the front matter, and the front matter over `MATARA_FLOOR` and the defaults.
- `--budget` and `budget:` are dollars (`5`, `12.50`, `$0.25`), converted to Matara's nanodollars with integer arithmetic. More than nine decimal places is refused.
- `--floor` is the Floor's `name`, matched exactly, or its id. A name that matches no Floor, or several, lists the Floors.
- `--customer` is a User's email or id. The default is you. A Service Account's token must name one.
- `acceptance:` (front matter only) is sent only when present.
- Each input is uploaded to the Floor's Files (`PUT /floors/{floor}/files/{sha256}`), then attached to the Work Order as `{label, file_sha256}`. A file's label is its name. A folder sends every file below it, with its path relative to the folder as the label, and skips names starting with `.`. A symbolic link, or anything else that is not a plain file or folder, is refused rather than followed. At most 100 inputs, checked before anything is uploaded. Without `--input`, a Work Order folder sends its `inputs/`. Nothing else in the folder leaves the machine.
- A Matara whose `POST /work_orders` has no `attachments` cannot take inputs. `matara` says so and creates nothing.
- Before creating, it prints a summary to stderr and asks. `--yes` skips the question. Without a terminal it refuses unless `--yes` is given.
- stdout holds only the result: the created Work Order as JSON (`-o json`, the default), or its id (`-o text`). `--dry-run` prints the requests it would send and sends no writes.
- Every write carries an Idempotency-Key and is retried with the same key when the answer is lost. Requests other than uploads wait at most 120 s for an answer. The create's key is printed before it is sent, and again after a lost answer or a server error: run the same command with `--idempotency-key <key>` to finish without creating the Work Order twice.
- Errors name the flag or front matter key to fix, and repeat Matara's own message for a refused field.

- After the create it stays attached to the Work Order, as `matara wo resume` does, only when stdin, stdout and stderr are all terminals and `--detach` is not given; otherwise it prints the result and exits, so a script never blocks. If the view fails, the create still exits 0 and prints the `matara wo resume` line. The JSON is on stdout before the view starts.

### Examples

A folder with its inputs, on the Floor `product-development`, for $12.50:

```sh
export MATARA_URL=https://matara.example.com
export MATARA_TOKEN=mtr_…
matara wo create work-orders/mem-lite/ --floor product-development --budget 12.50
```

One file with two extra inputs, without asking, printing only the id:

```sh
matara wo create brief.md -f product-development -b 5 -i spec.pdf -i data/ --yes -o text
```

## `matara wo resume <id>`

Follows any Work Order the token may see, whether this CLI created it or not, using only Matara's API. It shows the title, State, spend of budget (in dollars and cents, `$0.41 of $6.00`; under one cent is `<$0.01`; JSON output keeps Matara's nanodollars) and the open Questions to the customer, each in full. It follows the History stream (`GET /work_orders/{id}/history/stream`) and resumes from the last seq after a dropped connection. The pauses grow to 15 s, never shorter than the server's `retry:`, and start again from 0.5 s only after a stream brought an event or closed in order. A stream silent for 90 s counts as lost; a stream that keeps talking is never cut, however long it lives. A stream that ends now and then is reopened without a word; the view says the connection is lost only after three failed streams in a row. The view reads the Work Order on events, at most once a second, and every 30 s. It draws again only when something changed, in plain text on stderr, with control characters from Matara shown as U+FFFD.

- Type a Question's number to answer it, then the answer; a line holding only `.` sends it (`PATCH /questions/{id}` with an Idempotency-Key). A Question answered elsewhere first is never written over: the view says who answered and what. If it closes while you type, the draft is kept but sends nothing, and `.` leaves it and prints what you typed.
- When the Work Order is returned for review it shows the delivery's message and Files, with the `download`, `accept` and `reject` lines to run. It exits 0 once the Work Order is accepted or cancelled.
- When the Work Order is pushed back it shows the Floor's reasons in full (the latest `pushed_back` event of the Work Order's own item, from its History) with the push back's round of the Floor's `handoff_rounds`, and the `matara wo amend` line to run. Answering a push back is not done inside the view, only with `wo amend`.
- Ctrl-C detaches, leaves the Work Order as it is, and prints the `matara wo resume <id>` line.

## `matara wo show <id> [--watch]` and `matara wo list [--floor FLOOR] [--all]`

For looking at a Work Order in plain words, not at its events. Both only read. The output is text unless `-o json` is given (the one place where text is the default). Money is dollars and cents, spans are `45 s`, `12 min`, `1 h 05 min`, and clock times are local.

`show` reads `GET /work_orders/{id}`, its items (`GET /work_items?work_order_id=…&order=tree`), the Stations of its Revision, the Floor and Revision number, the open Questions to the customer and the History, and prints:

- **Header**: the title; the State in plain words (`Being worked on`, `Waiting for your answer`, `Returned for your review`, `Pushed back, needs your reply`, `Paused: the budget ran out`, `Accepted: done`, `Cancelled`) with the time since the submit and its clock time; spent of the budget with a percentage; Floor and Revision.
- **The Floor committed to**: the Work Order's commitment, shortened.
- **Work**: one line per item, indented by depth: a mark (`○` reading the request, `●` working, `↩` pushed back, `◆` returned and being checked, `✓` done, `✗` cancelled, `⏸` paused, `!` trouble), the Station, the title, its State and how long it has been in it (or how long it took, when done), its own spend, and `sent back twice` / `pushed back once` where that happened (from the item's `attempt` and `push_back_round`). Under an item being read or worked on: what its agent last reported, from its `session` (`working, turn 3`, `between turns`, `waiting for …`, `retrying`, `gave up`) and for how long it has been in that status. A report is stored only when it changes, so a long quiet turn is shown as a fact (`working, turn 3, for 1 h 35 min so far`) and never as trouble. A session whose `run` differs from the item's `actual.run` is a late report of an earlier start and is not shown; an item that should run and has no `actual` yet is `starting`, and stays `starting` until a runner reports.
- **Needs you**: each open Question with its text and the `matara wo resume <id>` line to answer it; a returned delivery with the `download`, `accept` and `reject` lines; a push back with the Floor's reasons, its round and the `matara wo amend` line.
- **Trouble**: only what Matara has recorded, each with since when: an item that is held (`held_gave_up`, `held_crashes`, with the recorded reason and what clears a hold: an explicit retry, amend, reject or cancel; this CLI has `wo amend` and `wo reject` only for a pushed back or returned Work Order), an item whose runner is `crashed`, and one whose runner is `waiting` for something (`waiting for image …`, with the recorded reason). The view shows what Matara has recorded and judges nothing itself: no age or threshold makes anything trouble.
- **Recent**: the last 8 events that mean something to a person (not spend, session or cursor events), newest first, as sentences.

`--watch` draws it again every 5 seconds (clearing the screen on a terminal) and stops, exit 0, when the Work Order ends or waits for you (a Question, a delivery to review, a push back). A redraw is three requests (the items with their Work Order, the open Questions, the latest 8 History events newest first); the Stations, Floor and Revision are read once. A failed read is tried again; ten in a row end it. A reader that goes away (`matara wo show … | head`) ends the command quietly. With `-o json` it prints one compact JSON object per line.

`-o json` of `show` is the same facts as data: `state`, `status`, `spent_nano`, `budget_nano`, `percent_spent`, `floor`, `revision`, `commitment`, `items[]` (`station`, `title`, `state`, `seconds_in_state`, `took_seconds`, `own_spend_nano`, `sent_back`, `pushed_back`, `activity`), `needs_you[]`, `trouble[]`, `recent[]` and `settled`.

Only open Questions on the Work Order's own item are listed: the customer of a part is the Station that ordered it, so no Question on a part is addressed to the person, and Matara lists Questions per item only.

`list` prints one line per Work Order, newest first: State (`working`, `needs your review`, `needs your reply`, `done`, …), spent of budget, age, title and id. It shows the newest 20 and says so when there are more; `--all` follows every page. `--floor` takes a Floor's name or id. `-o json` is `{"work_orders": [...], "more": bool}`.

## `matara wo download <id> [--out DIR] [--round N] [--force]`

Saves the latest delivery (or round `N`) of the Work Order's own item into `DIR`, by default `./<last 8 of the id>-round-<N>/`. It writes into a folder that is not empty only with `--force`.

- Each File is checked against its sha256, and one that does not match is not kept. A download that brings no bytes for 60 s (`MATARA_DOWNLOAD_SILENCE_SECS`, for tests) fails, however long the File is, and its partial file is removed. Partial files have names of their own, so no file of yours is touched. Names come from the labels, cut to one safe path component, so nothing is written outside `DIR`.
- A git bundle is cloned next to it when `git` is on PATH. The clone runs without hooks, templates or LFS smudging, checks every object, and is then verified with `git bundle verify`. Nothing from the delivery is run.
- Links are listed, not fetched. The delivery's message goes to stderr, and the paths written go to stdout as JSON (`-o text`: one per line). If nothing has been returned yet, it says so and exits 1.

## `matara wo accept <id>` and `matara wo reject <id> --reason TEXT | --reason-file FILE`

Both show the title, the round and the spend of budget, then ask about that round (`--yes` skips the question, and is required without a terminal). Both refuse a Work Order that is not returned for review. After the question they read it again, and send nothing if its round or State moved. If an answer is lost, they print the Idempotency-Key, and `--idempotency-key` finishes the decision without acting twice. `accept` sends `POST /work_items/{id}/accept {}`, which ends the Work Order. `reject` sends the reason as written to `POST /work_items/{id}/reject` and starts another round.

## `matara wo amend <id> --reply TEXT | --reply-file FILE [--title TITLE] [--request-file FILE]`

Answers a Work Order the Floor pushed back (`matara wo resume` shows why), as `accept` and `reject` do: it shows the title, the push back (`2 of 5`), the spend and what is sent, then asks (`--yes` skips the question, and is required without a terminal). It refuses a Work Order that is not pushed back, reads it again after the question, and sends nothing if its State or push back round moved. If the answer is lost, it prints the Idempotency-Key, and `--idempotency-key` finishes without amending twice. It sends `POST /work_items/{id}/amend {reply, title?, request?}`: the reply and the new request as written from their files, and the Work Order goes back to the Floor. Changing the acceptance criteria is not offered yet.

## `matara floor load <DIR> [--from-revision ID] [--make-default]` and `matara floor export <FLOOR> --out DIR [--revision ID]`

`load` turns a folder into a new Revision of a Floor: its Stations, run profiles, Skills and settings. `export` writes a Revision as such a folder, so a Floor can be kept in git, changed, and loaded again (to the same Matara or another). The folder describes **one Revision**.

```
<dir>/
  floor.yaml                     required
  stations/<station>/prompt.md   the Station's `prompt`, byte for byte (at most 10,000 characters)
  stations/<station>/job.md      the Station's `job`, byte for byte (at most 500 characters)
  skills/<skill>/SKILL.md        one folder per Skill; anything else may be under it
```

`floor.yaml`. Every key is Matara's own name for it; an unknown key is an error, so a misspelt one is not dropped.

```yaml
floor: Product Development      # the name of the Floor to load into; created when Matara has none
handoff_rounds: 5               # integer >= 0, default 5
load_on_start: [floor-playbook] # Skill names every session loads first; at most 25 Keys, default []
runtime:                        # default {}: stored on the Revision, keyed by the component that runs the Floor
  docker:
    image: example/runner:1     # nothing inside is read or checked here, only that `runtime` is an object (<= 64 KiB as JSON)
top_group:                      # the Revision's top Station Group
  name: product-development     # a Key: ^[a-z][a-z0-9-]*$, at most 64; unique in the Revision
  position: 0                   # order among siblings, default 0
  root_station: floor-manager   # required when the group has Stations; one of them
  stations:
    - name: floor-manager       # a Key, unique in the Revision
      position: 0               # order in the group, default 0
      title: Floor Manager      # at most 200 characters
      profiles:                 # run profiles, in order; a non-empty list has exactly one `recommended`
        - name: default
          harness: claude-code
          harness_settings: {subagents: false}   # default {}; opaque to Matara
          model: claude-opus-5-5
          effort: high          # optional
          when: Normal choice for real work.
          cost_hint: "high: Opus at high effort"  # optional
          recommended: true     # default false
      skills: [floor-playbook]  # names of folders under skills/
  groups: []                    # subgroups, with the same keys
```

- `runtime` is passed through untouched: `PATCH /floor_revisions/{id}` replaces the Revision's whole `runtime` with it. A key per component, whatever that component reads, e.g. `docker` for `matara-docker`.
- The whole folder is checked first (keys, limits, one recommended profile per Station, Skills named by Stations exist, Skill folders hold a regular `SKILL.md` and no link leaving the folder, at most 1,000 files and 32 MiB), and every problem is listed before anything is sent. Names starting `._` and `.DS_Store` are ignored.
- **The Floor.** `floor:` is matched exactly against the Floors' names. When there is none, `load` creates it (`POST /floors`, with the top group's name), forks its empty first Revision like any other, fills the fork, and makes it the default only after the read-back matches. A Floor whose default Revision still has no Stations (an earlier load stopped midway) is finished the same way, without `--make-default`. A failed load never changes what the default Revision holds. When there is one, `load` forks its default Revision (or `--from-revision`, a Revision id of that Floor), loads the folder into the fork, and leaves the default as it was unless `--make-default` is given. Several Floors with the same name: pick one with `--floor <id>`. A Revision frozen by a submitted Work Order is never changed: the fork is a new one.
- **What changes.** Stations, groups and Skills the folder has are created or updated; those it does not have are deleted from the new Revision. A Station moved to another group is deleted and created again there; a Root Station is changed before the old one is deleted. Matara's refusals that can be known beforehand (renaming or moving a group, a Root Station that cannot be replaced in one step) are reported before the fork is made.
- **Skills** are packed as `tar -czf` would, but with the same bytes for the same files, uploaded to the Floor's Files by sha256 (`PUT /floors/{floor}/files/{sha256}`), then created or patched. A Skill whose files, modes and links are unchanged is not uploaded again.
- After loading, the Revision is read back and compared with the folder field by field; any difference is listed, the Revision is not made the default and the exit status is 1.
- Every write has its own Idempotency-Key, kept on retries. Plain `http://` is refused except to localhost, and a redirect is never followed, so the token cannot go to another address (this applies to the `wo` commands too: they no longer follow redirects).
- Output (`-o json`, the default; `-o text` prints `floor <id>` and `revision <id>`): `{"floor_id", "floor", "floor_created", "revision_id", "default"}`. Progress goes to stderr. If a load stops half way, the error names the Revision it left; it is unfrozen and not the default, so it harms nothing, and the next load forks the default again.
- `export` writes into a folder that is new or empty, and writes nothing until everything it read has been checked. The token must be allowed to read prompts.
- **No secrets in a Floor.** Nothing in a Floor (profiles, harness settings, `runtime`, Skills) may be a secret: the Floor is readable by the agents that work on it and is meant to be shared. Secrets reach a runtime by other means.

```sh
matara floor export product-development --out floors/product-development
matara floor load floors/product-development --make-default
```

## Tests

```sh
cargo test
```

`tests/show.rs` covers `wo show` and `wo list` (plain words, trouble, what waits on the person, `--watch`, paging, JSON). Unit tests cover the front matter, the dollar conversion, which source wins, the SSE reader and safe file names. `tests/watch.rs` and `tests/review.rs` cover the live view (a Question appearing and vanishing, answering, a refused answer, reconnecting, Ctrl-C) and download, accept, reject and amend (a push back's reasons, an amend that moved while asked or was lost). `tests/create.rs` runs the binary against a fake Matara (axum), for: a create with and without inputs, a refused field, an ambiguous or unknown Floor name, a dry run, a retry after a lost answer that reuses the Idempotency-Key, and a Matara that cannot take inputs. `tests/floor.rs` runs `floor load` and `floor export` against a small in-memory fake of the Floor endpoints: loading into a fresh Matara, a round trip through export, a changed folder forked from the default (Stations moved and deleted, a Skill changed), folders with problems, a redirect and plain http.
