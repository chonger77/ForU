//! SQLite 连接唯一 open 处（§4）。

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::Connection;

use crate::error::{AppError, AppResult};

pub type Db = Arc<Mutex<Connection>>;

/// WAL + NORMAL + busy_timeout + 外键。busy_timeout 是运行时 API，不是 cargo feature。
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            rusqlite::Error::InvalidParameterName(format!("创建数据目录失败: {e}"))
        })?;
    }
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(conn)
}

/// 所有 DB 操作经 spawn_blocking，避免阻塞 tokio worker（§10）。
pub async fn call<T, F>(db: &Db, f: F) -> AppResult<T>
where
    F: FnOnce(&Connection) -> AppResult<T> + Send + 'static,
    T: Send + 'static,
{
    let db = db.clone();
    tokio::task::spawn_blocking(move || {
        let conn = db.lock().map_err(|_| AppError::Db("数据库锁已中毒".into()))?;
        f(&conn)
    })
    .await
    .map_err(|e| AppError::Db(format!("DB 任务失败: {e}")))?
}

/// 事务版本：出错自动回滚。
#[allow(dead_code)]
pub async fn call_tx<T, F>(db: &Db, f: F) -> AppResult<T>
where
    F: FnOnce(&Connection) -> AppResult<T> + Send + 'static,
    T: Send + 'static,
{
    let db = db.clone();
    tokio::task::spawn_blocking(move || {
        let mut conn = db.lock().map_err(|_| AppError::Db("数据库锁已中毒".into()))?;
        let tx = conn.transaction()?;
        // rusqlite 的 Transaction 只实现 Deref（不暴露 &mut Connection，
        // 以避免嵌套事务），因此事务体内只提供不可变连接引用。
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    })
    .await
    .map_err(|e| AppError::Db(format!("DB 事务失败: {e}")))?
}

pub fn kv_get(conn: &Connection, key: &str) -> AppResult<Option<String>> {
    let mut stmt = conn.prepare("SELECT v FROM kv WHERE k = ?1")?;
    let mut rows = stmt.query([key])?;
    if let Some(row) = rows.next()? {
        Ok(Some(row.get(0)?))
    } else {
        Ok(None)
    }
}

pub fn kv_set(conn: &Connection, key: &str, value: &str) -> AppResult<()> {
    conn.execute(
        "INSERT INTO kv(k, v) VALUES(?1, ?2) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        (key, value),
    )?;
    Ok(())
}

pub fn kv_delete(conn: &Connection, key: &str) -> AppResult<()> {
    conn.execute("DELETE FROM kv WHERE k = ?1", [key])?;
    Ok(())
}
