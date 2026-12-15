use anyhow::{Context, Result};
use rusqlite::Connection;
use std::path::Path;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS repos(
  id INTEGER PRIMARY KEY,
  name TEXT UNIQUE NOT NULL,
  path TEXT NOT NULL,
  rebuild_key TEXT
);
CREATE TABLE IF NOT EXISTS branches(
  id INTEGER PRIMARY KEY,
  repo_id INTEGER NOT NULL,
  name TEXT NOT NULL,
  tip TEXT,
  indexed_tip TEXT,
  kind TEXT NOT NULL DEFAULT 'branch',
  ref TEXT,
  UNIQUE(repo_id, name)
);
CREATE TABLE IF NOT EXISTS commits(
  repo_id INTEGER NOT NULL,
  sha TEXT NOT NULL,
  parents TEXT NOT NULL,
  author TEXT,
  time INTEGER,
  subject TEXT,
  norm_subject TEXT,
  body TEXT,
  files TEXT,
  patch_id TEXT,
  pr INTEGER,
  work_items TEXT,
  change_id INTEGER,
  class_id INTEGER,
  variant INTEGER NOT NULL DEFAULT 0,
  brought TEXT,
  PRIMARY KEY(repo_id, sha)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS commits_change ON commits(change_id);
CREATE TABLE IF NOT EXISTS branch_commits(
  branch_id INTEGER NOT NULL,
  sha TEXT NOT NULL,
  fp INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(branch_id, sha)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS branch_commits_sha ON branch_commits(sha, branch_id);
CREATE TABLE IF NOT EXISTS changes(
  id INTEGER PRIMARY KEY,
  repo_id INTEGER NOT NULL,
  key TEXT NOT NULL,
  title TEXT NOT NULL,
  work_items TEXT,
  prs TEXT,
  first_time INTEGER,
  last_time INTEGER,
  files TEXT,
  summary TEXT,
  keywords TEXT,
  variant INTEGER NOT NULL DEFAULT 0,
  UNIQUE(repo_id, key)
);
CREATE VIRTUAL TABLE IF NOT EXISTS changes_fts USING fts5(
  key, title, keywords, summary, subjects, files,
  tokenize = 'unicode61 remove_diacritics 2'
);
CREATE TABLE IF NOT EXISTS enrich_cache(
  repo TEXT NOT NULL,
  key TEXT NOT NULL,
  summary TEXT NOT NULL,
  keywords TEXT NOT NULL,
  PRIMARY KEY(repo, key)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS work_items(
  repo TEXT NOT NULL,
  id INTEGER NOT NULL,
  title TEXT NOT NULL,
  type TEXT,
  state TEXT,
  PRIMARY KEY(repo, id)
) WITHOUT ROWID;
"#;

/// Columns added after the first release: (table, column, definition).
const ADDED_COLUMNS: [(&str, &str, &str); 6] = [
    ("repos", "rebuild_key", "TEXT"),
    ("branches", "kind", "TEXT NOT NULL DEFAULT 'branch'"),
    ("branches", "ref", "TEXT"),
    ("commits", "variant", "INTEGER NOT NULL DEFAULT 0"),
    ("changes", "variant", "INTEGER NOT NULL DEFAULT 0"),
    ("commits", "brought", "TEXT"),
];

fn migrate(conn: &Connection) -> Result<()> {
    for (table, column, def) in ADDED_COLUMNS {
        let has: bool = conn.query_row(
            &format!("SELECT COUNT(*) > 0 FROM pragma_table_info('{table}') WHERE name = ?1"),
            [column],
            |r| r.get(0),
        )?;
        if !has {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {def}"))?;
        }
    }
    Ok(())
}

pub fn open(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-8000; PRAGMA busy_timeout=5000;",
    )?;
    conn.execute_batch(SCHEMA)?;
    migrate(&conn)?;
    Ok(conn)
}
