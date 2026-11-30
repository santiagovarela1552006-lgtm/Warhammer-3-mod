//! packtool: builds a Total War mod .pack from TSV tables and keeps it in sync with vanilla.
//!
//! The TSV format is the one RPFM 5.x writes when you export a table as TSV:
//!   line 1: column names
//!   line 2: `#<table_name>;<table_version>;<path inside the pack>`
//!   line 3+: rows
//!
//! Run `packtool --help` for the commands. All paths in project.toml are relative to the folder
//! that holds project.toml.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use serde::Deserialize;
use walkdir::WalkDir;

use rpfm_lib::files::db::DB;
use rpfm_lib::files::table::DecodedData;
use rpfm_lib::files::pack::Pack;
use rpfm_lib::files::{Container, DecodeableExtraData, FileType, RFile, RFileDecoded};
use rpfm_lib::games::pfh_file_type::PFHFileType;
use rpfm_lib::games::supported_games::SupportedGames;
use rpfm_lib::games::GameInfo;
use rpfm_lib::schema::Schema;

const LOC_TABLE_NAMES: [&str; 2] = ["Loc", "Loc PackedFile"];

//---------------------------------------------------------------------------//
// CLI
//---------------------------------------------------------------------------//

#[derive(Parser)]
#[command(version, about = "Build and maintain a Total War mod pack from TSV tables.")]
struct Cli {
    /// Path to project.toml.
    #[arg(short, long, default_value = "project.toml", global = true)]
    project: PathBuf,

    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Validate vanilla and mod TSVs against the schema, and the mod's table versions against vanilla.
    Check,

    /// Run `check`, then pack every file under mod/ into build/<pack_name> and verify the result.
    Build {
        /// Build even if `check` reports errors.
        #[arg(long)]
        force: bool,
    },

    /// Rewrite mod TSVs whose table version differs from the vanilla extract to the vanilla version.
    Migrate {
        /// Only report what would change.
        #[arg(long)]
        dry_run: bool,
    },

    /// Compare two vanilla extracts (folder names under vanilla/) and report what affects the mod.
    Diff {
        old_version: String,
        new_version: String,
    },

    /// Create an empty mod table TSV with the header for the vanilla (or newest known) table version.
    NewTable {
        /// Table name, e.g. units_tables.
        table: String,
        /// File name inside the pack, e.g. !my_mod_units. Prefix with ! so it loads before vanilla.
        file_name: String,
        /// Use this table version instead of the vanilla one.
        #[arg(long)]
        version: Option<i32>,
        /// Add this many placeholder rows filled with schema defaults (string keys made unique).
        #[arg(long, default_value_t = 0)]
        rows: usize,
    },

    /// Show the versions and columns the schema knows for one or more tables.
    SchemaInfo { tables: Vec<String> },

    /// Decode every DB table and loc file in a .pack back to TSV (for checking a build or another mod).
    Dump { pack: PathBuf, out_dir: PathBuf },
}

//---------------------------------------------------------------------------//
// Project config
//---------------------------------------------------------------------------//

#[derive(Deserialize)]
struct ProjectFile {
    /// RPFM game key, e.g. warhammer_3.
    game: String,
    /// Game version on the gaming laptop. Also the folder name under vanilla/.
    game_version: String,
    /// Output file name, e.g. my_mod.pack.
    pack_name: String,
    /// Schema file, relative to the project root.
    schema: PathBuf,
}

struct Project {
    root: PathBuf,
    cfg: ProjectFile,
    schema: Schema,
    games: SupportedGames,
}

impl Project {
    fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let cfg: ProjectFile = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        let root = path.parent().map(Path::to_path_buf).filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| PathBuf::from("."));
        let schema_path = root.join(&cfg.schema);
        let schema = Schema::load(&schema_path, None).map_err(|e| anyhow!("loading schema {}: {e}", schema_path.display()))?;
        let games = SupportedGames::default();
        if games.game(&cfg.game).is_none() {
            let mut keys: Vec<_> = games.games().iter().map(|g| g.key().to_string()).collect();
            keys.sort();
            bail!("unknown game key '{}' in project.toml. Valid keys: {}", cfg.game, keys.join(", "));
        }
        Ok(Self { root, cfg, schema, games })
    }

    fn game(&self) -> &GameInfo {
        self.games.game(&self.cfg.game).expect("checked on load")
    }

    fn vanilla_dir(&self, version: &str) -> PathBuf {
        self.root.join("vanilla").join(version)
    }

    fn mod_dir(&self) -> PathBuf {
        self.root.join("mod")
    }
}

//---------------------------------------------------------------------------//
// Plain-text TSV view (for checks and diffs; does not need the schema)
//---------------------------------------------------------------------------//

struct Tsv {
    path: PathBuf,
    table: String,
    version: i32,
    internal_path: String,
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
}

impl Tsv {
    fn read(path: &Path) -> Result<Self> {
        let mut reader = csv::ReaderBuilder::new()
            .delimiter(b'\t')
            .quoting(false)
            .has_headers(false)
            .flexible(true)
            .from_path(path)
            .with_context(|| format!("opening {}", path.display()))?;
        let mut records = reader.records();
        let columns: Vec<String> = match records.next() {
            Some(r) => r?.iter().map(str::to_owned).collect(),
            None => bail!("{}: empty file", path.display()),
        };
        let meta = match records.next() {
            Some(r) => r?.get(0).unwrap_or_default().to_owned(),
            None => bail!("{}: missing the '#table;version;path' line (line 2). Export it from RPFM as TSV.", path.display()),
        };
        let parts: Vec<&str> = meta.split(';').collect();
        if parts.len() < 3 || !parts[0].starts_with('#') {
            bail!("{}: line 2 should look like '#units_tables;5;db/units_tables/data__', found '{meta}'", path.display());
        }
        let table = parts[0].trim_start_matches('#').to_owned();
        let version = parts[1].parse::<i32>().with_context(|| format!("{}: bad table version '{}'", path.display(), parts[1]))?;
        let internal_path = parts[2].replace('\\', "/");
        let mut rows = Vec::new();
        for r in records {
            let r = r?;
            rows.push(r.iter().map(str::to_owned).collect());
        }
        Ok(Self { path: path.to_path_buf(), table, version, internal_path, columns, rows })
    }

    fn is_loc(&self) -> bool {
        LOC_TABLE_NAMES.contains(&self.table.as_str())
    }

    /// Names of the key columns, from the schema (DB) or "key" (loc). Empty if unknown.
    fn key_columns(&self, schema: &Schema) -> Vec<String> {
        if self.is_loc() {
            return vec!["key".to_owned()];
        }
        let Some(def) = schema.definition_by_name_and_version(&self.table, self.version) else { return vec![] };
        let patches = schema.patches_for_table(&self.table);
        def.fields_processed().iter().filter(|f| f.is_key(patches)).map(|f| f.name().to_owned()).collect()
    }

    /// Rows indexed by key (joined key column values). Falls back to the whole row if there are no keys.
    fn rows_by_key(&self, schema: &Schema) -> BTreeMap<String, BTreeMap<String, String>> {
        let keys = self.key_columns(schema);
        let key_pos: Vec<usize> = keys.iter().filter_map(|k| self.columns.iter().position(|c| c == k)).collect();
        let mut out = BTreeMap::new();
        for row in &self.rows {
            let key = if key_pos.is_empty() {
                row.join("\t")
            } else {
                key_pos.iter().map(|&i| row.get(i).map(String::as_str).unwrap_or("")).collect::<Vec<_>>().join(" | ")
            };
            let map = self.columns.iter().cloned().zip(row.iter().cloned()).collect();
            out.insert(key, map);
        }
        out
    }
}

fn tsv_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = WalkDir::new(dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file() && e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("tsv")))
        .map(|e| e.into_path())
        .collect();
    v.sort();
    v
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

/// Path inside the pack for a file under mod/: the path relative to mod/, minus `.tsv`.
fn mod_internal_path(mod_dir: &Path, file: &Path) -> String {
    let r = rel(mod_dir, file);
    r.strip_suffix(".tsv").or_else(|| r.strip_suffix(".TSV")).unwrap_or(&r).to_owned()
}

/// Vanilla table versions: table name -> set of versions seen in the extract.
fn vanilla_versions(tsvs: &[Tsv]) -> BTreeMap<String, BTreeSet<i32>> {
    let mut m: BTreeMap<String, BTreeSet<i32>> = BTreeMap::new();
    for t in tsvs.iter().filter(|t| !t.is_loc()) {
        m.entry(t.table.clone()).or_default().insert(t.version);
    }
    m
}

fn read_all(dir: &Path) -> Result<Vec<Tsv>> {
    tsv_files(dir).iter().map(|p| Tsv::read(p)).collect()
}

//---------------------------------------------------------------------------//
// check
//---------------------------------------------------------------------------//

#[derive(Default)]
struct Findings {
    errors: Vec<String>,
    warnings: Vec<String>,
}

fn check(p: &Project) -> Result<Findings> {
    let mut f = Findings::default();
    let schema_opt = Some(p.schema.clone());

    // Vanilla extract.
    let vdir = p.vanilla_dir(&p.cfg.game_version);
    let vanilla = if vdir.is_dir() { read_all(&vdir)? } else { vec![] };
    if vanilla.is_empty() {
        f.warnings.push(format!(
            "no vanilla TSVs in {}: can't confirm the mod's table versions match game version {}",
            rel(&p.root, &vdir),
            p.cfg.game_version
        ));
    }
    for t in &vanilla {
        if t.is_loc() {
            continue;
        }
        match p.schema.definitions_by_table_name(&t.table) {
            None => f.errors.push(format!("vanilla {}: table '{}' is not in the schema at all", rel(&p.root, &t.path), t.table)),
            Some(defs) if !defs.iter().any(|d| *d.version() == t.version) => f.errors.push(format!(
                "vanilla {}: schema has no definition for {} v{} (it knows {:?}). The schema is older than the game: update it (see README).",
                rel(&p.root, &t.path),
                t.table,
                t.version,
                defs.iter().map(|d| *d.version()).collect::<Vec<_>>()
            )),
            Some(_) => {
                if let Err(e) = RFile::tsv_import_from_path(&t.path, &schema_opt) {
                    f.errors.push(format!("vanilla {}: does not decode with the schema: {e}", rel(&p.root, &t.path)));
                }
            }
        }
    }
    let vv = vanilla_versions(&vanilla);

    // Mod tables.
    let mdir = p.mod_dir();
    let mod_tsvs = tsv_files(&mdir);
    if mod_tsvs.is_empty() {
        f.warnings.push("mod/ has no TSV files yet".to_owned());
    }
    let mut seen_paths: HashMap<String, PathBuf> = HashMap::new();
    for path in &mod_tsvs {
        let shown = rel(&p.root, path);
        let t = match Tsv::read(path) {
            Ok(t) => t,
            Err(e) => {
                f.errors.push(format!("{e:#}"));
                continue;
            }
        };
        let internal = mod_internal_path(&mdir, path);
        if let Some(prev) = seen_paths.insert(internal.to_lowercase(), path.clone()) {
            f.errors.push(format!("{shown}: same pack path '{internal}' as {}", rel(&p.root, &prev)));
        }

        if t.is_loc() {
            if !internal.starts_with("text/") || !internal.ends_with(".loc") {
                f.errors.push(format!("{shown}: loc files must live under mod/text/ and be named <name>.loc.tsv"));
            }
        } else {
            let parts: Vec<&str> = internal.split('/').collect();
            if parts.len() != 3 || parts[0] != "db" || parts[1] != t.table {
                f.errors.push(format!("{shown}: a {} table must be at mod/db/{}/<file_name>.tsv", t.table, t.table));
            }
            let file_name = parts.last().copied().unwrap_or("");
            if file_name == "data__" {
                f.errors.push(format!("{shown}: named data__, which would replace the whole vanilla table. Use a unique name such as !my_mod_{}", t.table.trim_end_matches("_tables")));
            } else if file_name >= "data__" {
                f.warnings.push(format!("{shown}: '{file_name}' sorts after vanilla's data__, so vanilla rows with the same key win. Prefix the name with ! to override them."));
            }
            match vv.get(&t.table) {
                Some(versions) if !versions.contains(&t.version) => f.errors.push(format!(
                    "{shown}: table version {} but vanilla {} has {:?}. Run `packtool migrate`.",
                    t.version, p.cfg.game_version, versions
                )),
                None if !vanilla.is_empty() => f.warnings.push(format!(
                    "{shown}: no vanilla {} in vanilla/{}/, so its version can't be checked. Extract that table too.",
                    t.table, p.cfg.game_version
                )),
                _ => {}
            }
        }

        // Full decode with the schema (catches bad values, wrong column names, unknown versions).
        if let Err(e) = RFile::tsv_import_from_path(path, &schema_opt) {
            f.errors.push(format!("{shown}: does not import: {e}"));
            continue;
        }

        // Duplicate keys inside the same file.
        let keys = t.key_columns(&p.schema);
        if !keys.is_empty() {
            let by_key = t.rows_by_key(&p.schema);
            if by_key.len() != t.rows.len() {
                f.errors.push(format!("{shown}: {} rows but only {} distinct keys ({})", t.rows.len(), by_key.len(), keys.join(", ")));
            }
        }
    }
    Ok(f)
}

fn print_findings(f: &Findings) {
    for w in &f.warnings {
        println!("warning: {w}");
    }
    for e in &f.errors {
        println!("ERROR:   {e}");
    }
    println!("check: {} error(s), {} warning(s)", f.errors.len(), f.warnings.len());
}

//---------------------------------------------------------------------------//
// build
//---------------------------------------------------------------------------//

fn build(p: &Project, force: bool) -> Result<()> {
    let f = check(p)?;
    print_findings(&f);
    if !f.errors.is_empty() && !force {
        bail!("not building because check found errors (use --force to build anyway)");
    }

    let game = p.game();
    let mut pack = Pack::new_with_name_and_version(&p.cfg.pack_name, game.pfh_version_by_file_type(PFHFileType::Mod));
    pack.set_pfh_file_type(PFHFileType::Mod);

    let schema_opt = Some(p.schema.clone());
    let mdir = p.mod_dir();
    let mut added = Vec::new();
    for entry in WalkDir::new(&mdir).into_iter().filter_map(|e| e.ok()).filter(|e| e.file_type().is_file()) {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy();
        if name.starts_with('.') || name.eq_ignore_ascii_case("README.md") {
            continue;
        }
        let is_tsv = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("tsv"));
        let internal = if is_tsv { mod_internal_path(&mdir, path) } else { rel(&mdir, path) };
        let mut file = if is_tsv {
            let imported = RFile::tsv_import_from_path(path, &schema_opt).map_err(|e| anyhow!("{}: {e}", path.display()))?;
            RFile::new_from_decoded(imported.decoded()?, 0, &internal)
        } else {
            let data = fs::read(path)?;
            let mut f = RFile::new_from_vec(&data, FileType::Unknown, 0, &internal);
            let _ = f.guess_file_type();
            f
        };
        if is_tsv {
            let _ = file.guess_file_type();
        }
        pack.insert(file).map_err(|e| anyhow!("adding {internal}: {e}"))?;
        added.push(internal);
    }
    if added.is_empty() {
        bail!("nothing to pack: mod/ is empty");
    }

    let out_dir = p.root.join("build");
    fs::create_dir_all(&out_dir)?;
    let out = out_dir.join(&p.cfg.pack_name);
    pack.save(Some(&out), game, &None).map_err(|e| anyhow!("saving {}: {e}", out.display()))?;

    // Re-open what we wrote and decode every table, so a broken pack never leaves this machine.
    let summary = verify_pack(&out, game, &p.schema)?;
    println!("\nbuilt {} ({} bytes, {:?}, {} files):", rel(&p.root, &out), fs::metadata(&out)?.len(), game.pfh_version_by_file_type(PFHFileType::Mod), added.len());
    for line in summary {
        println!("  {line}");
    }
    Ok(())
}

fn open_pack(path: &Path, game: &GameInfo) -> Result<Pack> {
    Pack::read_and_merge(&[path.to_path_buf()], game, false, false, false).map_err(|e| anyhow!("opening {}: {e}", path.display()))
}

fn verify_pack(path: &Path, game: &GameInfo, schema: &Schema) -> Result<Vec<String>> {
    let mut pack = open_pack(path, game)?;
    let mut extra = DecodeableExtraData::default();
    extra.set_schema(Some(schema));
    extra.set_game_info(Some(game));
    let extra = Some(extra);
    let mut lines = Vec::new();
    let mut paths: Vec<String> = pack.files().keys().cloned().collect();
    paths.sort();
    for path in paths {
        let file = pack.files_mut().get_mut(&path).expect("listed");
        match file.file_type() {
            FileType::DB | FileType::Loc => {
                let decoded = file.decode(&extra, false, true).map_err(|e| anyhow!("{path}: does not decode back: {e}"))?;
                match decoded {
                    Some(RFileDecoded::DB(db)) => lines.push(format!("{path}  ({} v{}, {} rows)", db.table_name(), db.definition().version(), db.len())),
                    Some(RFileDecoded::Loc(loc)) => lines.push(format!("{path}  (loc, {} rows)", loc.data().len())),
                    _ => lines.push(path.clone()),
                }
            }
            other => lines.push(format!("{path}  ({other:?})")),
        }
    }
    Ok(lines)
}

//---------------------------------------------------------------------------//
// migrate
//---------------------------------------------------------------------------//

fn migrate(p: &Project, dry_run: bool) -> Result<()> {
    let vdir = p.vanilla_dir(&p.cfg.game_version);
    let vanilla = read_all(&vdir)?;
    if vanilla.is_empty() {
        bail!("no vanilla TSVs in {}: extract the tables for game version {} first", rel(&p.root, &vdir), p.cfg.game_version);
    }
    let vv = vanilla_versions(&vanilla);
    let schema_opt = Some(p.schema.clone());
    let mdir = p.mod_dir();
    let backup_root = p.root.join(".migrate-backup");
    let mut changed = 0;

    for path in tsv_files(&mdir) {
        let t = Tsv::read(&path)?;
        if t.is_loc() {
            continue;
        }
        let Some(versions) = vv.get(&t.table) else {
            println!("skip {}: no vanilla {} extracted", rel(&p.root, &path), t.table);
            continue;
        };
        if versions.contains(&t.version) {
            continue;
        }
        let target = *versions.iter().max().expect("non-empty");
        let old_def = p.schema.definition_by_name_and_version(&t.table, t.version)
            .ok_or_else(|| anyhow!("{}: schema has no {} v{}", path.display(), t.table, t.version))?;
        let new_def = p.schema.definition_by_name_and_version(&t.table, target)
            .ok_or_else(|| anyhow!("schema has no {} v{}: update the schema first", t.table, target))?;

        let old_cols: BTreeSet<String> = old_def.fields_processed().iter().map(|f| f.name().to_owned()).collect();
        let new_cols: BTreeSet<String> = new_def.fields_processed().iter().map(|f| f.name().to_owned()).collect();
        let added: Vec<_> = new_cols.difference(&old_cols).cloned().collect();
        let removed: Vec<_> = old_cols.difference(&new_cols).cloned().collect();
        println!("{}: {} v{} -> v{}", rel(&p.root, &path), t.table, t.version, target);
        if !added.is_empty() {
            println!("    new columns (filled with schema defaults, review them): {}", added.join(", "));
        }
        if !removed.is_empty() {
            println!("    removed columns (their values are dropped): {}", removed.join(", "));
        }
        changed += 1;
        if dry_run {
            continue;
        }

        let imported = RFile::tsv_import_from_path(&path, &schema_opt).map_err(|e| anyhow!("{}: {e}", path.display()))?;
        let mut db: DB = match imported.decoded()? {
            RFileDecoded::DB(db) => db.clone(),
            _ => bail!("{}: not a DB table", path.display()),
        };
        db.update(new_def);

        let backup = backup_root.join(format!("v{}", t.version)).join(rel(&mdir, &path));
        fs::create_dir_all(backup.parent().expect("has parent"))?;
        fs::copy(&path, &backup)?;

        let internal = mod_internal_path(&mdir, &path);
        let mut out = RFile::new_from_decoded(&RFileDecoded::DB(db), 0, &internal);
        out.tsv_export_to_path(&path, &p.schema, false).map_err(|e| anyhow!("writing {}: {e}", path.display()))?;
        println!("    rewritten (old copy in {})", rel(&p.root, &backup));
    }
    println!("migrate: {} file(s) {}", changed, if dry_run { "would change (dry run)" } else { "rewritten" });
    Ok(())
}

//---------------------------------------------------------------------------//
// diff
//---------------------------------------------------------------------------//

const MAX_LISTED: usize = 50;

fn diff(p: &Project, old_v: &str, new_v: &str) -> Result<()> {
    let old_dir = p.vanilla_dir(old_v);
    let new_dir = p.vanilla_dir(new_v);
    for d in [&old_dir, &new_dir] {
        if !d.is_dir() {
            bail!("{} does not exist", d.display());
        }
    }
    let old: BTreeMap<String, Tsv> = read_all(&old_dir)?.into_iter().map(|t| (t.internal_path.clone(), t)).collect();
    let new: BTreeMap<String, Tsv> = read_all(&new_dir)?.into_iter().map(|t| (t.internal_path.clone(), t)).collect();

    let mut md = String::new();
    writeln!(md, "# Vanilla diff {old_v} -> {new_v}\n")?;

    // Per-table summary.
    writeln!(md, "## Tables\n")?;
    writeln!(md, "| file | version | columns | rows added | rows removed | rows changed |")?;
    writeln!(md, "|---|---|---|---|---|---|")?;
    let all_paths: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    let mut details = String::new();
    // changed rows per table name: key -> list of (column, old, new); and removed keys.
    let mut changed_rows: HashMap<String, BTreeMap<String, Vec<(String, String, String)>>> = HashMap::new();
    let mut removed_rows: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut version_changes: BTreeMap<String, (i32, i32)> = BTreeMap::new();

    for path in all_paths {
        match (old.get(path), new.get(path)) {
            (Some(_), None) => writeln!(md, "| {path} | removed in {new_v} | | | | |")?,
            (None, Some(n)) => writeln!(md, "| {path} | new in {new_v} (v{}) | | {} | | |", n.version, n.rows.len())?,
            (Some(o), Some(n)) => {
                let ver = if o.version == n.version { format!("v{}", o.version) } else { format!("**v{} -> v{}**", o.version, n.version) };
                if o.version != n.version && !o.is_loc() {
                    version_changes.insert(o.table.clone(), (o.version, n.version));
                }
                let oc: BTreeSet<&String> = o.columns.iter().collect();
                let nc: BTreeSet<&String> = n.columns.iter().collect();
                let cols_added: Vec<&&String> = nc.difference(&oc).collect();
                let cols_removed: Vec<&&String> = oc.difference(&nc).collect();
                let mut cols = String::new();
                if !cols_added.is_empty() {
                    write!(cols, "+{} ", cols_added.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", +"))?;
                }
                if !cols_removed.is_empty() {
                    write!(cols, "-{}", cols_removed.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", -"))?;
                }

                let orows = o.rows_by_key(&p.schema);
                let nrows = n.rows_by_key(&p.schema);
                let added: Vec<&String> = nrows.keys().filter(|k| !orows.contains_key(*k)).collect();
                let removed: Vec<&String> = orows.keys().filter(|k| !nrows.contains_key(*k)).collect();
                let mut changed: BTreeMap<String, Vec<(String, String, String)>> = BTreeMap::new();
                for (k, orow) in &orows {
                    if let Some(nrow) = nrows.get(k) {
                        let diffs: Vec<(String, String, String)> = orow.iter()
                            .filter_map(|(c, ov)| nrow.get(c).filter(|nv| *nv != ov).map(|nv| (c.clone(), ov.clone(), nv.clone())))
                            .collect();
                        if !diffs.is_empty() {
                            changed.insert(k.clone(), diffs);
                        }
                    }
                }
                if ver.contains("->") || !cols.is_empty() || !added.is_empty() || !removed.is_empty() || !changed.is_empty() {
                    writeln!(md, "| {path} | {ver} | {} | {} | {} | {} |", cols.trim(), added.len(), removed.len(), changed.len())?;
                }
                if !added.is_empty() || !removed.is_empty() || !changed.is_empty() {
                    writeln!(details, "### {path}\n")?;
                    for k in added.iter().take(MAX_LISTED) {
                        writeln!(details, "- added `{k}`")?;
                    }
                    for k in removed.iter().take(MAX_LISTED) {
                        writeln!(details, "- removed `{k}`")?;
                    }
                    for (k, d) in changed.iter().take(MAX_LISTED) {
                        let s: Vec<String> = d.iter().map(|(c, a, b)| format!("{c}: `{a}` -> `{b}`")).collect();
                        writeln!(details, "- changed `{k}`: {}", s.join("; "))?;
                    }
                    let total = added.len() + removed.len() + changed.len();
                    if total > 3 * MAX_LISTED || added.len() > MAX_LISTED || removed.len() > MAX_LISTED || changed.len() > MAX_LISTED {
                        writeln!(details, "- ... (lists cut at {MAX_LISTED} per kind)")?;
                    }
                    writeln!(details)?;
                }
                let table_key = if o.is_loc() { "Loc".to_owned() } else { o.table.clone() };
                changed_rows.entry(table_key.clone()).or_default().extend(changed);
                removed_rows.entry(table_key).or_default().extend(removed.into_iter().cloned());
            }
            (None, None) => unreachable!(),
        }
    }

    // What this means for the mod.
    let mut impact = String::new();
    let mdir = p.mod_dir();
    for path in tsv_files(&mdir) {
        let t = Tsv::read(&path)?;
        let shown = rel(&p.root, &path);
        let table_key = if t.is_loc() { "Loc".to_owned() } else { t.table.clone() };
        if let Some((a, b)) = version_changes.get(&t.table) {
            writeln!(impact, "- **{shown}**: {} changed v{a} -> v{b}. The mod file is v{}. Set game_version to {new_v} in project.toml, then run `packtool migrate`.", t.table, t.version)?;
        }
        let mine = t.rows_by_key(&p.schema);
        if let Some(ch) = changed_rows.get(&table_key) {
            for (k, d) in ch.iter().filter(|(k, _)| mine.contains_key(*k)) {
                let s: Vec<String> = d.iter().map(|(c, a, b)| format!("{c}: `{a}` -> `{b}`")).collect();
                writeln!(impact, "- {shown}: vanilla changed a row the mod overrides, `{k}`: {}", s.join("; "))?;
            }
        }
        if let Some(rm) = removed_rows.get(&table_key) {
            for k in rm.iter().filter(|k| mine.contains_key(*k)) {
                writeln!(impact, "- {shown}: vanilla removed `{k}`, which the mod still has")?;
            }
        }
    }

    let mut report = String::new();
    writeln!(report, "# Vanilla diff {old_v} -> {new_v}\n")?;
    writeln!(report, "## Impact on the mod\n")?;
    if impact.is_empty() {
        writeln!(report, "Nothing in mod/ touches what changed.\n")?;
    } else {
        writeln!(report, "{impact}")?;
    }
    report.push_str(md.split_once('\n').map(|x| x.1).unwrap_or(""));
    writeln!(report, "\n## Row changes\n\n{details}")?;

    let out = p.root.join("reports").join(format!("diff_{old_v}_to_{new_v}.md"));
    fs::create_dir_all(out.parent().expect("has parent"))?;
    fs::write(&out, &report)?;
    println!("{}", report.split("## Tables").next().unwrap_or(""));
    println!("full report: {}", rel(&p.root, &out));
    Ok(())
}

//---------------------------------------------------------------------------//
// new-table, schema-info, dump
//---------------------------------------------------------------------------//

fn new_table(p: &Project, table: &str, file_name: &str, forced_version: Option<i32>, rows: usize) -> Result<()> {
    let defs = p.schema.definitions_by_table_name(table).ok_or_else(|| anyhow!("schema has no table '{table}'"))?;
    let vanilla = read_all(&p.vanilla_dir(&p.cfg.game_version)).unwrap_or_default();
    let vanilla_version = forced_version.or_else(|| vanilla_versions(&vanilla).get(table).and_then(|v| v.iter().max().copied()));
    let version = match vanilla_version {
        Some(v) => v,
        None => {
            let newest = defs.iter().map(|d| *d.version()).max().ok_or_else(|| anyhow!("no definitions for {table}"))?;
            println!("warning: no vanilla {table} extracted; using the newest version the schema knows (v{newest}). Extract the vanilla table to confirm.");
            newest
        }
    };
    let def = p.schema.definition_by_name_and_version(table, version).ok_or_else(|| anyhow!("schema has no {table} v{version}"))?;
    let patches = p.schema.patches_for_table(table);
    let mut db = DB::new(def, patches, table);
    let key_pos: Vec<usize> = def.fields_processed().iter().enumerate().filter(|(_, f)| f.is_key(patches)).map(|(i, _)| i).collect();
    for i in 0..rows {
        let mut row = db.new_row();
        for &k in &key_pos {
            let unique = format!("{}_{}", file_name.trim_start_matches('!'), i + 1);
            match &mut row[k] {
                DecodedData::StringU8(v) | DecodedData::StringU16(v) | DecodedData::OptionalStringU8(v) | DecodedData::OptionalStringU16(v) => *v = unique,
                DecodedData::I32(v) => *v = i as i32 + 1,
                _ => {}
            }
        }
        db.data_mut().push(row);
    }
    let internal = format!("db/{table}/{file_name}");
    let out = p.mod_dir().join(format!("{internal}.tsv"));
    if out.exists() {
        bail!("{} already exists", out.display());
    }
    let mut f = RFile::new_from_decoded(&RFileDecoded::DB(db), 0, &internal);
    f.tsv_export_to_path(&out, &p.schema, false).map_err(|e| anyhow!("{e}"))?;
    println!("created {} ({table} v{version}, {rows} placeholder row(s))", rel(&p.root, &out));
    Ok(())
}

fn schema_info(p: &Project, tables: &[String]) -> Result<()> {
    for table in tables {
        let Some(defs) = p.schema.definitions_by_table_name(table) else {
            println!("{table}: not in the schema");
            continue;
        };
        let patches = p.schema.patches_for_table(table);
        let mut defs: Vec<_> = defs.iter().collect();
        defs.sort_by_key(|d| std::cmp::Reverse(*d.version()));
        println!("{table}: versions {:?}", defs.iter().map(|d| *d.version()).collect::<Vec<_>>());
        let newest = defs[0];
        println!("  v{} columns (* = key):", newest.version());
        for field in newest.fields_processed() {
            let key = if field.is_key(patches) { "*" } else { " " };
            let reference = field.is_reference(patches).map(|(t, c)| format!(" -> {t}.{c}")).unwrap_or_default();
            println!("   {key} {} : {:?}{reference}", field.name(), field.field_type());
        }
    }
    Ok(())
}

fn dump(p: &Project, pack_path: &Path, out_dir: &Path) -> Result<()> {
    let mut pack = open_pack(pack_path, p.game())?;
    let mut n = 0;
    let mut paths: Vec<String> = pack.files().keys().cloned().collect();
    paths.sort();
    for path in paths {
        let file = pack.files_mut().get_mut(&path).expect("listed");
        if matches!(file.file_type(), FileType::DB | FileType::Loc) {
            let out = out_dir.join(format!("{path}.tsv"));
            file.tsv_export_to_path(&out, &p.schema, false).map_err(|e| anyhow!("{path}: {e}"))?;
            n += 1;
        } else {
            println!("not a table, skipped: {path}");
        }
    }
    println!("dumped {n} table(s) to {}", out_dir.display());
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let p = Project::load(&cli.project)?;
    match cli.command {
        Cmd::Check => {
            let f = check(&p)?;
            print_findings(&f);
            if !f.errors.is_empty() {
                std::process::exit(1);
            }
        }
        Cmd::Build { force } => build(&p, force)?,
        Cmd::Migrate { dry_run } => migrate(&p, dry_run)?,
        Cmd::Diff { old_version, new_version } => diff(&p, &old_version, &new_version)?,
        Cmd::NewTable { table, file_name, version, rows } => new_table(&p, &table, &file_name, version, rows)?,
        Cmd::SchemaInfo { tables } => schema_info(&p, &tables)?,
        Cmd::Dump { pack, out_dir } => dump(&p, &pack, &out_dir)?,
    }
    Ok(())
}
