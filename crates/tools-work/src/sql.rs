//! Isolated temporary SQLite analysis engine with defense-in-depth read-only enforcement,
//! `EXPLAIN` verification, query timeout/output bounds, and bounded M9 SQL auto-repair (`M11 §6`).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::{Connection, types::ValueRef};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio_util::sync::CancellationToken;

use crate::error::WorkToolError;
use crate::spreadsheet::{InferredColumnType, TabularDataset};

/// Default maximum rows returned from a single analytical SQL query.
pub const DEFAULT_MAX_SQL_ROWS: usize = 500;
/// Default maximum UTF-8 bytes serialized across query results (256 KiB).
pub const DEFAULT_MAX_SQL_OUTPUT_BYTES: usize = 256 * 1024;
/// Default query timeout in milliseconds.
pub const DEFAULT_SQL_TIMEOUT_MS: u64 = 5_000;
/// Maximum automatic SQL repair iterations (M11 §6.4).
pub const MAX_SQL_REPAIR_ATTEMPTS: usize = 3;

/// Execution bounds for safe read-only SQL queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlExecutionLimits {
    pub max_rows: usize,
    pub max_output_bytes: usize,
    pub timeout_ms: u64,
}

impl Default for SqlExecutionLimits {
    fn default() -> Self {
        Self {
            max_rows: DEFAULT_MAX_SQL_ROWS,
            max_output_bytes: DEFAULT_MAX_SQL_OUTPUT_BYTES,
            timeout_ms: DEFAULT_SQL_TIMEOUT_MS,
        }
    }
}

/// Structured result returned from an isolated read-only SQL query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SqlQueryResult {
    pub query: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub total_rows_returned: usize,
    pub truncated: bool,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// One recorded attempt in bounded SQL auto-repair history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlRepairAttempt {
    pub attempt: usize,
    pub query: String,
    pub error: String,
}

/// Full outcome of `execute_sql_with_repair`, preserving original query and repair provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SqlRepairOutcome {
    pub original_query: String,
    pub final_query: String,
    pub result: SqlQueryResult,
    pub repair_history: Vec<SqlRepairAttempt>,
}

/// Isolated temporary SQLite database wrapping one [`TabularDataset`].
///
/// The temporary file (if disk-backed) is deleted automatically on `Drop`, ensuring clean
/// cleanup after normal completion, error, or cancellation, and never exposes Kestrel's
/// application database or arbitrary host files.
pub struct TempSqlWorkspace {
    conn: Connection,
    _temp_file: Option<NamedTempFile>,
    allowed_tables: BTreeSet<String>,
    schema_description: String,
}

impl TempSqlWorkspace {
    /// Loads all tables of `dataset` into an isolated temporary SQLite database and locks the
    /// connection into strict read-only mode (`PRAGMA query_only = ON` + SQLite authorizer).
    pub fn from_dataset(
        dataset: &TabularDataset,
        use_temp_file: bool,
    ) -> Result<Self, WorkToolError> {
        let (mut conn, temp_file) = if use_temp_file {
            let tmp = NamedTempFile::new()
                .map_err(|e| WorkToolError::Io(format!("failed creating temp SQLite file: {e}")))?;
            let c = Connection::open(tmp.path()).map_err(|e| {
                WorkToolError::SqlExecution(format!("failed opening temp SQLite: {e}"))
            })?;
            (c, Some(tmp))
        } else {
            let c = Connection::open_in_memory().map_err(|e| {
                WorkToolError::SqlExecution(format!("failed opening in-memory SQLite: {e}"))
            })?;
            (c, None)
        };

        let mut allowed_tables = BTreeSet::new();
        let mut schema_lines = Vec::new();

        for table in &dataset.tables {
            if table.columns.is_empty() {
                continue;
            }
            let col_defs: Vec<String> = table
                .columns
                .iter()
                .map(|c| format!("\"{}\" {}", c.sql_name, c.data_type.sqlite_affinity()))
                .collect();
            let create_sql = format!(
                "CREATE TABLE \"{}\" ({})",
                table.sql_table_name,
                col_defs.join(", ")
            );
            conn.execute(&create_sql, []).map_err(|e| {
                WorkToolError::SqlExecution(format!(
                    "failed creating table '{}': {e}",
                    table.sql_table_name
                ))
            })?;

            let placeholders = vec!["?"; table.columns.len()].join(", ");
            let insert_sql = format!(
                "INSERT INTO \"{}\" VALUES ({placeholders})",
                table.sql_table_name
            );
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| WorkToolError::SqlExecution(e.to_string()))?;
            {
                let mut stmt = tx
                    .prepare(&insert_sql)
                    .map_err(|e| WorkToolError::SqlExecution(e.to_string()))?;
                for row in &table.rows {
                    let params: Vec<rusqlite::types::Value> = table
                        .columns
                        .iter()
                        .enumerate()
                        .map(|(i, col)| {
                            let raw = row.get(i).map(String::as_str).unwrap_or("").trim();
                            if raw.is_empty() {
                                return rusqlite::types::Value::Null;
                            }
                            match col.data_type {
                                InferredColumnType::Integer => raw
                                    .replace(',', "")
                                    .parse::<i64>()
                                    .map(rusqlite::types::Value::Integer)
                                    .unwrap_or_else(|_| {
                                        rusqlite::types::Value::Text(raw.to_owned())
                                    }),
                                InferredColumnType::Float => raw
                                    .replace(',', "")
                                    .parse::<f64>()
                                    .map(rusqlite::types::Value::Real)
                                    .unwrap_or_else(|_| {
                                        rusqlite::types::Value::Text(raw.to_owned())
                                    }),
                                InferredColumnType::Boolean => {
                                    let lower = raw.to_ascii_lowercase();
                                    let b = matches!(lower.as_str(), "true" | "yes" | "1");
                                    rusqlite::types::Value::Integer(i64::from(b))
                                }
                                InferredColumnType::Date | InferredColumnType::Text => {
                                    rusqlite::types::Value::Text(raw.to_owned())
                                }
                            }
                        })
                        .collect();
                    stmt.execute(rusqlite::params_from_iter(params.iter()))
                        .map_err(|e| WorkToolError::SqlExecution(e.to_string()))?;
                }
            }
            tx.commit()
                .map_err(|e| WorkToolError::SqlExecution(e.to_string()))?;

            allowed_tables.insert(table.sql_table_name.to_ascii_lowercase());
            let cols_desc: Vec<String> = table
                .columns
                .iter()
                .map(|c| format!("{} ({})", c.sql_name, c.data_type.sqlite_affinity()))
                .collect();
            schema_lines.push(format!(
                "TABLE {} ({})",
                table.sql_table_name,
                cols_desc.join(", ")
            ));
        }

        // Defense-in-depth Layer 1: lock SQLite connection to query_only = ON.
        conn.execute_batch("PRAGMA query_only = ON;")
            .map_err(|e| WorkToolError::SqlExecution(format!("failed enabling query_only: {e}")))?;

        // Defense-in-depth Layer 2: install real SQLite authorizer allowing ONLY read/select/func.
        let allowed_for_auth = allowed_tables.clone();
        conn.authorizer(Some(move |ctx: AuthContext<'_>| {
            authorize_readonly_action(ctx, &allowed_for_auth)
        }))
        .map_err(|e| {
            WorkToolError::SqlExecution(format!("failed installing SQLite authorizer: {e}"))
        })?;

        Ok(Self {
            conn,
            _temp_file: temp_file,
            allowed_tables,
            schema_description: schema_lines.join("\n"),
        })
    }

    /// Returns the loaded table names allowed for querying.
    #[must_use]
    pub fn allowed_tables(&self) -> &BTreeSet<String> {
        &self.allowed_tables
    }

    /// Returns a compact schema summary useful for SQL generation and repair prompts.
    #[must_use]
    pub fn schema_description(&self) -> &str {
        &self.schema_description
    }

    /// Returns the temporary file path on disk if disk-backed (for lifecycle/cleanup verification).
    #[must_use]
    pub fn temp_file_path(&self) -> Option<&std::path::Path> {
        self._temp_file.as_ref().map(NamedTempFile::path)
    }

    /// Validates `sql` using lexical/structural policy checks AND SQLite `EXPLAIN` under the
    /// active read-only authorizer without executing any mutations.
    pub fn validate_sql(&self, sql: &str) -> Result<String, WorkToolError> {
        let normalized = validate_readonly_sql_syntax(sql, &self.allowed_tables)?;

        // Defense-in-depth Layer 3: compile & inspect with EXPLAIN under the active authorizer.
        let explain_sql = format!("EXPLAIN {normalized}");
        let mut stmt = self.conn.prepare(&explain_sql).map_err(|e| {
            WorkToolError::SqlValidation(format!("SQLite EXPLAIN rejected query: {e}"))
        })?;
        let mut rows = stmt
            .query([])
            .map_err(|e| WorkToolError::SqlValidation(format!("SQLite EXPLAIN failed: {e}")))?;
        let mut steps = 0usize;
        while rows
            .next()
            .map_err(|e| WorkToolError::SqlValidation(format!("SQLite EXPLAIN step error: {e}")))?
            .is_some()
        {
            steps += 1;
            if steps > 10_000 {
                return Err(WorkToolError::SqlValidation(
                    "query bytecode plan exceeds safety limit".to_owned(),
                ));
            }
        }
        Ok(normalized)
    }

    /// Validates and executes a read-only SQL query with timeout, cancellation, and output bounds.
    pub fn execute_readonly(
        &mut self,
        sql: &str,
        limits: SqlExecutionLimits,
        cancel: &CancellationToken,
    ) -> Result<SqlQueryResult, WorkToolError> {
        if cancel.is_cancelled() {
            return Err(WorkToolError::Cancelled);
        }
        let normalized = self.validate_sql(sql)?;

        let started = Instant::now();
        let deadline = started + Duration::from_millis(limits.timeout_ms.max(1));
        let timed_out = Arc::new(AtomicBool::new(false));
        let timed_out_cb = Arc::clone(&timed_out);
        let cancel_cb = cancel.clone();

        self.conn
            .progress_handler(
                2_000,
                Some(move || {
                    if cancel_cb.is_cancelled() {
                        return true;
                    }
                    if Instant::now() >= deadline {
                        timed_out_cb.store(true, Ordering::SeqCst);
                        return true;
                    }
                    false
                }),
            )
            .map_err(|e| {
                WorkToolError::SqlExecution(format!("failed installing query timeout handler: {e}"))
            })?;

        let exec_res = (|| -> Result<SqlQueryResult, WorkToolError> {
            let mut stmt = self
                .conn
                .prepare(&normalized)
                .map_err(|e| WorkToolError::SqlValidation(format!("SQL prepare failed: {e}")))?;
            let columns: Vec<String> = stmt.column_names().map(str::to_owned).collect();
            let col_count = columns.len();
            let mut rows_iter = stmt.query([]).map_err(map_sql_exec_err)?;

            let mut out_rows: Vec<Vec<String>> = Vec::new();
            let mut byte_budget = 0usize;
            let mut truncated = false;
            let mut warnings = Vec::new();

            loop {
                match rows_iter.next() {
                    Ok(Some(row)) => {
                        if out_rows.len() >= limits.max_rows {
                            truncated = true;
                            warnings.push(format!(
                                "Result truncated at {} rows (configured max_rows limit).",
                                limits.max_rows
                            ));
                            break;
                        }
                        let mut vals = Vec::with_capacity(col_count);
                        let mut row_bytes = 0usize;
                        for idx in 0..col_count {
                            let s = value_ref_to_string(row.get_ref_unwrap(idx));
                            row_bytes += s.len();
                            vals.push(s);
                        }
                        if byte_budget + row_bytes > limits.max_output_bytes && !out_rows.is_empty()
                        {
                            truncated = true;
                            warnings.push(format!(
                                "Result truncated at {} bytes (configured max_output_bytes limit).",
                                limits.max_output_bytes
                            ));
                            break;
                        }
                        byte_budget += row_bytes;
                        out_rows.push(vals);
                    }
                    Ok(None) => break,
                    Err(err) => {
                        if cancel.is_cancelled() {
                            return Err(WorkToolError::Cancelled);
                        }
                        if timed_out.load(Ordering::SeqCst) {
                            return Err(WorkToolError::SqlTimeout);
                        }
                        return Err(map_sql_exec_err(err));
                    }
                }
            }

            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let total_rows_returned = out_rows.len();
            Ok(SqlQueryResult {
                query: normalized,
                columns,
                rows: out_rows,
                total_rows_returned,
                truncated,
                elapsed_ms,
                warnings,
            })
        })();

        // Always clear progress handler after execution.
        let _ = self.conn.progress_handler(0, None::<fn() -> bool>);

        if cancel.is_cancelled() {
            return Err(WorkToolError::Cancelled);
        }
        if timed_out.load(Ordering::SeqCst) {
            return Err(WorkToolError::SqlTimeout);
        }
        exec_res
    }

    /// Executes `initial_sql` with bounded M9-style SQL auto-repair (`M11 §6.4`).
    ///
    /// Never bypasses SQL validation, deduplicates previously failed queries, caps iterations at
    /// `max_repairs.min(MAX_SQL_REPAIR_ATTEMPTS)`, and preserves full repair provenance.
    pub fn execute_with_repair<F>(
        &mut self,
        initial_sql: &str,
        limits: SqlExecutionLimits,
        max_repairs: usize,
        cancel: &CancellationToken,
        mut repair_fn: F,
    ) -> Result<SqlRepairOutcome, WorkToolError>
    where
        F: FnMut(&str, &str, &str) -> Option<String>,
    {
        let cap = max_repairs.min(MAX_SQL_REPAIR_ATTEMPTS);
        let mut current = initial_sql.to_owned();
        let mut seen_failed = BTreeSet::new();
        let mut history = Vec::new();

        for attempt in 0..=cap {
            if cancel.is_cancelled() {
                return Err(WorkToolError::Cancelled);
            }
            match self.execute_readonly(&current, limits, cancel) {
                Ok(result) => {
                    return Ok(SqlRepairOutcome {
                        original_query: initial_sql.to_owned(),
                        final_query: current,
                        result,
                        repair_history: history,
                    });
                }
                Err(WorkToolError::Cancelled) => return Err(WorkToolError::Cancelled),
                Err(err) => {
                    let err_msg = err.to_string();
                    history.push(SqlRepairAttempt {
                        attempt,
                        query: current.clone(),
                        error: err_msg.clone(),
                    });
                    seen_failed.insert(current.trim().to_ascii_lowercase());

                    if attempt >= cap {
                        return Err(WorkToolError::SqlValidation(format!(
                            "SQL repair exhausted after {} attempt(s): {err_msg}",
                            attempt + 1
                        )));
                    }

                    let Some(candidate) = repair_fn(&current, &err_msg, &self.schema_description)
                    else {
                        return Err(WorkToolError::SqlValidation(format!(
                            "SQL repair produced no candidate query: {err_msg}"
                        )));
                    };

                    let norm_cand = candidate.trim().to_ascii_lowercase();
                    if norm_cand.is_empty() || seen_failed.contains(&norm_cand) {
                        return Err(WorkToolError::SqlValidation(format!(
                            "SQL repair repeated an already-failed or empty query; stopping: {err_msg}"
                        )));
                    }
                    current = candidate;
                }
            }
        }

        Err(WorkToolError::SqlValidation(
            "SQL repair loop ended without a valid query".to_owned(),
        ))
    }
}

fn authorize_readonly_action(
    ctx: AuthContext<'_>,
    allowed_tables: &BTreeSet<String>,
) -> Authorization {
    match ctx.action {
        AuthAction::Select | AuthAction::Recursive => Authorization::Allow,
        AuthAction::Read {
            table_name,
            column_name: _,
        } => {
            // Allow reading ONLY loaded dataset tables (or CTEs / subqueries where SQLite passes
            // empty table name or temp view). Reject sqlite_master / sqlite_schema / unauthorized tables.
            let lower = table_name.to_ascii_lowercase();
            if lower.is_empty() || allowed_tables.contains(&lower) {
                Authorization::Allow
            } else {
                Authorization::Deny
            }
        }
        AuthAction::Function { function_name } => {
            let lower = function_name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "load_extension" | "fts3_tokenizer" | "sqlite_source_id" | "sqlite_version"
            ) {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }
        // Deny ALL mutations, DDL, ATTACH, DETACH, PRAGMA, transactions, reindex, vacuum, etc.
        _ => Authorization::Deny,
    }
}

/// Validates SQL text structurally before handing it to SQLite `EXPLAIN` + authorizer.
pub fn validate_readonly_sql_syntax(
    sql: &str,
    allowed_tables: &BTreeSet<String>,
) -> Result<String, WorkToolError> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err(WorkToolError::SqlValidation(
            "SQL query must not be empty".to_owned(),
        ));
    }
    if trimmed.len() > 32 * 1024 {
        return Err(WorkToolError::SqlValidation(
            "SQL query exceeds 32 KiB safety bound".to_owned(),
        ));
    }

    // Strip SQL comments while tracking quoted string literals so ';' and keywords are inspected accurately.
    let (cleaned, tokens) = tokenize_sql_outside_strings(trimmed)?;
    let stripped = cleaned.trim().trim_end_matches(';').trim();
    if stripped.contains(';') {
        return Err(WorkToolError::SqlValidation(
            "multi-statement SQL is prohibited; submit a single SELECT query".to_owned(),
        ));
    }

    let first = tokens
        .first()
        .map(|t| t.to_ascii_uppercase())
        .unwrap_or_default();
    if first != "SELECT" && first != "WITH" {
        return Err(WorkToolError::SqlValidation(format!(
            "only read-only SELECT or WITH...SELECT queries are permitted (got '{first}')"
        )));
    }

    const FORBIDDEN_KEYWORDS: &[&str] = &[
        "INSERT",
        "UPDATE",
        "DELETE",
        "DROP",
        "ALTER",
        "CREATE",
        "ATTACH",
        "DETACH",
        "PRAGMA",
        "VACUUM",
        "REINDEX",
        "BEGIN",
        "COMMIT",
        "ROLLBACK",
        "SAVEPOINT",
        "RELEASE",
        "LOAD_EXTENSION",
        "TRIGGER",
        "SQLITE_MASTER",
        "SQLITE_SCHEMA",
        "SQLITE_TEMP_MASTER",
    ];
    for (idx, tok) in tokens.iter().enumerate() {
        let up = tok.to_ascii_uppercase();
        if FORBIDDEN_KEYWORDS.contains(&up.as_str()) {
            return Err(WorkToolError::SqlValidation(format!(
                "prohibited SQL keyword '{up}' is not allowed in read-only mode"
            )));
        }
        // Allow SQLite's read-only scalar function REPLACE(x, y, z) while blocking
        // statement/conflict forms such as `REPLACE INTO` and `OR REPLACE`.
        if up == "REPLACE" {
            let prev_is_or = idx
                .checked_sub(1)
                .and_then(|p| tokens.get(p))
                .is_some_and(|p| p.eq_ignore_ascii_case("OR"));
            let next_tok = tokens.get(idx + 1).map(String::as_str);
            let next_is_into = next_tok.is_some_and(|n| n.eq_ignore_ascii_case("INTO"));
            let next_is_lparen = next_tok == Some("(");
            if next_is_into || (prev_is_or && !next_is_lparen) {
                return Err(WorkToolError::SqlValidation(
                    "prohibited SQL keyword 'REPLACE' is not allowed in read-only mode".to_owned(),
                ));
            }
        }
    }

    // Verify any explicitly referenced FROM / JOIN tables against allowed tables or CTE aliases.
    let cte_names = extract_cte_names(&tokens);
    let referenced = extract_from_join_tables(&tokens);
    for tbl in referenced {
        let lower = tbl.trim_matches('"').trim_matches('`').to_ascii_lowercase();
        if lower.is_empty() || lower.starts_with('(') {
            continue;
        }
        if lower.contains('.') {
            return Err(WorkToolError::SqlValidation(format!(
                "cross-database schema reference '{tbl}' is prohibited"
            )));
        }
        if !allowed_tables.contains(&lower) && !cte_names.contains(&lower) {
            let known: Vec<&str> = allowed_tables.iter().map(String::as_str).collect();
            return Err(WorkToolError::SqlValidation(format!(
                "unknown table '{tbl}'; available tables: [{}]",
                known.join(", ")
            )));
        }
    }

    Ok(stripped.to_owned())
}

fn tokenize_sql_outside_strings(sql: &str) -> Result<(String, Vec<String>), WorkToolError> {
    let bytes = sql.as_bytes();
    let mut cleaned = String::with_capacity(sql.len());
    let mut tokens = Vec::new();
    let mut current_tok = String::new();
    let mut i = 0usize;

    let flush = |tok: &mut String, out: &mut Vec<String>| {
        if !tok.is_empty() {
            out.push(std::mem::take(tok));
        }
    };

    while i < bytes.len() {
        let b = bytes[i];
        // Line comment --
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            flush(&mut current_tok, &mut tokens);
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            cleaned.push(' ');
            continue;
        }
        // Block comment /* ... */
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            flush(&mut current_tok, &mut tokens);
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(WorkToolError::SqlValidation(
                    "unterminated block comment in SQL".to_owned(),
                ));
            }
            cleaned.push(' ');
            continue;
        }
        // Single-quoted string literal
        if b == b'\'' {
            flush(&mut current_tok, &mut tokens);
            cleaned.push('\'');
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                let ch = bytes[i] as char;
                cleaned.push(ch);
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        cleaned.push('\'');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(WorkToolError::SqlValidation(
                    "unterminated string literal in SQL".to_owned(),
                ));
            }
            continue;
        }
        // Double-quoted identifier
        if b == b'"' {
            flush(&mut current_tok, &mut tokens);
            cleaned.push('"');
            let mut ident = String::from("\"");
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                let ch = bytes[i] as char;
                cleaned.push(ch);
                ident.push(ch);
                if bytes[i] == b'"' {
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(WorkToolError::SqlValidation(
                    "unterminated quoted identifier in SQL".to_owned(),
                ));
            }
            tokens.push(ident);
            continue;
        }

        let ch = b as char;
        cleaned.push(ch);
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' {
            current_tok.push(ch);
        } else {
            flush(&mut current_tok, &mut tokens);
            if ch == '(' || ch == ')' || ch == ',' || ch == ';' {
                tokens.push(ch.to_string());
            }
        }
        i += 1;
    }
    flush(&mut current_tok, &mut tokens);
    Ok((cleaned, tokens))
}

fn extract_cte_names(tokens: &[String]) -> BTreeSet<String> {
    let mut ctes = BTreeSet::new();
    if tokens
        .first()
        .is_some_and(|t| t.eq_ignore_ascii_case("WITH"))
    {
        let mut i = 1usize;
        if tokens
            .get(i)
            .is_some_and(|t| t.eq_ignore_ascii_case("RECURSIVE"))
        {
            i += 1;
        }
        while i + 1 < tokens.len() {
            let name = tokens[i].trim_matches('"').to_ascii_lowercase();
            // Match either `cte_name AS (` or `cte_name (col1, ...) AS (`
            if tokens
                .get(i + 1)
                .is_some_and(|t| t.eq_ignore_ascii_case("AS"))
            {
                ctes.insert(name);
            } else if tokens.get(i + 1).map(String::as_str) == Some("(") {
                let mut j = i + 2;
                while j < tokens.len() && tokens[j] != ")" {
                    j += 1;
                }
                if tokens
                    .get(j + 1)
                    .is_some_and(|t| t.eq_ignore_ascii_case("AS"))
                {
                    ctes.insert(name);
                }
            }
            i += 1;
        }
    }
    ctes
}

fn extract_from_join_tables(tokens: &[String]) -> Vec<String> {
    let mut tables = Vec::new();
    let mut i = 0usize;
    while i + 1 < tokens.len() {
        let up = tokens[i].to_ascii_uppercase();
        if up == "FROM" || up == "JOIN" {
            let next = &tokens[i + 1];
            if next != "(" {
                tables.push(next.clone());
            }
        }
        i += 1;
    }
    tables
}

fn value_ref_to_string(v: ValueRef<'_>) -> String {
    match v {
        ValueRef::Null => String::new(),
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(f) => {
            if f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{f:.0}")
            } else {
                format!("{f:.4}")
                    .trim_end_matches('0')
                    .trim_end_matches('.')
                    .to_owned()
            }
        }
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        ValueRef::Blob(bytes) => format!("<{} bytes>", bytes.len()),
    }
}

fn map_sql_exec_err(err: rusqlite::Error) -> WorkToolError {
    let msg = err.to_string();
    if msg.to_ascii_lowercase().contains("not authorized") {
        WorkToolError::SqlValidation(format!(
            "SQLite read-only authorizer blocked operation: {msg}"
        ))
    } else if msg.to_ascii_lowercase().contains("interrupted") {
        WorkToolError::SqlTimeout
    } else {
        WorkToolError::SqlExecution(msg)
    }
}
