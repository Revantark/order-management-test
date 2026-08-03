use std::str::FromStr;
use std::time::Duration;

use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};

/// Create a connection pool with:
/// - foreign keys enforced on every connection (`SQLite` off by default —
///   required for the `order_items` cascade delete)
/// - database file created if missing
/// - migrations applied automatically at startup
///
/// # Errors
///
/// Returns an error if the database file cannot be opened or migrations fail.
pub async fn init_db(database_url: &str) -> Result<SqlitePool, sqlx::Error> {
    ensure_parent_dir(database_url)?;

    let options = SqliteConnectOptions::from_str(database_url)?
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5))
        .create_if_missing(true);

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await?;

    sqlx::migrate!("./migrations").run(&pool).await?;

    Ok(pool)
}

/// `SQLite` creates the database file but not its parent directory.
/// For `sqlite:data/orders.db` that means `data/` must exist.
fn ensure_parent_dir(database_url: &str) -> Result<(), sqlx::Error> {
    let path = database_url.strip_prefix("sqlite:").unwrap_or(database_url);
    if path == ":memory:" {
        return Ok(());
    }
    if let Some(parent) = std::path::Path::new(path).parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(sqlx::Error::Io)?;
    }
    Ok(())
}
