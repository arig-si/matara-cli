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
| `runtime.docker.image` | string | Runner image used by matara-docker. Omit this to use the runtime's default image. |
| `top_group` | group | Required top Station Group. Its name is set when the Floor is created. |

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
| `profiles` | list of profiles | Run profiles in order. A non-empty list has exactly one recommended profile. |
| `skills` | list of Keys | Names of Skill folders in the Revision. At most 100 distinct names. |

A Station's `prompt.md` can hold up to 10,000 characters. Its `job.md` can hold up to 500.

## Profiles

| Key | Type | Meaning |
|---|---|---|
| `name` | Key | Required and unique in this Station. |
| `harness` | string | Required, up to 64 characters. The runner supports `codex`, `claude-code` (also `claude_code`), and `remote-acp`. |
| `harness_settings` | object | Settings interpreted by the harness. Defaults to `{}`, up to 64 KiB as JSON. Codex accepts `fast`. Claude Code accepts `settings_json` and `subagents`. |
| `model` | string | Required model name, up to 200 characters. |
| `effort` | string | Optional effort level, up to 32 characters. |
| `when` | string | Required guidance for the Station choosing the profile, up to 500 characters. |
| `cost_hint` | string | Optional cost guidance, up to 200 characters. |
| `recommended` | boolean | Used when nobody specifies a profile. Defaults to false. |

## Skills

The CLI uploads each Skill folder as a gzip-compressed tar archive. A Skill can hold up to 1,000 entries and 32 MiB unpacked. The CLI preserves file contents, executable status, in-folder symbolic links and empty directories. It refuses archive paths or links that lead outside the Skill folder.

## Default Revision

The CLI forks the Floor's default Revision, or the same Floor's Revision named by `--from-revision`, and fills the fork. A new Floor starts with an empty default Revision. A successful load makes its fork the default when it was based on the empty default Revision or when you pass `--make-default`. Existing Work Orders keep their Revision. Export selects the default Revision unless you pass `--revision`.
