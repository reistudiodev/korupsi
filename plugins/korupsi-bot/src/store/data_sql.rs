//! SQL for the data viewer (`view_data_table`): a query over a CSV/TSV (loaded
//! as the table `data`) or over a SQLite database opened read-only, through
//! the `sqlite3` command-line shell, so no database engine is linked in.
//! The answer comes back as CSV with a header row, like any other table card.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// File endings read as a SQLite database rather than as text.
pub fn is_database(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".sqlite", ".sqlite3", ".db", ".db3"].iter().any(|e| lower.ends_with(e))
}

/// The `sqlite3` shell: `/usr/bin/sqlite3` first on macOS (some PATHs put an
/// old Android SDK copy ahead of it), else the one on PATH.
fn sqlite3() -> PathBuf {
    let system = Path::new("/usr/bin/sqlite3");
    if system.is_file() {
        system.to_path_buf()
    } else {
        PathBuf::from("sqlite3")
    }
}

fn run(mut cmd: Command) -> Result<String, String> {
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "SQL needs the `sqlite3` command-line shell, which isn't installed here.".to_string()
        } else {
            format!("Couldn't run sqlite3: {e}")
        }
    })?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() || stderr.trim_start().starts_with("Error") || stderr.contains("Parse error") {
        let why = stderr.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("the query failed");
        return Err(format!("SQL error: {why}"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Runs `sql` against the database at `db` (read-only).
pub fn query_database(db: &Path, sql: &str) -> Result<String, String> {
    let mut cmd = Command::new(sqlite3());
    cmd.args(["-readonly", "-bail", "-csv", "-header"]).arg(db).arg(sql);
    run(cmd)
}

/// Runs `sql` against `text` (CSV, or TSV when its header has tabs and no
/// commas) loaded as the table `data`.
pub fn query_text(text: &str, sql: &str) -> Result<String, String> {
    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let tabs = first.contains('\t') && !first.contains(',');
    let mut tag = [0u8; 6];
    let _ = getrandom::fill(&mut tag);
    let tag: String = tag.iter().map(|b| format!("{b:02x}")).collect();
    let tmp = std::env::temp_dir().join(format!("kbot-data-{}-{tag}.{}", std::process::id(), if tabs { "tsv" } else { "csv" }));
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(sqlite3());
    cmd.args(["-bail", "-csv", "-header", ":memory:"])
        .args(["-cmd", if tabs { ".mode tabs" } else { ".mode csv" }])
        .arg("-cmd")
        .arg(format!(".import \"{}\" data", tmp.display()))
        .args(["-cmd", ".mode csv"])
        .arg(sql);
    let out = run(cmd);
    let _ = std::fs::remove_file(&tmp);
    out
}

/// The tables of the database at `db`, for a bot that hasn't looked yet.
pub const LIST_TABLES: &str = "SELECT name, type FROM sqlite_master WHERE type IN ('table','view') ORDER BY name";

#[cfg(test)]
mod tests {
    use super::*;

    fn have_sqlite() -> bool {
        Command::new(sqlite3()).arg("-version").output().is_ok_and(|o| o.status.success())
    }

    #[test]
    fn sql_runs_over_a_csv_as_the_data_table() {
        if !have_sqlite() {
            return;
        }
        let csv = "city,sales\nJakarta,120\nBandung,80\nJakarta,30\n";
        let out = query_text(csv, "SELECT city, SUM(sales) AS total FROM data GROUP BY city ORDER BY total DESC").unwrap();
        assert_eq!(out.trim().replace("\r\n", "\n"), "city,total\nJakarta,150\nBandung,80");
        let tsv = "a\tb\n1\t2\n";
        assert_eq!(query_text(tsv, "SELECT b FROM data").unwrap().trim().replace("\r\n", "\n"), "b\n2");
        assert!(query_text(csv, "SELEC nope").unwrap_err().starts_with("SQL error"));
    }

    #[test]
    fn a_database_opens_read_only() {
        if !have_sqlite() {
            return;
        }
        let db = std::env::temp_dir().join(format!("kbot-data-test-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let mut make = Command::new(sqlite3());
        make.arg(&db).arg("CREATE TABLE t(x); INSERT INTO t VALUES (1),(2);");
        run(make).unwrap();
        assert_eq!(query_database(&db, "SELECT COUNT(*) AS n FROM t").unwrap().trim().replace("\r\n", "\n"), "n\n2");
        assert!(query_database(&db, "DELETE FROM t").is_err(), "read-only");
        assert!(query_database(&db, LIST_TABLES).unwrap().contains("t,table"));
        assert!(is_database("x/Sales.SQLite") && !is_database("x/sales.csv"));
        let _ = std::fs::remove_file(&db);
    }
}
