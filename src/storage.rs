use anyhow::{ensure, Result};
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    path::Path,
    ptr,
};

type Handle = *mut c_void;
#[cfg_attr(windows, link(name = "winsqlite3"))]
#[cfg_attr(not(windows), link(name = "sqlite3"))]
extern "C" {
    fn sqlite3_open_v2(
        path: *const c_char,
        db: *mut Handle,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close(db: Handle) -> c_int;
    fn sqlite3_errmsg(db: Handle) -> *const c_char;
    fn sqlite3_prepare_v2(
        db: Handle,
        sql: *const c_char,
        n: c_int,
        stmt: *mut Handle,
        tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_bind_text(
        stmt: Handle,
        i: c_int,
        text: *const c_char,
        len: c_int,
        drop: Option<unsafe extern "C" fn(Handle)>,
    ) -> c_int;
    fn sqlite3_step(stmt: Handle) -> c_int;
    fn sqlite3_column_text(stmt: Handle, i: c_int) -> *const c_char;
    fn sqlite3_finalize(stmt: Handle) -> c_int;
    fn sqlite3_busy_timeout(db: Handle, ms: c_int) -> c_int;
}
pub struct Database(Handle);
struct Statement(Handle);
impl Drop for Statement {
    fn drop(&mut self) {
        unsafe {
            sqlite3_finalize(self.0);
        }
    }
}
impl Drop for Database {
    fn drop(&mut self) {
        unsafe {
            sqlite3_close(self.0);
        }
    }
}
impl Database {
    pub fn open(root: &Path, write: bool) -> Result<Self> {
        let dir = root.join(".void");
        if write {
            std::fs::create_dir_all(&dir)?;
        }
        let path = dir.join("library.sqlite3");
        let path = CString::new(
            path.to_str()
                .ok_or_else(|| anyhow::anyhow!("Invalid database path"))?,
        )?;
        let mut db = Self(ptr::null_mut());
        let rc = unsafe {
            sqlite3_open_v2(
                path.as_ptr(),
                &mut db.0,
                if write { 6 } else { 1 },
                ptr::null(),
            )
        };
        ensure!(!db.0.is_null(), "Cannot open SQLite");
        db.check(rc)?;
        db.check(unsafe { sqlite3_busy_timeout(db.0, 3000) })?;
        if write {
            db.query("CREATE TABLE IF NOT EXISTS library(id INTEGER PRIMARY KEY, snapshot TEXT NOT NULL)",&[])?;
            db.query(
                "CREATE TABLE IF NOT EXISTS playlists(name TEXT PRIMARY KEY, items TEXT NOT NULL)",
                &[],
            )?;
        }
        Ok(db)
    }
    fn check(&self, rc: c_int) -> Result<()> {
        ensure!(
            rc == 0,
            "SQLite: {}",
            unsafe { CStr::from_ptr(sqlite3_errmsg(self.0)) }.to_string_lossy()
        );
        Ok(())
    }
    pub fn query(&self, sql: &str, args: &[&str]) -> Result<Vec<String>> {
        let sql = CString::new(sql)?;
        // Bound strings outlive the statement, including on early return.
        let values = args
            .iter()
            .map(|s| CString::new(*s))
            .collect::<Result<Vec<_>, _>>()?;
        let mut stmt = Statement(ptr::null_mut());
        self.check(unsafe {
            sqlite3_prepare_v2(self.0, sql.as_ptr(), -1, &mut stmt.0, ptr::null_mut())
        })?;
        ensure!(!stmt.0.is_null(), "Empty SQL");
        for (i, value) in values.iter().enumerate() {
            self.check(unsafe {
                sqlite3_bind_text(stmt.0, i as i32 + 1, value.as_ptr(), -1, None)
            })?;
        }
        let mut rows = Vec::new();
        loop {
            match unsafe { sqlite3_step(stmt.0) } {
                101 => return Ok(rows),
                100 => {
                    let value = unsafe { sqlite3_column_text(stmt.0, 0) };
                    ensure!(!value.is_null(), "Missing SQLite value");
                    rows.push(unsafe { CStr::from_ptr(value) }.to_str()?.to_owned());
                }
                rc => self.check(rc)?,
            }
        }
    }
    pub fn transaction(&self, f: impl FnOnce() -> Result<()>) -> Result<()> {
        self.query("BEGIN IMMEDIATE", &[])?;
        if let Err(err) = f() {
            self.query("ROLLBACK", &[])?;
            return Err(err);
        }
        self.query("COMMIT", &[])?;
        Ok(())
    }
}
