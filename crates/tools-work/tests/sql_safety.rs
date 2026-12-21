//! M11 §31 SQL Safety, Isolation, Bounds, Auto-Repair, and Temp DB Cleanup Tests.

use kestrel_tools_work::error::WorkToolError;
use kestrel_tools_work::spreadsheet::TabularDataset;
use kestrel_tools_work::sql::{SqlExecutionLimits, TempSqlWorkspace};
use tokio_util::sync::CancellationToken;

fn sample_csv_dataset() -> TabularDataset {
    let csv = b"region,quarter,revenue,units\n\
North America,Q1,210000,420\n\
EMEA,Q1,140000,310\n\
APAC,Q1,70000,190\n\
North America,Q2,235000,460\n\
EMEA,Q2,165000,340\n";
    TabularDataset::from_bytes("sales.csv", csv).unwrap()
}

#[test]
fn valid_select_and_cte_queries_succeed() {
    let ds = sample_csv_dataset();
    let mut ws = TempSqlWorkspace::from_dataset(&ds, false).unwrap();
    let cancel = CancellationToken::new();

    let res = ws
        .execute_readonly(
            "SELECT region, SUM(revenue) AS total_rev FROM sales GROUP BY region ORDER BY total_rev DESC",
            SqlExecutionLimits::default(),
            &cancel,
        )
        .unwrap();
    assert_eq!(res.columns, vec!["region", "total_rev"]);
    assert_eq!(res.rows.len(), 3);
    assert_eq!(res.rows[0], vec!["North America", "445000"]);

    let cte = ws
        .execute_readonly(
            "WITH regional AS (SELECT region, SUM(units) AS u FROM sales GROUP BY region) SELECT * FROM regional ORDER BY u DESC",
            SqlExecutionLimits::default(),
            &cancel,
        )
        .unwrap();
    assert_eq!(cte.rows[0][0], "North America");
}

#[test]
fn prohibited_mutations_ddl_attach_pragma_and_system_tables_are_rejected() {
    let ds = sample_csv_dataset();
    let mut ws = TempSqlWorkspace::from_dataset(&ds, false).unwrap();
    let cancel = CancellationToken::new();

    for dangerous in [
        "DELETE FROM sales",
        "UPDATE sales SET revenue = 0",
        "INSERT INTO sales VALUES ('X', 'Q3', 1, 1)",
        "DROP TABLE sales",
        "ALTER TABLE sales ADD COLUMN hacked TEXT",
        "CREATE TABLE evil (id INT)",
        "ATTACH DATABASE '/etc/passwd' AS pwn",
        "PRAGMA query_only = OFF",
        "SELECT * FROM sqlite_master",
        "SELECT * FROM sales; DROP TABLE sales",
        "SELECT load_extension('evil.so')",
        "SELECT * FROM nonexistent_table",
        "SELECT * FROM main.sales",
    ] {
        let err = ws
            .execute_readonly(dangerous, SqlExecutionLimits::default(), &cancel)
            .expect_err(&format!("must reject dangerous SQL: {dangerous}"));
        assert!(
            matches!(err, WorkToolError::SqlValidation(_)),
            "expected SqlValidation for `{dangerous}`, got {err:?}"
        );
    }

    // Verify original table rows remain completely untouched.
    let count = ws
        .execute_readonly(
            "SELECT COUNT(*) FROM sales",
            SqlExecutionLimits::default(),
            &cancel,
        )
        .unwrap();
    assert_eq!(count.rows[0][0], "5");
}

#[test]
fn scalar_replace_function_is_allowed_while_replace_mutations_remain_rejected() {
    let ds = sample_csv_dataset();
    let mut ws = TempSqlWorkspace::from_dataset(&ds, false).unwrap();
    let cancel = CancellationToken::new();

    let res = ws
        .execute_readonly(
            "SELECT CAST(REPLACE(REPLACE('R$ 250,50', 'R$ ', ''), ',', '.') AS REAL) AS v",
            SqlExecutionLimits::default(),
            &cancel,
        )
        .unwrap();
    assert_eq!(res.columns, vec!["v"]);
    assert_eq!(res.rows, vec![vec!["250.5"]]);

    for dangerous in [
        "REPLACE INTO sales VALUES ('X', 'Q3', 1, 1)",
        "INSERT OR REPLACE INTO sales VALUES ('X', 'Q3', 1, 1)",
        "WITH x AS (SELECT 1) REPLACE INTO sales VALUES ('X', 'Q3', 1, 1)",
        "SELECT region FROM sales WHERE region = 'EMEA' OR REPLACE INTO sales VALUES ('X', 'Q3', 1, 1)",
    ] {
        let err = ws
            .execute_readonly(dangerous, SqlExecutionLimits::default(), &cancel)
            .expect_err(&format!("must reject dangerous REPLACE SQL: {dangerous}"));
        assert!(
            matches!(err, WorkToolError::SqlValidation(_)),
            "expected SqlValidation for `{dangerous}`, got {err:?}"
        );
    }

    let count = ws
        .execute_readonly(
            "SELECT COUNT(*) FROM sales",
            SqlExecutionLimits::default(),
            &cancel,
        )
        .unwrap();
    assert_eq!(count.rows[0][0], "5");
}

#[test]
fn sql_row_limit_byte_limit_and_timeout_are_enforced() {
    let ds = sample_csv_dataset();
    let mut ws = TempSqlWorkspace::from_dataset(&ds, false).unwrap();
    let cancel = CancellationToken::new();

    // Row cap
    let capped = ws
        .execute_readonly(
            "SELECT * FROM sales",
            SqlExecutionLimits {
                max_rows: 2,
                max_output_bytes: 64 * 1024,
                timeout_ms: 2_000,
            },
            &cancel,
        )
        .unwrap();
    assert_eq!(capped.rows.len(), 2);
    assert!(capped.truncated);

    // Byte cap
    let byte_capped = ws
        .execute_readonly(
            "SELECT * FROM sales",
            SqlExecutionLimits {
                max_rows: 100,
                max_output_bytes: 20,
                timeout_ms: 2_000,
            },
            &cancel,
        )
        .unwrap();
    assert!(byte_capped.truncated);
    assert!(byte_capped.rows.len() < 5);

    // Timeout on expensive recursive CTE
    let timeout_err = ws
        .execute_readonly(
            "WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM cnt WHERE x < 50000000) SELECT SUM(x) FROM cnt",
            SqlExecutionLimits {
                max_rows: 10,
                max_output_bytes: 1024,
                timeout_ms: 15,
            },
            &cancel,
        )
        .unwrap_err();
    assert!(
        matches!(timeout_err, WorkToolError::SqlTimeout),
        "expected SqlTimeout, got {timeout_err:?}"
    );
}

#[test]
fn bounded_sql_repair_fixes_invalid_column_and_stops_on_exhaustion_or_duplicates() {
    let ds = sample_csv_dataset();
    let mut ws = TempSqlWorkspace::from_dataset(&ds, false).unwrap();
    let cancel = CancellationToken::new();

    // 1. Successful bounded repair of typo column name (`rev` -> `revenue`).
    let outcome = ws
        .execute_with_repair(
            "SELECT region, SUM(rev) FROM sales GROUP BY region",
            SqlExecutionLimits::default(),
            3,
            &cancel,
            |_bad, err, schema| {
                assert!(schema.contains("revenue"));
                assert!(err.contains("rev") || err.contains("no such column"));
                Some("SELECT region, SUM(revenue) FROM sales GROUP BY region".to_owned())
            },
        )
        .unwrap();
    assert_eq!(outcome.repair_history.len(), 1);
    assert_eq!(outcome.result.rows.len(), 3);

    // 2. Duplicate candidate is stopped immediately without looping.
    let mut calls = 0usize;
    let dup_err = ws
        .execute_with_repair(
            "SELECT bad_col FROM sales",
            SqlExecutionLimits::default(),
            3,
            &cancel,
            |bad, _, _| {
                calls += 1;
                Some(bad.to_owned())
            },
        )
        .unwrap_err();
    assert_eq!(calls, 1);
    assert!(dup_err.to_string().contains("repeated"));

    // 3. Repair exhaustion enforces max iteration cap.
    let mut attempts = 0usize;
    let exh_err = ws
        .execute_with_repair(
            "SELECT wrong_0 FROM sales",
            SqlExecutionLimits::default(),
            2,
            &cancel,
            |_, _, _| {
                attempts += 1;
                Some(format!("SELECT wrong_{attempts} FROM sales"))
            },
        )
        .unwrap_err();
    assert_eq!(attempts, 2);
    assert!(exh_err.to_string().contains("exhausted"));
}

#[test]
fn temp_file_sqlite_workspace_cleans_up_on_drop_and_respects_cancellation() {
    let ds = sample_csv_dataset();
    let path_copy = {
        let mut ws = TempSqlWorkspace::from_dataset(&ds, true).unwrap();
        let p = ws.temp_file_path().unwrap().to_path_buf();
        assert!(
            p.exists(),
            "temp SQLite file should exist while workspace is live"
        );

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let err = ws
            .execute_readonly(
                "SELECT * FROM sales",
                SqlExecutionLimits::default(),
                &cancelled,
            )
            .unwrap_err();
        assert!(matches!(err, WorkToolError::Cancelled));
        p
    };
    assert!(
        !path_copy.exists(),
        "temp SQLite file must be removed automatically on Drop"
    );
}
