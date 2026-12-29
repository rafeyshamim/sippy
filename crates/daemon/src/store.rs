//! Everything that must survive a crash.

use crate::project::Record;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use sippy_core::proto::{Item, ItemKind};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

/// Raised with every step in [`STEPS`].
const VERSION: i64 = 1;

/// What brings a database one version further; the first one leads from version 1 to 2. A
/// published step is never changed. New databases get [`SCHEMA`], which is always the latest.
/// Fields inside the JSON of a task need no step: they have a default.
const STEPS: [&str; VERSION as usize - 1] = [];

const SCHEMA: &str = "
CREATE TABLE project(id INTEGER PRIMARY KEY, root TEXT NOT NULL UNIQUE, trusted TEXT,
                     chat INTEGER NOT NULL DEFAULT 1, brain TEXT);
CREATE TABLE item(id INTEGER PRIMARY KEY, project INTEGER NOT NULL, chat INTEGER NOT NULL,
                  kind TEXT NOT NULL, text TEXT NOT NULL);
CREATE INDEX item_chat ON item(project, chat);
CREATE TABLE task(project INTEGER NOT NULL, id INTEGER NOT NULL, data TEXT NOT NULL,
                  PRIMARY KEY(project, id));
CREATE TABLE log(id INTEGER PRIMARY KEY, project INTEGER NOT NULL, task INTEGER NOT NULL,
                 line TEXT NOT NULL);
CREATE INDEX log_task ON log(project, task);
CREATE TABLE proc(pid INTEGER PRIMARY KEY, mark TEXT NOT NULL);
";

pub struct Store(Connection);

pub struct ProjectRow {
    pub id: i64,
    /// The project settings the user agreed to, as JSON.
    pub trusted: Option<String>,
    pub chat: i64,
    /// The session id of the conversation.
    pub brain: Option<String>,
}

/// Brings the database to the latest version; an old one is copied first. All or nothing.
fn upgrade(db: &Connection, file: &Path, schema: &str, steps: &[&str]) -> Result<()> {
    let latest = steps.len() as i64 + 1;
    let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    ensure!(
        version <= latest,
        "the database was written by a newer sippy; install that one again. Nothing was changed"
    );
    if version == latest {
        return Ok(());
    }
    let sql = if version == 0 {
        schema.to_owned()
    } else {
        let copy = file.with_extension(format!("v{version}.db"));
        // Left by an attempt that failed; the database is still the same.
        let _ = fs::remove_file(&copy);
        let name = copy.to_str().context("the path is not UTF-8")?;
        // Unlike a copy of the file this has everything, also what is only in the journal.
        db.execute("VACUUM INTO ?1", [name])
            .with_context(|| format!("cannot copy the database to {name} before the update"))?;
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o600))?;
        steps[version as usize - 1..].join(";\n")
    };
    let all = format!("BEGIN;{sql};PRAGMA user_version={latest};COMMIT;");
    if let Err(e) = db.execute_batch(&all) {
        let _ = db.execute_batch("ROLLBACK");
        return Err(e).context("cannot update the database; it is as it was before");
    }
    Ok(())
}

impl Store {
    pub fn open(file: &Path) -> Result<Self> {
        let db =
            Connection::open(file).with_context(|| format!("cannot open {}", file.display()))?;
        fs::set_permissions(file, fs::Permissions::from_mode(0o600))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        // Safe against a crash of sippy; a power cut may lose the last moments.
        db.pragma_update(None, "synchronous", "NORMAL")?;
        upgrade(&db, file, SCHEMA, &STEPS)?;
        Ok(Self(db))
    }

    pub fn project(&self, root: &str) -> Result<ProjectRow> {
        self.0.execute("INSERT OR IGNORE INTO project(root) VALUES (?1)", [root])?;
        let sql = "SELECT id, trusted, chat, brain FROM project WHERE root = ?1";
        Ok(self.0.query_row(sql, [root], |r| {
            Ok(ProjectRow { id: r.get(0)?, trusted: r.get(1)?, chat: r.get(2)?, brain: r.get(3)? })
        })?)
    }

    /// The projects the user agreed to, by name of the folder.
    pub fn trusted(&self) -> Result<Vec<(i64, String)>> {
        let mut q = self.0.prepare("SELECT id, root FROM project WHERE trusted IS NOT NULL")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_project(&self, p: &ProjectRow) -> Result<()> {
        let sql = "UPDATE project SET trusted = ?2, chat = ?3, brain = ?4 WHERE id = ?1";
        self.0.prepare_cached(sql)?.execute(params![p.id, p.trusted, p.chat, p.brain])?;
        Ok(())
    }

    pub fn add_item(&self, p: &ProjectRow, item: &Item) -> Result<()> {
        let kind = serde_json::to_string(&item.kind)?;
        let sql = "INSERT INTO item(project, chat, kind, text) VALUES (?1, ?2, ?3, ?4)";
        self.0.prepare_cached(sql)?.execute(params![p.id, p.chat, kind, item.text])?;
        Ok(())
    }

    /// The last items of the current conversation, oldest first.
    pub fn items(&self, p: &ProjectRow, max: u32) -> Result<Vec<Item>> {
        let sql = "SELECT kind, text FROM item WHERE project = ?1 AND chat = ?2 ORDER BY id DESC LIMIT ?3";
        let mut q = self.0.prepare_cached(sql)?;
        let rows = q.query_map(params![p.id, p.chat, max], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut items = Vec::new();
        for row in rows {
            let (kind, text) = row?;
            let kind = serde_json::from_str(&kind).unwrap_or(ItemKind::Info);
            items.push(Item { kind, text });
        }
        items.reverse();
        Ok(items)
    }

    pub fn save_task(&self, project: i64, t: &Record) -> Result<()> {
        let sql = "INSERT OR REPLACE INTO task(project, id, data) VALUES (?1, ?2, ?3)";
        let data = serde_json::to_string(t)?;
        self.0.prepare_cached(sql)?.execute(params![project, t.task.id, data])?;
        Ok(())
    }

    pub fn tasks(&self, project: i64) -> Result<Vec<Record>> {
        let mut q = self.0.prepare("SELECT data FROM task WHERE project = ?1 ORDER BY id")?;
        let rows = q.query_map([project], |r| r.get::<_, String>(0))?;
        rows.map(|r| serde_json::from_str(&r?).context("a task in the database is damaged"))
            .collect()
    }

    pub fn log(&self, project: i64, task: u32, line: &str) -> Result<()> {
        let sql = "INSERT INTO log(project, task, line) VALUES (?1, ?2, ?3)";
        self.0.prepare_cached(sql)?.execute(params![project, task, line])?;
        Ok(())
    }

    pub fn log_of(&self, project: i64, task: u32) -> Result<Vec<String>> {
        let sql = "SELECT line FROM (SELECT id, line FROM log WHERE project = ?1 AND task = ?2
                   ORDER BY id DESC LIMIT 2000) ORDER BY id";
        let mut q = self.0.prepare_cached(sql)?;
        let rows = q.query_map(params![project, task], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Remembers an agent process, to end it after a crash of the daemon.
    pub fn add_proc(&self, pid: u32) -> Result<()> {
        if let Some(mark) = proc_mark(pid) {
            let sql = "INSERT OR REPLACE INTO proc(pid, mark) VALUES (?1, ?2)";
            self.0.execute(sql, params![pid, mark])?;
        }
        Ok(())
    }

    pub fn remove_proc(&self, pid: u32) -> Result<()> {
        self.0.execute("DELETE FROM proc WHERE pid = ?1", [pid])?;
        Ok(())
    }

    /// The processes a crashed daemon left behind that still run.
    pub fn take_procs(&self) -> Result<Vec<u32>> {
        let mut q = self.0.prepare("SELECT pid, mark FROM proc")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))?;
        let all = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        self.0.execute("DELETE FROM proc", [])?;
        Ok(all
            .into_iter()
            .filter(|(p, m)| proc_mark(*p).as_ref() == Some(m))
            .map(|x| x.0)
            .collect())
    }
}

/// Tells a process from a later one with the same number: this boot, and its start time.
fn proc_mark(pid: u32) -> Option<String> {
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name in parentheses may hold anything, so count from its end.
    let start = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?;
    Some(format!("{} {start}", boot.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_database_is_copied_and_brought_forward() {
        let dir = std::env::temp_dir().join(format!("sippy-store-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sippy.db");
        let row = |db: &Connection| -> (i64, String) {
            let version = db.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
            (version, db.query_row("SELECT root FROM project", [], |r| r.get(0)).unwrap())
        };
        let store = Store::open(&file).unwrap();
        store.project("/a").unwrap();
        let db = store.0;
        // A step that fails halfway changes nothing.
        let steps = ["ALTER TABLE project ADD x INTEGER; ALTER TABLE nothing ADD y INTEGER"];
        let e = upgrade(&db, &file, SCHEMA, &steps).unwrap_err();
        assert!(e.to_string().contains("as it was before"), "{e:#}");
        assert_eq!(row(&db), (1, "/a".into()));
        assert!(db.prepare("SELECT x FROM project").is_err());
        // Two versions at once.
        let steps = ["ALTER TABLE project ADD x INTEGER", "ALTER TABLE project ADD y INTEGER"];
        upgrade(&db, &file, SCHEMA, &steps).unwrap();
        assert_eq!(row(&db), (3, "/a".into()));
        assert!(db.prepare("SELECT x, y FROM project").is_ok());
        let copy = dir.join("sippy.v1.db");
        assert_eq!(fs::metadata(&copy).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(row(&Connection::open(&copy).unwrap()), (1, "/a".into()));
        // This sippy is older than the database now.
        drop(db);
        let e = Store::open(&file).err().unwrap();
        assert!(e.to_string().contains("newer sippy"), "{e:#}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
