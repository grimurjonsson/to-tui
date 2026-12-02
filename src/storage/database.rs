use crate::project::DEFAULT_PROJECT_NAME;
use crate::todo::{Priority, TodoItem, TodoList, TodoState};
use crate::utils::paths::get_to_tui_dir;
use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{Connection, params};
use std::path::PathBuf;
use tracing::{debug, trace};
use uuid::Uuid;

pub(crate) fn parse_timestamp(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f")
                .ok()
                .map(|dt| dt.and_utc())
        })
}

fn get_db_path() -> Result<PathBuf> {
    let dir = get_to_tui_dir()?;
    Ok(dir.join("todos.db"))
}

/// Raw data extracted from a database row before conversion to TodoItem
struct TodoRowData {
    id_str: String,
    content: String,
    state_str: String,
    indent_level: usize,
    parent_id_str: Option<String>,
    due_date_str: Option<String>,
    description: Option<String>,
    priority_str: Option<String>,
    collapsed: i32,
    created_at_str: Option<String>,
    updated_at_str: Option<String>,
    completed_at_str: Option<String>,
    deleted_at_str: Option<String>,
}

impl TodoRowData {
    fn from_row(row: &rusqlite::Row) -> rusqlite::Result<Self> {
        let indent_level: i64 = row.get(3)?;
        Ok(Self {
            id_str: row.get(0)?,
            content: row.get(1)?,
            state_str: row.get(2)?,
            indent_level: indent_level as usize,
            parent_id_str: row.get(4)?,
            due_date_str: row.get(5)?,
            description: row.get(6)?,
            priority_str: row.get(7).ok().flatten(),
            collapsed: row.get(8).unwrap_or(0),
            created_at_str: row.get(9).ok(),
            updated_at_str: row.get(10).ok(),
            completed_at_str: row.get(11).ok().flatten(),
            deleted_at_str: row.get(12).ok().flatten(),
        })
    }

    fn into_todo_item(self) -> TodoItem {
        let id = Uuid::parse_str(&self.id_str).unwrap_or_else(|_| Uuid::new_v4());
        let state = TodoState::from_char(self.state_str.chars().next().unwrap_or(' '))
            .unwrap_or(TodoState::Empty);
        let parent_id = self.parent_id_str.and_then(|s| Uuid::parse_str(&s).ok());
        let due_date = self
            .due_date_str
            .and_then(|s| NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok());
        let priority = Priority::from_db_str(self.priority_str.as_deref());

        let mut todo = TodoItem::new(self.content, self.indent_level);
        todo.id = id;
        todo.state = state;
        todo.parent_id = parent_id;
        todo.due_date = due_date;
        todo.description = self.description;
        todo.priority = priority;
        todo.collapsed = self.collapsed != 0;

        if let Some(s) = self.created_at_str
            && let Some(dt) = parse_timestamp(&s)
        {
            todo.created_at = dt;
        }
        if let Some(s) = self.updated_at_str
            && let Some(dt) = parse_timestamp(&s)
        {
            todo.modified_at = dt;
        }
        if let Some(s) = self.completed_at_str {
            todo.completed_at = parse_timestamp(&s);
        }
        if let Some(s) = self.deleted_at_str {
            todo.deleted_at = parse_timestamp(&s);
        }

        todo
    }
}

pub fn get_connection() -> Result<Connection> {
    anyhow::ensure!(
        crate::remote::active().is_none(),
        "This operation is not supported by the remote client; local storage was not used"
    );
    let db_path = get_db_path()?;
    let conn = Connection::open(&db_path)
        .with_context(|| format!("Failed to open database at {db_path:?}"))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

fn add_missing_column(
    conn: &Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
        params![table, column],
        |row| row.get(0),
    )?;
    if !exists {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
            [],
        )
        .with_context(|| format!("Failed to migrate {table}.{column}"))?;
    }
    Ok(())
}

fn migrate_todo_columns(conn: &Connection, table: &str) -> Result<()> {
    for (column, definition) in [
        ("collapsed", "INTEGER NOT NULL DEFAULT 0"),
        ("completed_at", "TEXT"),
        ("deleted_at", "TEXT"),
        ("priority", "TEXT"),
        ("project", "TEXT NOT NULL DEFAULT 'default'"),
    ] {
        add_missing_column(conn, table, column, definition)?;
    }
    conn.execute(
        &format!("UPDATE {table} SET project = ?1 WHERE project IS NULL OR project = ''"),
        [DEFAULT_PROJECT_NAME],
    )?;
    Ok(())
}

pub fn init_database() -> Result<()> {
    if crate::remote::active().is_some() {
        return Ok(());
    }
    let mut connection = get_connection()?;
    let conn = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS todos (
            id TEXT PRIMARY KEY,
            date TEXT NOT NULL,
            content TEXT NOT NULL,
            state TEXT NOT NULL,
            indent_level INTEGER NOT NULL,
            parent_id TEXT,
            due_date TEXT,
            description TEXT,
            priority TEXT,
            collapsed INTEGER NOT NULL DEFAULT 0,
            position INTEGER NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            completed_at TEXT,
            deleted_at TEXT,
            project TEXT NOT NULL DEFAULT 'default'
        )",
        [],
    )?;

    migrate_todo_columns(&conn, "todos")?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_todos_date ON todos(date)",
        [],
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_todos_parent_id ON todos(parent_id)",
        [],
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_todos_project ON todos(project)",
        [],
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_todos_date_project ON todos(date, project)",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS archived_todos (
            id TEXT PRIMARY KEY,
            original_date TEXT NOT NULL,
            archived_at TEXT NOT NULL,
            content TEXT NOT NULL,
            state TEXT NOT NULL,
            indent_level INTEGER NOT NULL,
            parent_id TEXT,
            due_date TEXT,
            description TEXT,
            priority TEXT,
            collapsed INTEGER NOT NULL DEFAULT 0,
            position INTEGER NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            completed_at TEXT,
            deleted_at TEXT,
            project TEXT NOT NULL DEFAULT 'default'
        )",
        [],
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_archived_todos_original_date ON archived_todos(original_date)",
        [],
    )?;

    migrate_todo_columns(&conn, "archived_todos")?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_archived_todos_project ON archived_todos(project)",
        [],
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_archived_todos_date_project ON archived_todos(original_date, project)",
        [],
    )?;

    // Projects table
    conn.execute(
        "CREATE TABLE IF NOT EXISTS projects (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            created_at TEXT NOT NULL
        )",
        [],
    )?;

    // Metadata tables for plugin data storage
    conn.execute(
        "CREATE TABLE IF NOT EXISTS todo_metadata (
            id TEXT PRIMARY KEY,
            todo_id TEXT NOT NULL,
            plugin_name TEXT NOT NULL,
            data TEXT NOT NULL DEFAULT '{}',
            external_id TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(todo_id, plugin_name)
        )",
        [],
    )?;

    add_missing_column(&conn, "todo_metadata", "external_id", "TEXT")?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_todo_metadata_todo ON todo_metadata(todo_id)",
        [],
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_todo_metadata_plugin ON todo_metadata(plugin_name)",
        [],
    )?;

    conn.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_todo_metadata_external ON todo_metadata(plugin_name, external_id) WHERE external_id IS NOT NULL",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS project_metadata (
            id TEXT PRIMARY KEY,
            project_name TEXT NOT NULL,
            plugin_name TEXT NOT NULL,
            data TEXT NOT NULL DEFAULT '{}',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(project_name, plugin_name)
        )",
        [],
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_project_metadata_project ON project_metadata(project_name)",
        [],
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_project_metadata_plugin ON project_metadata(plugin_name)",
        [],
    )?;

    conn.execute_batch("CREATE TABLE IF NOT EXISTS list_revisions (
        project TEXT NOT NULL, date TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY(project, date));
        INSERT OR IGNORE INTO list_revisions SELECT project, date, 1 FROM todos GROUP BY project, date;
        INSERT OR IGNORE INTO list_revisions SELECT project, original_date, 1 FROM archived_todos GROUP BY project, original_date;
        CREATE TRIGGER IF NOT EXISTS todos_revision_insert AFTER INSERT ON todos BEGIN
          INSERT INTO list_revisions VALUES(NEW.project, NEW.date, 1)
          ON CONFLICT(project,date) DO UPDATE SET revision=revision+1; END;
        CREATE TRIGGER IF NOT EXISTS todos_revision_update AFTER UPDATE ON todos BEGIN
          INSERT INTO list_revisions VALUES(OLD.project, OLD.date, 1)
          ON CONFLICT(project,date) DO UPDATE SET revision=revision+1;
          INSERT INTO list_revisions VALUES(NEW.project, NEW.date, 1)
          ON CONFLICT(project,date) DO UPDATE SET revision=revision+1; END;
        CREATE TRIGGER IF NOT EXISTS todos_revision_delete AFTER DELETE ON todos BEGIN
          INSERT INTO list_revisions VALUES(OLD.project, OLD.date, 1)
          ON CONFLICT(project,date) DO UPDATE SET revision=revision+1; END;")?;

    crate::storage::sync::init(&conn)?;
    crate::kanban::init(&conn)?;
    conn.commit()?;
    Ok(())
}

#[cfg(test)]
fn load_todos_for_date_and_project(date: NaiveDate, project_name: &str) -> Result<Vec<TodoItem>> {
    let conn = get_connection()?;
    load_items_on(&conn, date, project_name)
}

pub(crate) fn load_item_on(conn: &Connection, id: Uuid) -> Result<Option<TodoItem>> {
    use rusqlite::OptionalExtension;
    let row = conn.query_row(
        "SELECT id, content, state, indent_level, parent_id, due_date, description, priority, collapsed, created_at, updated_at, completed_at, deleted_at FROM todos WHERE id=?1 AND deleted_at IS NULL",
        [id.to_string()], TodoRowData::from_row).optional()?;
    Ok(row.map(TodoRowData::into_todo_item))
}

pub(crate) fn load_items_on(
    conn: &Connection,
    date: NaiveDate,
    project_name: &str,
) -> Result<Vec<TodoItem>> {
    let date_str = date.format("%Y-%m-%d").to_string();

    let mut stmt = conn.prepare(
        "SELECT id, content, state, indent_level, parent_id, due_date, description, priority, collapsed, created_at, updated_at, completed_at, deleted_at
         FROM todos
         WHERE date = ?1 AND project = ?2 AND deleted_at IS NULL
         ORDER BY position ASC",
    )?;

    let items = stmt.query_map(params![&date_str, project_name], TodoRowData::from_row)?;

    let mut result = Vec::new();
    for item in items {
        result.push(item?.into_todo_item());
    }

    Ok(result)
}

pub fn list_revision(conn: &Connection, date: NaiveDate, project: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE((SELECT revision FROM list_revisions WHERE project=?1 AND date=?2),0)",
        params![project, date.to_string()],
        |row| row.get(0),
    )?)
}

pub fn load_list_snapshot(date: NaiveDate, project: &str, path: PathBuf) -> Result<TodoList> {
    if let Some(client) = crate::remote::active() {
        return client.load(project, date, false, path);
    }
    let mut conn = get_connection()?;
    let tx = conn.transaction()?;
    let list = TodoList::with_items(date, path, load_items_on(&tx, date, project)?);
    list.revision.set(list_revision(&tx, date, project)?);
    tx.commit()?;
    Ok(list)
}

pub fn save_todo_list_for_project(list: &TodoList, project_name: &str) -> Result<()> {
    if let Some(client) = crate::remote::active() {
        return client.save(&[(list, project_name)]);
    }
    let mut connection = get_connection()?;
    let conn = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let revision = save_list_on(&conn, list, project_name)?;
    conn.commit()?;
    list.revision.set(revision);
    Ok(())
}

pub(crate) fn save_list_on(conn: &Connection, list: &TodoList, project_name: &str) -> Result<i64> {
    anyhow::ensure!(
        list_revision(conn, list.date, project_name)? == list.revision.get(),
        "Conflict: this list changed in another interface. Reload and reapply your changes."
    );
    let date_str = list.date.format("%Y-%m-%d").to_string();

    debug!(
        project = %project_name,
        date = %date_str,
        item_count = list.items.len(),
        ids = ?list.items.iter().map(|i| i.id.to_string()).collect::<Vec<_>>(),
        "save_todo_list_for_project: starting save"
    );

    // Collect IDs of items being saved (for cleanup of removed items later)
    let item_ids: Vec<String> = list.items.iter().map(|i| i.id.to_string()).collect();

    // Use UPSERT to handle both new items and existing items (including soft-deleted ones).
    // This handles the undo case cleanly: when a soft-deleted item is restored via undo,
    // we UPDATE the existing row to clear deleted_at rather than trying to INSERT.
    let mut stmt = conn.prepare(
        "INSERT INTO todos (id, date, content, state, indent_level, parent_id, due_date, description, priority, collapsed, position, created_at, updated_at, completed_at, deleted_at, project)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT(id) DO UPDATE SET
             date = excluded.date,
             content = excluded.content,
             state = excluded.state,
             indent_level = excluded.indent_level,
             parent_id = excluded.parent_id,
             due_date = excluded.due_date,
             description = excluded.description,
             priority = excluded.priority,
             collapsed = excluded.collapsed,
             position = excluded.position,
             updated_at = excluded.updated_at,
             completed_at = excluded.completed_at,
             deleted_at = NULL,
             project = excluded.project"
    )?;

    let mut inserted_count = 0;
    let mut updated_count = 0;

    for (position, item) in list.items.iter().enumerate() {
        let id_str = item.id.to_string();
        let state_str = item.state.to_char().to_string();
        let parent_id_str = item.parent_id.map(|id| id.to_string());
        let due_date_str = item.due_date.map(|d| d.format("%Y-%m-%d").to_string());
        let priority_str = item.priority.and_then(|p| p.to_db_str());
        let collapsed_int: i32 = if item.collapsed { 1 } else { 0 };
        let created_at_str = item.created_at.to_rfc3339();
        let modified_at_str = item.modified_at.to_rfc3339();
        let completed_at_str = item.completed_at.map(|dt| dt.to_rfc3339());
        let deleted_at_str = item.deleted_at.map(|dt| dt.to_rfc3339());

        // Check if this is an update (row exists) or insert (new row)
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM todos WHERE id = ?1)",
                params![&id_str],
                |row| row.get(0),
            )
            .unwrap_or(false);

        if exists {
            trace!(id = %id_str, content = %item.content, "Updating existing todo (possibly restoring from soft-delete)");
            updated_count += 1;
        } else {
            trace!(id = %id_str, content = %item.content, "Inserting new todo");
            inserted_count += 1;
        }

        stmt.execute(params![
            id_str,
            date_str,
            item.content,
            state_str,
            item.indent_level as i64,
            parent_id_str,
            due_date_str,
            item.description,
            priority_str,
            collapsed_int,
            position as i64,
            created_at_str,
            modified_at_str,
            completed_at_str,
            deleted_at_str,
            project_name,
        ])?;
    }

    // Delete items that are no longer in the list (but weren't soft-deleted).
    // These are items that were removed from the in-memory list but not via soft_delete.
    // Build a NOT IN clause for items being saved.
    let deleted_at = Utc::now().to_rfc3339();
    if !item_ids.is_empty() {
        let placeholders: String = item_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!(
            "UPDATE todos SET deleted_at = ?3, updated_at = ?3 WHERE date = ?1 AND project = ?2 AND deleted_at IS NULL AND id NOT IN ({})",
            placeholders
        );

        let mut delete_params: Vec<&dyn rusqlite::ToSql> =
            vec![&date_str, &project_name, &deleted_at];
        for id in &item_ids {
            delete_params.push(id);
        }

        let removed_count = conn.execute(&sql, rusqlite::params_from_iter(delete_params))?;
        if removed_count > 0 {
            debug!(
                removed_count = removed_count,
                "Removed items no longer in list"
            );
        }
    }

    if item_ids.is_empty() {
        conn.execute("UPDATE todos SET deleted_at = ?3, updated_at = ?3 WHERE date=?1 AND project=?2 AND deleted_at IS NULL", params![date_str, project_name, deleted_at])?;
    }
    conn.execute("INSERT INTO list_revisions VALUES(?1,?2,1) ON CONFLICT(project,date) DO UPDATE SET revision=revision+1", params![project_name,date_str])?;
    conn.execute("DELETE FROM todo_metadata WHERE todo_id NOT IN (SELECT id FROM todos WHERE deleted_at IS NULL)", [])?;
    let revision = list_revision(conn, list.date, project_name)?;
    drop(stmt);

    debug!(
        project = %project_name,
        date = %date_str,
        inserted = inserted_count,
        updated = updated_count,
        total = list.items.len(),
        "save_todo_list_for_project: completed successfully"
    );

    Ok(revision)
}

pub fn save_lists_atomically(lists: &[(&TodoList, &str)]) -> Result<()> {
    if let Some(client) = crate::remote::active() {
        return client.save(lists);
    }
    let mut conn = get_connection()?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let revisions = lists
        .iter()
        .map(|(list, project)| save_list_on(&tx, list, project))
        .collect::<Result<Vec<_>>>()?;
    tx.commit()?;
    for ((list, _), revision) in lists.iter().zip(revisions) {
        list.revision.set(revision);
    }
    Ok(())
}

pub fn rollover_snapshot(source: &TodoList, destination: &TodoList, project: &str) -> Result<()> {
    let mut conn = get_connection()?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    anyhow::ensure!(
        list_revision(&tx, source.date, project)? == source.revision.get(),
        "Conflict: rollover source changed. Retry rollover."
    );
    let revision = save_list_on(&tx, destination, project)?;
    archive_on(&tx, source.date, project)?;
    tx.commit()?;
    destination.revision.set(revision);
    Ok(())
}

pub fn export_current_list(date: NaiveDate, project: &str, path: &std::path::Path) -> Result<()> {
    if crate::remote::active().is_some() {
        return Ok(());
    }
    let mut conn = get_connection()?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let list = TodoList::with_items(date, path.to_path_buf(), load_items_on(&tx, date, project)?);
    let content = super::markdown::serialize_todo_list_clean(&list);
    let mut temp =
        tempfile::NamedTempFile::new_in(path.parent().context("Missing export directory")?)?;
    use std::io::Write;
    temp.write_all(content.as_bytes())?;
    temp.persist(path)
        .map_err(|e| anyhow::anyhow!("Failed to export markdown: {e}"))?;
    tx.commit()?;
    Ok(())
}

pub fn has_todos_for_date_and_project(date: NaiveDate, project_name: &str) -> Result<bool> {
    if let Some(client) = crate::remote::active() {
        return client.call(crate::remote::protocol::Request::Exists {
            project: project_name.into(),
            date,
        });
    }
    let conn = get_connection()?;
    let date_str = date.format("%Y-%m-%d").to_string();

    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM list_revisions WHERE date = ?1 AND project = ?2",
        params![&date_str, project_name],
        |row| row.get(0),
    )?;

    Ok(count > 0)
}

pub fn active_todo_dates_before(date: NaiveDate, project_name: &str) -> Result<Vec<NaiveDate>> {
    let conn = get_connection()?;
    let date_str = date.format("%Y-%m-%d").to_string();
    let mut stmt = conn.prepare(
        "SELECT DISTINCT date FROM todos
         WHERE date < ?1 AND project = ?2 AND deleted_at IS NULL",
    )?;
    let rows = stmt.query_map(params![date_str, project_name], |row| {
        row.get::<_, String>(0)
    })?;

    let mut dates = Vec::new();
    for row in rows {
        let value = row?;
        dates.push(
            NaiveDate::parse_from_str(&value, "%Y-%m-%d")
                .with_context(|| format!("Invalid todo date in database: {value}"))?,
        );
    }

    Ok(dates)
}

pub fn archive_todos_for_date_and_project(date: NaiveDate, project_name: &str) -> Result<usize> {
    let mut conn = get_connection()?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let count = archive_on(&tx, date, project_name)?;
    tx.commit()?;
    Ok(count)
}

fn archive_on(conn: &Connection, date: NaiveDate, project_name: &str) -> Result<usize> {
    let date_str = date.format("%Y-%m-%d").to_string();
    let now = chrono::Utc::now().to_rfc3339();

    let count = conn.execute(
        "INSERT OR REPLACE INTO archived_todos (id, original_date, archived_at, content, state, indent_level, parent_id, due_date, description, priority, collapsed, position, created_at, updated_at, completed_at, deleted_at, project)
         SELECT id, date, ?1, content, state, indent_level, parent_id, due_date, description, priority, collapsed, position, created_at, updated_at, completed_at, deleted_at, project
         FROM todos WHERE date = ?2 AND project = ?3",
        params![now, date_str, project_name],
    )?;

    conn.execute(
        "DELETE FROM todos WHERE date = ?1 AND project = ?2",
        params![&date_str, project_name],
    )?;

    // Clean up orphaned metadata for deleted todos
    conn.execute("DELETE FROM todo_metadata WHERE todo_id NOT IN (SELECT id FROM todos WHERE deleted_at IS NULL)", [])?;

    Ok(count)
}

pub fn load_history_snapshot(date: NaiveDate, project: &str, path: PathBuf) -> Result<TodoList> {
    if let Some(client) = crate::remote::active() {
        return client.load(project, date, true, path);
    }
    let mut conn = get_connection()?;
    let tx = conn.transaction()?;
    let archived = load_archived_on(&tx, date, project)?;
    let items = if archived.is_empty() {
        load_items_on(&tx, date, project)?
    } else {
        archived
    };
    let list = TodoList::with_items(date, path, items);
    list.revision.set(list_revision(&tx, date, project)?);
    tx.commit()?;
    Ok(list)
}

pub fn load_archived_todos_for_date_and_project(
    date: NaiveDate,
    project_name: &str,
) -> Result<Vec<TodoItem>> {
    if let Some(client) = crate::remote::active() {
        return Ok(client.load(project_name, date, true, PathBuf::new())?.items);
    }
    let conn = get_connection()?;
    load_archived_on(&conn, date, project_name)
}

pub(crate) fn load_archived_on(
    conn: &Connection,
    date: NaiveDate,
    project_name: &str,
) -> Result<Vec<TodoItem>> {
    let date_str = date.format("%Y-%m-%d").to_string();

    let mut stmt = conn.prepare(
        "SELECT id, content, state, indent_level, parent_id, due_date, description, priority, collapsed, created_at, updated_at, completed_at, deleted_at
         FROM archived_todos
         WHERE original_date = ?1 AND project = ?2 AND deleted_at IS NULL
         ORDER BY position ASC",
    )?;

    let items = stmt.query_map(params![&date_str, project_name], TodoRowData::from_row)?;

    let mut result = Vec::new();
    for item in items {
        result.push(item?.into_todo_item());
    }

    Ok(result)
}

// ============================================================================
// Project database functions
// ============================================================================

use crate::project::Project;

/// Load all projects from the database
pub fn load_projects() -> Result<Vec<Project>> {
    if let Some(client) = crate::remote::active() {
        return client.call(crate::remote::protocol::Request::Projects);
    }
    init_database()?;
    let conn = get_connection()?;

    let mut stmt = conn.prepare(
        "SELECT id, name, created_at FROM projects ORDER BY
         CASE WHEN name = 'default' THEN 0 ELSE 1 END, name ASC",
    )?;

    let projects = stmt.query_map([], |row| {
        let id_str: String = row.get(0)?;
        let name: String = row.get(1)?;
        let created_at_str: String = row.get(2)?;

        Ok((id_str, name, created_at_str))
    })?;

    let mut result = Vec::new();
    for project in projects {
        let (id_str, name, created_at_str) = project?;
        let id = Uuid::parse_str(&id_str).unwrap_or_else(|_| Uuid::new_v4());
        let created_at = DateTime::parse_from_rfc3339(&created_at_str)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());

        result.push(Project {
            id,
            name,
            created_at,
        });
    }

    Ok(result)
}

/// Get a project by name
pub fn get_project_by_name(name: &str) -> Result<Option<Project>> {
    if let Some(client) = crate::remote::active() {
        let projects: Vec<Project> = client.call(crate::remote::protocol::Request::Projects)?;
        return Ok(projects.into_iter().find(|p| p.name == name));
    }
    init_database()?;
    let conn = get_connection()?;

    let mut stmt = conn.prepare("SELECT id, name, created_at FROM projects WHERE name = ?1")?;

    let result = stmt.query_row([name], |row| {
        let id_str: String = row.get(0)?;
        let name: String = row.get(1)?;
        let created_at_str: String = row.get(2)?;
        Ok((id_str, name, created_at_str))
    });

    match result {
        Ok((id_str, name, created_at_str)) => {
            let id = Uuid::parse_str(&id_str).unwrap_or_else(|_| Uuid::new_v4());
            let created_at = DateTime::parse_from_rfc3339(&created_at_str)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            Ok(Some(Project {
                id,
                name,
                created_at,
            }))
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Create a new project in the database
pub fn create_project(project: &Project) -> Result<()> {
    if let Some(client) = crate::remote::active() {
        return client.call(crate::remote::protocol::Request::CreateProject {
            project: project.clone(),
        });
    }
    init_database()?;
    let conn = get_connection()?;

    conn.execute(
        "INSERT INTO projects (id, name, created_at) VALUES (?1, ?2, ?3)",
        params![
            project.id.to_string(),
            project.name,
            project.created_at.to_rfc3339()
        ],
    )?;

    Ok(())
}

/// Rename a project in the database
pub fn rename_project(old_name: &str, new_name: &str) -> Result<()> {
    if let Some(client) = crate::remote::active() {
        return client.call(crate::remote::protocol::Request::RenameProject {
            old: old_name.into(),
            new: new_name.into(),
        });
    }
    init_database()?;
    let mut connection = get_connection()?;
    let conn = connection.transaction()?;
    anyhow::ensure!(
        conn.execute(
            "UPDATE projects SET name = ?1 WHERE name = ?2",
            params![new_name, old_name]
        )? == 1,
        "Project '{old_name}' not found"
    );
    conn.execute(
        "UPDATE todos SET project = ?1 WHERE project = ?2",
        params![new_name, old_name],
    )?;
    conn.execute(
        "UPDATE archived_todos SET project = ?1 WHERE project = ?2",
        params![new_name, old_name],
    )?;
    conn.execute(
        "UPDATE project_metadata SET project_name = ?1 WHERE project_name = ?2",
        params![new_name, old_name],
    )?;
    conn.execute("INSERT INTO list_revisions SELECT ?1, date, revision FROM list_revisions WHERE project = ?2
        ON CONFLICT(project,date) DO UPDATE SET revision = MAX(revision, excluded.revision) + 1", params![new_name, old_name])?;
    conn.execute("DELETE FROM list_revisions WHERE project = ?1", [old_name])?;
    conn.commit()?;
    Ok(())
}

pub fn delete_project(name: &str) -> Result<()> {
    if let Some(client) = crate::remote::active() {
        return client.call(crate::remote::protocol::Request::DeleteProject { name: name.into() });
    }
    init_database()?;
    let mut connection = get_connection()?;
    let conn = connection.transaction()?;
    conn.execute("DELETE FROM todo_metadata WHERE todo_id IN (SELECT id FROM todos WHERE project = ?1 UNION SELECT id FROM archived_todos WHERE project = ?1)", [name])?;
    conn.execute("DELETE FROM todos WHERE project = ?1", [name])?;
    conn.execute("DELETE FROM archived_todos WHERE project = ?1", [name])?;
    conn.execute(
        "DELETE FROM project_metadata WHERE project_name = ?1",
        [name],
    )?;
    conn.execute("DELETE FROM list_revisions WHERE project = ?1", [name])?;
    conn.execute("DELETE FROM projects WHERE name = ?1", [name])?;
    conn.commit()?;
    Ok(())
}

/// Ensure the default project exists in the database
pub fn ensure_default_project_exists() -> Result<Project> {
    if let Some(project) = get_project_by_name(DEFAULT_PROJECT_NAME)? {
        return Ok(project);
    }

    let project = Project::default_project();
    create_project(&project)?;
    Ok(project)
}

/// Discover projects that exist in the todos table but not in the projects table
/// This handles cases where todos were created with a project name but the project
/// wasn't properly registered
pub fn sync_projects_from_todos() -> Result<usize> {
    init_database()?;
    let conn = get_connection()?;

    // Find all distinct project names in todos that don't have a corresponding projects entry
    let mut stmt = conn.prepare(
        "SELECT DISTINCT t.project FROM todos t
         WHERE t.project IS NOT NULL
         AND t.project != ''
         AND NOT EXISTS (SELECT 1 FROM projects p WHERE p.name = t.project)",
    )?;

    let orphaned_projects: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .filter_map(|r| r.ok())
        .collect();

    // Also check archived_todos
    let mut stmt = conn.prepare(
        "SELECT DISTINCT a.project FROM archived_todos a
         WHERE a.project IS NOT NULL
         AND a.project != ''
         AND NOT EXISTS (SELECT 1 FROM projects p WHERE p.name = a.project)",
    )?;

    let orphaned_archived: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .filter_map(|r| r.ok())
        .collect();

    // Combine and deduplicate
    let mut all_orphaned: Vec<String> = orphaned_projects;
    for name in orphaned_archived {
        if !all_orphaned.contains(&name) {
            all_orphaned.push(name);
        }
    }

    // Create project entries for each orphaned project
    let mut created_count = 0;
    for name in all_orphaned {
        let project = Project::new(&name);
        if create_project(&project).is_ok() {
            tracing::info!("Auto-registered orphaned project: {}", name);
            created_count += 1;
        }
    }

    Ok(created_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::todo::{TodoItem, TodoList, TodoState};
    use serial_test::serial;
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn setup_test_db() -> (TempDir, Connection) {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let conn = Connection::open(&db_path).unwrap();

        conn.execute(
            "CREATE TABLE todos (
                id TEXT PRIMARY KEY,
                date TEXT NOT NULL,
                content TEXT NOT NULL,
                state TEXT NOT NULL,
                indent_level INTEGER NOT NULL,
                parent_id TEXT,
                due_date TEXT,
                description TEXT,
                position INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                completed_at TEXT,
                deleted_at TEXT
            )",
            [],
        )
        .unwrap();

        conn.execute("CREATE INDEX idx_todos_date ON todos(date)", [])
            .unwrap();

        conn.execute("CREATE INDEX idx_todos_parent_id ON todos(parent_id)", [])
            .unwrap();

        (temp_dir, conn)
    }

    fn create_test_list(date: NaiveDate) -> TodoList {
        TodoList::new(date, PathBuf::from("/tmp/test.md"))
    }

    fn save_to_test_db(conn: &Connection, list: &TodoList) {
        let date_str = list.date.format("%Y-%m-%d").to_string();

        conn.execute("DELETE FROM todos WHERE date = ?1", [&date_str])
            .unwrap();

        let mut stmt = conn.prepare(
            "INSERT INTO todos (id, date, content, state, indent_level, parent_id, due_date, description, position, created_at, updated_at, completed_at, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"
        ).unwrap();

        for (position, item) in list.items.iter().enumerate() {
            let id_str = item.id.to_string();
            let state_str = item.state.to_char().to_string();
            let parent_id_str = item.parent_id.map(|id| id.to_string());
            let due_date_str = item.due_date.map(|d| d.format("%Y-%m-%d").to_string());
            let created_at_str = item.created_at.to_rfc3339();
            let modified_at_str = item.modified_at.to_rfc3339();
            let completed_at_str = item.completed_at.map(|dt| dt.to_rfc3339());
            let deleted_at_str = item.deleted_at.map(|dt| dt.to_rfc3339());

            stmt.execute(params![
                id_str,
                date_str,
                item.content,
                state_str,
                item.indent_level as i64,
                parent_id_str,
                due_date_str,
                item.description,
                position as i64,
                created_at_str,
                modified_at_str,
                completed_at_str,
                deleted_at_str,
            ])
            .unwrap();
        }
    }

    fn load_from_test_db(conn: &Connection, date: NaiveDate) -> Vec<TodoItem> {
        let date_str = date.format("%Y-%m-%d").to_string();

        let mut stmt = conn
            .prepare(
                "SELECT id, content, state, indent_level, parent_id, due_date, description 
             FROM todos 
             WHERE date = ?1 
             ORDER BY position ASC",
            )
            .unwrap();

        let items = stmt
            .query_map([&date_str], |row| {
                let id_str: String = row.get(0)?;
                let content: String = row.get(1)?;
                let state_str: String = row.get(2)?;
                let indent_level: i64 = row.get(3)?;
                let indent_level = indent_level as usize;
                let parent_id_str: Option<String> = row.get(4)?;
                let due_date_str: Option<String> = row.get(5)?;
                let description: Option<String> = row.get(6)?;

                Ok((
                    id_str,
                    content,
                    state_str,
                    indent_level,
                    parent_id_str,
                    due_date_str,
                    description,
                ))
            })
            .unwrap();

        let mut result = Vec::new();
        for item in items {
            let (
                id_str,
                content,
                state_str,
                indent_level,
                parent_id_str,
                due_date_str,
                description,
            ) = item.unwrap();

            let id = Uuid::parse_str(&id_str).unwrap();
            let state = TodoState::from_char(state_str.chars().next().unwrap()).unwrap();
            let parent_id = parent_id_str.and_then(|s| Uuid::parse_str(&s).ok());
            let due_date =
                due_date_str.and_then(|s| NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok());

            let mut todo = TodoItem::new(content, indent_level);
            todo.id = id;
            todo.state = state;
            todo.parent_id = parent_id;
            todo.due_date = due_date;
            todo.description = description;

            result.push(todo);
        }

        result
    }

    #[test]
    fn test_database_schema() {
        let (_temp_dir, conn) = setup_test_db();

        let tables: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table'")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();

        assert!(tables.contains(&"todos".to_string()));
    }

    #[test]
    fn test_save_and_load_preserves_order() {
        let (_temp_dir, conn) = setup_test_db();
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();

        let mut list = create_test_list(date);
        list.add_item("First".to_string());
        list.add_item("Second".to_string());
        list.add_item("Third".to_string());

        // Store original IDs
        let original_ids: Vec<Uuid> = list.items.iter().map(|i| i.id).collect();

        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].content, "First");
        assert_eq!(loaded[1].content, "Second");
        assert_eq!(loaded[2].content, "Third");

        // Verify IDs are preserved
        assert_eq!(loaded[0].id, original_ids[0]);
        assert_eq!(loaded[1].id, original_ids[1]);
        assert_eq!(loaded[2].id, original_ids[2]);
    }

    #[test]
    fn test_move_item_up_updates_positions() {
        let (_temp_dir, conn) = setup_test_db();
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();

        let mut list = create_test_list(date);
        list.add_item("First".to_string());
        list.add_item("Second".to_string());
        list.add_item("Third".to_string());

        let second_id = list.items[1].id;
        let first_id = list.items[0].id;

        // Move "Second" up (swap with "First")
        list.move_item_with_children_up(1).unwrap();

        // Verify in-memory order changed
        assert_eq!(list.items[0].content, "Second");
        assert_eq!(list.items[1].content, "First");
        assert_eq!(list.items[0].id, second_id);
        assert_eq!(list.items[1].id, first_id);

        // Save and reload
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        // Verify database order matches
        assert_eq!(loaded[0].content, "Second");
        assert_eq!(loaded[1].content, "First");
        assert_eq!(loaded[2].content, "Third");
        assert_eq!(loaded[0].id, second_id);
        assert_eq!(loaded[1].id, first_id);
    }

    #[test]
    fn test_move_item_down_updates_positions() {
        let (_temp_dir, conn) = setup_test_db();
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();

        let mut list = create_test_list(date);
        list.add_item("First".to_string());
        list.add_item("Second".to_string());
        list.add_item("Third".to_string());

        let first_id = list.items[0].id;
        let second_id = list.items[1].id;

        // Move "First" down (swap with "Second")
        list.move_item_with_children_down(0).unwrap();

        // Verify in-memory order changed
        assert_eq!(list.items[0].content, "Second");
        assert_eq!(list.items[1].content, "First");

        // Save and reload
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        // Verify database order matches
        assert_eq!(loaded[0].content, "Second");
        assert_eq!(loaded[1].content, "First");
        assert_eq!(loaded[2].content, "Third");
        assert_eq!(loaded[0].id, second_id);
        assert_eq!(loaded[1].id, first_id);
    }

    #[test]
    fn test_indent_updates_parent_id_in_database() {
        let (_temp_dir, conn) = setup_test_db();
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();

        let mut list = create_test_list(date);
        list.add_item("Parent".to_string());
        list.add_item("Child".to_string());

        let parent_id = list.items[0].id;
        let child_id = list.items[1].id;

        // Initially no parent relationship
        assert!(list.items[1].parent_id.is_none());

        // Indent second item to make it a child of first
        list.indent_item(1).unwrap();

        // Verify parent_id was set
        assert_eq!(list.items[1].indent_level, 1);
        assert_eq!(list.items[1].parent_id, Some(parent_id));

        // Save and reload
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        // Verify database has correct parent_id
        assert_eq!(loaded[1].id, child_id);
        assert_eq!(loaded[1].indent_level, 1);
        assert_eq!(loaded[1].parent_id, Some(parent_id));
    }

    #[test]
    fn test_outdent_updates_parent_id_in_database() {
        let (_temp_dir, conn) = setup_test_db();
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();

        let mut list = create_test_list(date);
        list.add_item("Parent".to_string());
        list.add_item_with_indent("Child".to_string(), 1);
        list.recalculate_parent_ids();

        let parent_id = list.items[0].id;

        // Initially has parent relationship
        assert_eq!(list.items[1].parent_id, Some(parent_id));

        // Outdent second item to remove parent relationship
        list.outdent_item(1).unwrap();

        // Verify parent_id was cleared
        assert_eq!(list.items[1].indent_level, 0);
        assert!(list.items[1].parent_id.is_none());

        // Save and reload
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        // Verify database has no parent_id
        assert_eq!(loaded[1].indent_level, 0);
        assert!(loaded[1].parent_id.is_none());
    }

    #[test]
    fn test_move_child_between_parents() {
        let (_temp_dir, conn) = setup_test_db();
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();

        let mut list = create_test_list(date);
        // Create: Parent1 > Child, Parent2
        list.add_item("Parent1".to_string());
        list.add_item_with_indent("Child".to_string(), 1);
        list.add_item("Parent2".to_string());
        list.recalculate_parent_ids();

        let parent1_id = list.items[0].id;
        let child_id = list.items[1].id;
        let parent2_id = list.items[2].id;

        // Child starts under Parent1
        assert_eq!(list.items[1].parent_id, Some(parent1_id));

        // Move Parent2 up (will be between Parent1 and Child)
        // This doesn't change child's parent since indent levels determine parentage

        // Instead, let's move Child down past Parent2, then it should become child of Parent2
        // First outdent child to make it sibling
        list.outdent_item(1).unwrap();
        assert!(list.items[1].parent_id.is_none());

        // Now move child down past Parent2
        list.move_item_with_children_down(1).unwrap();

        // Order is now: Parent1, Parent2, Child (all at level 0)
        assert_eq!(list.items[0].content, "Parent1");
        assert_eq!(list.items[1].content, "Parent2");
        assert_eq!(list.items[2].content, "Child");

        // Indent child under Parent2
        list.indent_item(2).unwrap();

        // Verify parent_id changed to Parent2
        assert_eq!(list.items[2].parent_id, Some(parent2_id));
        assert_eq!(list.items[2].id, child_id);

        // Save and reload
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        // Verify database reflects new parent relationship
        assert_eq!(loaded[2].content, "Child");
        assert_eq!(loaded[2].parent_id, Some(parent2_id));
    }

    #[test]
    fn test_move_item_with_children_preserves_hierarchy() {
        let (_temp_dir, conn) = setup_test_db();
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();

        let mut list = create_test_list(date);
        // Create: Item1, Parent > Child > Grandchild
        list.add_item("Item1".to_string());
        list.add_item("Parent".to_string());
        list.add_item_with_indent("Child".to_string(), 1);
        list.add_item_with_indent("Grandchild".to_string(), 2);
        list.recalculate_parent_ids();

        let item1_id = list.items[0].id;
        let parent_id = list.items[1].id;
        let child_id = list.items[2].id;
        let grandchild_id = list.items[3].id;

        // Verify initial hierarchy
        assert!(list.items[1].parent_id.is_none()); // Parent has no parent
        assert_eq!(list.items[2].parent_id, Some(parent_id)); // Child -> Parent
        assert_eq!(list.items[3].parent_id, Some(child_id)); // Grandchild -> Child

        // Move Parent (with children) up past Item1
        list.move_item_with_children_up(1).unwrap();

        // Order is now: Parent, Child, Grandchild, Item1
        assert_eq!(list.items[0].content, "Parent");
        assert_eq!(list.items[1].content, "Child");
        assert_eq!(list.items[2].content, "Grandchild");
        assert_eq!(list.items[3].content, "Item1");

        // IDs should be preserved
        assert_eq!(list.items[0].id, parent_id);
        assert_eq!(list.items[1].id, child_id);
        assert_eq!(list.items[2].id, grandchild_id);
        assert_eq!(list.items[3].id, item1_id);

        // Parent relationships should be recalculated and preserved
        assert!(list.items[0].parent_id.is_none()); // Parent still has no parent
        assert_eq!(list.items[1].parent_id, Some(parent_id)); // Child -> Parent
        assert_eq!(list.items[2].parent_id, Some(child_id)); // Grandchild -> Child

        // Save and reload
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        // Verify database preserves order and hierarchy
        assert_eq!(loaded[0].content, "Parent");
        assert_eq!(loaded[1].content, "Child");
        assert_eq!(loaded[2].content, "Grandchild");
        assert_eq!(loaded[3].content, "Item1");

        assert!(loaded[0].parent_id.is_none());
        assert_eq!(loaded[1].parent_id, Some(parent_id));
        assert_eq!(loaded[2].parent_id, Some(child_id));
    }

    #[test]
    fn test_indent_item_with_children_updates_all_parent_ids() {
        let (_temp_dir, conn) = setup_test_db();
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();

        let mut list = create_test_list(date);
        // Create: Grandparent, Parent > Child
        list.add_item("Grandparent".to_string());
        list.add_item("Parent".to_string());
        list.add_item_with_indent("Child".to_string(), 1);
        list.recalculate_parent_ids();

        let grandparent_id = list.items[0].id;
        let parent_id = list.items[1].id;
        let child_id = list.items[2].id;

        // Parent is at level 0, Child is at level 1 under Parent
        assert!(list.items[1].parent_id.is_none());
        assert_eq!(list.items[2].parent_id, Some(parent_id));

        // Indent Parent (and its children) under Grandparent
        list.indent_item_with_children(1).unwrap();

        // Now Parent is at level 1 under Grandparent, Child is at level 2 under Parent
        assert_eq!(list.items[1].indent_level, 1);
        assert_eq!(list.items[2].indent_level, 2);
        assert_eq!(list.items[1].parent_id, Some(grandparent_id));
        assert_eq!(list.items[2].parent_id, Some(parent_id));

        // Save and reload
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        // Verify database reflects new hierarchy
        assert_eq!(loaded[0].id, grandparent_id);
        assert_eq!(loaded[1].id, parent_id);
        assert_eq!(loaded[2].id, child_id);

        assert!(loaded[0].parent_id.is_none());
        assert_eq!(loaded[1].parent_id, Some(grandparent_id));
        assert_eq!(loaded[2].parent_id, Some(parent_id));
    }

    #[test]
    fn test_remove_item_updates_positions() {
        let (_temp_dir, conn) = setup_test_db();
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();

        let mut list = create_test_list(date);
        list.add_item("First".to_string());
        list.add_item("Second".to_string());
        list.add_item("Third".to_string());

        let third_id = list.items[2].id;

        list.remove_item(1).unwrap();

        // Order is now: First, Third
        assert_eq!(list.items.len(), 2);
        assert_eq!(list.items[0].content, "First");
        assert_eq!(list.items[1].content, "Third");

        // Save and reload
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        // Verify database has correct items and positions
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].content, "First");
        assert_eq!(loaded[1].content, "Third");
        assert_eq!(loaded[1].id, third_id);
    }

    #[test]
    fn test_insert_item_updates_positions() {
        let (_temp_dir, conn) = setup_test_db();
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();

        let mut list = create_test_list(date);
        list.add_item("First".to_string());
        list.add_item("Third".to_string());

        let first_id = list.items[0].id;
        let third_id = list.items[1].id;

        // Insert "Second" at position 1
        list.insert_item(1, "Second".to_string(), 0).unwrap();

        // Order is now: First, Second, Third
        assert_eq!(list.items.len(), 3);
        assert_eq!(list.items[0].content, "First");
        assert_eq!(list.items[1].content, "Second");
        assert_eq!(list.items[2].content, "Third");

        let second_id = list.items[1].id;

        // Save and reload
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        // Verify database has correct items and positions
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].content, "First");
        assert_eq!(loaded[1].content, "Second");
        assert_eq!(loaded[2].content, "Third");
        assert_eq!(loaded[0].id, first_id);
        assert_eq!(loaded[1].id, second_id);
        assert_eq!(loaded[2].id, third_id);
    }

    #[test]
    fn test_multiple_operations_preserve_ids() {
        let (_temp_dir, conn) = setup_test_db();
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();

        let mut list = create_test_list(date);
        list.add_item("A".to_string());
        list.add_item("B".to_string());
        list.add_item("C".to_string());

        let a_id = list.items[0].id;
        let b_id = list.items[1].id;
        let c_id = list.items[2].id;

        // Perform multiple operations
        list.move_item_with_children_down(0).unwrap(); // B, A, C
        list.indent_item(1).unwrap(); // B > A, C
        list.move_item_with_children_down(0).unwrap(); // C, B > A

        // Save and reload
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        // Verify all IDs are preserved
        let loaded_ids: Vec<Uuid> = loaded.iter().map(|i| i.id).collect();
        assert!(loaded_ids.contains(&a_id));
        assert!(loaded_ids.contains(&b_id));
        assert!(loaded_ids.contains(&c_id));

        // Verify order: C, B, A
        assert_eq!(loaded[0].content, "C");
        assert_eq!(loaded[1].content, "B");
        assert_eq!(loaded[2].content, "A");

        // Verify A is child of B
        assert_eq!(loaded[2].parent_id, Some(b_id));
    }

    #[test]
    fn test_state_changes_persisted() {
        let (_temp_dir, conn) = setup_test_db();
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();

        let mut list = create_test_list(date);
        list.add_item("Task".to_string());

        let task_id = list.items[0].id;

        // Toggle state
        list.items[0].toggle_state();
        assert_eq!(list.items[0].state, TodoState::Checked);

        // Save and reload
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        // Verify state is persisted
        assert_eq!(loaded[0].id, task_id);
        assert_eq!(loaded[0].state, TodoState::Checked);

        // Change to different state
        list.items[0].cycle_state(); // Goes to InProgress
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        assert_eq!(loaded[0].state, TodoState::InProgress);

        // Ready round-trips as its own state rather than falling back to pending
        list.items[0].state = TodoState::Ready;
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);
        assert_eq!(loaded[0].state, TodoState::Ready);
    }

    #[test]
    fn test_due_date_and_description_persisted() {
        let (_temp_dir, conn) = setup_test_db();
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();
        let due = NaiveDate::from_ymd_opt(2026, 1, 15).unwrap();

        let mut list = create_test_list(date);
        let mut item = TodoItem::new("Task with details".to_string(), 0);
        item.due_date = Some(due);
        item.description = Some("This is a description".to_string());
        let item_id = item.id;
        list.items.push(item);

        // Save and reload
        save_to_test_db(&conn, &list);
        let loaded = load_from_test_db(&conn, date);

        // Verify due_date and description are persisted
        assert_eq!(loaded[0].id, item_id);
        assert_eq!(loaded[0].due_date, Some(due));
        assert_eq!(
            loaded[0].description,
            Some("This is a description".to_string())
        );
    }

    #[test]
    #[serial]
    fn test_cleanup_orphaned_metadata() {
        // Set up test environment with full database schema
        let temp_dir = TempDir::new().unwrap();
        let to_tui_dir = temp_dir.path().join(".to-tui");
        std::fs::create_dir_all(&to_tui_dir).unwrap();
        unsafe {
            std::env::set_var("HOME", temp_dir.path());
        }
        init_database().unwrap();

        // Create a todo
        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();
        let mut list = create_test_list(date);
        list.add_item("Test".to_string());
        let todo_id = list.items[0].id;

        save_todo_list_for_project(&list, DEFAULT_PROJECT_NAME).unwrap();

        // Add metadata for this todo
        crate::storage::metadata::set_external_id(&todo_id, "test-plugin", "ext-123").unwrap();

        // Verify metadata exists
        let found =
            crate::storage::metadata::get_todo_id_by_external_id("test-plugin", "ext-123").unwrap();
        assert_eq!(found, Some(todo_id));

        // Archive and metadata cleanup commit together.
        archive_todos_for_date_and_project(date, DEFAULT_PROJECT_NAME).unwrap();

        // Metadata should be cleaned up
        let found =
            crate::storage::metadata::get_todo_id_by_external_id("test-plugin", "ext-123").unwrap();
        assert_eq!(found, None, "Orphaned metadata should be deleted");
    }

    /// Regression test for undo crash after deleting non-last item.
    ///
    /// Bug: Deleting an item soft-deletes it in DB. On undo, the restored
    /// list tried to INSERT the item back, but the soft-deleted row still existed
    /// with the same ID, causing "UNIQUE constraint failed: todos.id".
    ///
    /// Fix: Use UPSERT instead of DELETE+INSERT. On undo, the soft-deleted row
    /// is UPDATED (clearing deleted_at) rather than causing a conflict.
    #[test]
    #[serial]
    fn test_undo_after_soft_delete_uses_update_not_insert() {
        // Set up test environment with full database schema
        let temp_dir = TempDir::new().unwrap();
        let to_tui_dir = temp_dir.path().join(".to-tui");
        std::fs::create_dir_all(&to_tui_dir).unwrap();
        unsafe {
            std::env::set_var("HOME", temp_dir.path());
        }
        init_database().unwrap();

        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();
        let mut list = create_test_list(date);

        // Create 3 items: A, B, C
        list.add_item("A".to_string());
        list.add_item("B".to_string());
        list.add_item("C".to_string());

        let a_id = list.items[0].id;
        let b_id = list.items[1].id;
        let c_id = list.items[2].id;

        // Initial save
        save_todo_list_for_project(&list, DEFAULT_PROJECT_NAME).unwrap();

        // Save state for "undo" (clone the list before deletion)
        let undo_state = list.clone();

        // Soft delete B (the middle item)
        list.items.retain(|item| item.id != b_id);
        save_todo_list_for_project(&list, DEFAULT_PROJECT_NAME).unwrap();

        // Verify B is soft-deleted in DB
        let conn = get_connection().unwrap();
        let b_deleted: bool = conn
            .query_row(
                "SELECT deleted_at IS NOT NULL FROM todos WHERE id = ?1",
                params![b_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(b_deleted, "B should be soft-deleted");

        // Remove B from in-memory list
        list.items.retain(|item| item.id != b_id);
        assert_eq!(list.items.len(), 2);

        // Save the modified list (A, C)
        save_todo_list_for_project(&list, DEFAULT_PROJECT_NAME).unwrap();

        // Simulate undo: restore the previous state (A, B, C)
        undo_state.revision.set(list.revision.get());
        list = undo_state;
        assert_eq!(list.items.len(), 3);

        // This should NOT crash - it should UPDATE B (clearing deleted_at)
        let result = save_todo_list_for_project(&list, DEFAULT_PROJECT_NAME);
        assert!(
            result.is_ok(),
            "Undo save should not fail: {:?}",
            result.err()
        );

        // Verify B is restored (deleted_at is NULL)
        let b_restored: bool = conn
            .query_row(
                "SELECT deleted_at IS NULL FROM todos WHERE id = ?1",
                params![b_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(b_restored, "B should be restored (deleted_at = NULL)");

        // Verify all 3 items are back and active
        let loaded = load_todos_for_date_and_project(date, DEFAULT_PROJECT_NAME).unwrap();
        assert_eq!(loaded.len(), 3, "Should have 3 items after undo");
        assert_eq!(loaded[0].id, a_id);
        assert_eq!(loaded[1].id, b_id);
        assert_eq!(loaded[2].id, c_id);
    }

    /// Test that soft-deleted items not being restored stay soft-deleted (audit trail)
    #[test]
    #[serial]
    fn test_soft_deleted_items_preserved_when_not_restored() {
        let temp_dir = TempDir::new().unwrap();
        let to_tui_dir = temp_dir.path().join(".to-tui");
        std::fs::create_dir_all(&to_tui_dir).unwrap();
        unsafe {
            std::env::set_var("HOME", temp_dir.path());
        }
        init_database().unwrap();

        let date = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();
        let mut list = create_test_list(date);

        // Create 2 items: A, B
        list.add_item("A".to_string());
        list.add_item("B".to_string());

        let b_id = list.items[1].id;

        // Initial save
        save_todo_list_for_project(&list, DEFAULT_PROJECT_NAME).unwrap();

        // Soft delete B
        list.items.retain(|item| item.id != b_id);
        save_todo_list_for_project(&list, DEFAULT_PROJECT_NAME).unwrap();

        // Remove B from in-memory list
        list.items.retain(|item| item.id != b_id);

        // Save without restoring B (just saving A)
        save_todo_list_for_project(&list, DEFAULT_PROJECT_NAME).unwrap();

        // Verify B is still in DB (soft-deleted) - check raw table
        let conn = get_connection().unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM todos WHERE id = ?1 AND deleted_at IS NOT NULL",
                params![b_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(
            count, 1,
            "Soft-deleted item B should still be in DB for audit trail"
        );
    }
}
