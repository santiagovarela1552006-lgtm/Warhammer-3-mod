# Custom battle lord builds (Total War: WARHAMMER III)

Game: **Total War: WARHAMMER III** (`warhammer_3`) · Game version: **9.0.5 (to be confirmed from the
launcher)** · Output: `build/cb_lord_builds.pack`

**Goal:** choose a level and skills for lords in custom battles and skirmishes. Campaign is
untouched.

## Plan

WH3 already has a hook for this. Each custom-battle general (`units_custom_battle_permissions`) can
point at a quest-battle character (`set_piece_character` →
`battle_set_piece_armies_characters`). That character has a `character_level`, a list of skills
(`battle_set_piece_armies_characters_skills`, or a named `skillset`), items and a magic lore. Modders
report that custom battles use this link for the lord's item list. **It is not yet confirmed whether
custom battles also apply the character's level and skills.** That decides the design:

1. **Test (first build):** give one lord a set-piece character with a high level and a few obvious
   battle skills, then check in a custom battle whether the lord gets them.
2. **If it works:** each "build" (lord + level + skills) becomes its own entry in the custom battle
   roster. You choose a build by picking it when you recruit your lord. Builds are defined in one
   simple config file, and the tool generates all the tables from it. Multiple builds of the same lord
   need their own unit entry, because the roster allows only one entry per unit and faction.
3. **If it doesn't:** apply the skills' battle effects to dedicated roster entries directly
   (stats/abilities), or fall back to a Lua UI. Both are bigger jobs, decided after the test.

Campaign stays unaffected. `units_custom_battle_permissions` is only read by custom battles. The mod
adds its own set-piece characters instead of editing the ones campaign quest battles use, and it never
touches the campaign skill trees.

The mod is kept as plain TSV tables in git and built into a single `.pack` by `packtool`, a small
tool in `tools/packtool/` built on RPFM's own library (`rpfm_lib` 5.3.3). It reads and writes the
same TSV format that RPFM 5's GUI exports.

## Layout

```
project.toml        game key, game version, pack name, schema file
vanilla/<version>/  vanilla tables extracted with RPFM, one folder per game version (read-only reference)
mod/                the mod's own files, laid out as they appear inside the pack
  db/<table>/!<name>.tsv     DB tables
  text/db/!<name>.loc.tsv    loc (text) files
  (anything else)            copied into the pack as-is, e.g. script/...
build/              the finished .pack
schema/             pinned RPFM schema for the game + SCHEMA_SOURCE.txt (which commit)
reports/            output of `packtool diff`
tools/              packtool source, setup.sh, update_schema.sh
```

## One-time setup

### Gaming laptop (RPFM 5.x GUI)

1. Install the latest RPFM 5.x release from https://github.com/Frodo45127/rpfm/releases.
2. **Game Selected** menu: pick the game.
3. **Settings**: set that game's install folder. The Assembly Kit path is optional.
4. **About → Check Schema Updates**, and accept the update.
5. **Game Selected → Generate Dependencies Cache**. This takes a few minutes.

### Build machine

```bash
tools/setup.sh
```

This needs a Rust toolchain. It builds packtool and links it as `./packtool`.

```bash
tools/update_schema.sh
```

This copies the current schema into `schema/` and records the commit it came from.

## Extracting vanilla tables (gaming laptop)

Only the tables listed below are needed, not the whole game.

1. **View → Toggle Dependencies Window**.
2. In the Dependencies panel, open **Game Files → db** and Ctrl-click the table folders listed below.
3. Right-click → **Extract** and choose `vanilla/<game version>/` in this project. Use the exact
   version string, e.g. `vanilla/6.3.1/`. The Dependencies panel always writes tables as TSV and keeps their
   paths, so you get `vanilla/<version>/db/<table>/<file>.tsv`.
4. Copy or push just that `vanilla/<version>/` folder.

Tables to extract (all under **Game Files → db**):

| table | why |
|---|---|
| `units_custom_battle_permissions_tables` | the custom battle roster, and its link to set-piece characters |
| `battle_set_piece_armies_characters_tables` | set-piece characters: level, lore, skillset |
| `battle_set_piece_armies_characters_skills_tables` | per-character skills and skill levels |
| `battle_set_piece_armies_characters_skillsets_tables` | named skill sets |
| `battle_set_piece_armies_characters_skillsets_skills_tables` | skills in each skill set |
| `battle_set_piece_armies_characters_items_tables` | per-character items (to keep vanilla item lists intact) |
| `character_skill_node_sets_tables` | which skill tree each lord type uses |
| `character_skill_node_set_items_tables` | the nodes in each skill tree |
| `character_skill_nodes_tables` | node → skill, tier, position, faction/subculture limits |
| `character_skills_tables` | skills, and the rank each one unlocks at |
| `character_skill_level_details_tables` | how many levels each skill has |
| `character_experience_skill_tiers_tables` | lord level → skill points, to keep builds legal |
| `main_units_tables` | lord unit keys and castes; needed to add extra roster entries |

That's 13 folders, a few MB of TSV.

Optional: if **Game Files → text → db** has a loc file with `character_skills` in its name, extract it
too. It gives the in-game skill names. Without it, builds use skill keys, which are readable anyway.

## Building

```bash
./packtool check
```

This validates every TSV against the schema and the mod's table versions against vanilla.

```bash
./packtool build
```

This runs `check`, writes `build/<pack_name>`, then reopens the pack and decodes every table to
confirm it is valid.

## Installing and testing (gaming laptop)

1. Copy `build/<pack_name>` into the game's `data` folder.
2. In the game launcher's mod list, tick the mod.
3. Start the game.

## When the game patches

1. **Gaming laptop:** in RPFM, run **About → Check Schema Updates**, then **Game Selected → Generate
   Dependencies Cache**.
2. **Gaming laptop:** re-extract the same tables into `vanilla/<new version>/`. Keep the old folder.
3. **Build machine:** update the schema, set `game_version = "<new version>"` in `project.toml`, and
   run the steps below in order.

```bash
tools/update_schema.sh
```

```bash
./packtool diff <old version> <new version>
```

Start with the "Impact on the mod" section of `reports/diff_<old>_to_<new>.md`.

```bash
./packtool migrate
```

This moves mod tables to the new table versions. New columns get schema defaults, so review them.

```bash
./packtool build
```

## Schema matching

RPFM reads and writes tables through a per-game schema from
https://github.com/Frodo45127/rpfm-schemas. The gaming laptop's RPFM keeps its own copy, updated by
**Check Schema Updates**. This project pins a copy in `schema/`, and `schema/SCHEMA_SOURCE.txt`
records its commit.

`packtool check` proves that the pinned schema matches the game. Every table extracted from the
installed game carries its table version in line 2 of the TSV. `check` fails if the pinned schema
does not know that exact version or cannot decode the file. A passing check on a fresh vanilla
extract therefore means the schema matches that game version, for every table the mod uses.

If RPFM on the gaming laptop cannot open a table right after a patch, its schema has not been updated for
that patch yet. Run **Check Schema Updates** again later.

## Conventions

- Mod table file names start with `!`, e.g. `mod/db/land_units_tables/!my_mod_units.tsv`. Tables
  load in alphabetical file-name order and the first row with a given key wins, so `!` sorts before
  vanilla's `data__`. Never name a mod table `data__`, because it would replace the whole vanilla
  table. `check` enforces both rules.
- TSVs use tab-separated values with no quoting. Keep line 1 (column names) and line 2
  (`#table;version;path`) unchanged. Spreadsheet programs can add quotes or change number formats, so check the git diff after editing
  in one.

## packtool commands

| command | what it does |
|---|---|
| `check` | validate vanilla + mod TSVs against the schema; mod table versions vs vanilla; naming; duplicate keys |
| `build [--force]` | check, pack `mod/` into `build/<pack_name>`, verify by decoding it back |
| `new-table <table> <file> [--rows N] [--version V]` | create a mod TSV with the right header (vanilla's version by default) |
| `schema-info <table>...` | versions, columns, keys and references the schema knows |
| `migrate [--dry-run]` | rewrite mod tables to the vanilla table version |
| `diff <old> <new>` | compare two vanilla extracts; report what changed and what it means for the mod |
| `dump <pack> <dir>` | decode a .pack's tables back to TSV |

All commands take `-p <path/to/project.toml>` (default `./project.toml`).
