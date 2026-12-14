//! Normalized tabular data model for CSV and XLSX datasets (`M11 §5`).
//!
//! Preserves workbook, worksheet, and cell provenance, infers column types, generates compact
//! schema summaries and bounded row samples for small models, and tracks transformations.

use serde::{Deserialize, Serialize};

use crate::document::{ExtractedTable, ParsedDocument, SourceLocation, parse_document_bytes};
use crate::error::WorkToolError;

/// Inferred column type across CSV/XLSX tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InferredColumnType {
    Integer,
    Float,
    Boolean,
    Date,
    Text,
}

impl InferredColumnType {
    #[must_use]
    pub const fn sqlite_affinity(self) -> &'static str {
        match self {
            Self::Integer => "INTEGER",
            Self::Float => "REAL",
            Self::Boolean => "INTEGER",
            Self::Date | Self::Text => "TEXT",
        }
    }
}

/// Column definition inside a normalized [`TabularTable`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabularColumn {
    pub name: String,
    pub sql_name: String,
    pub data_type: InferredColumnType,
    pub null_count: usize,
    pub distinct_sample_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_numeric: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_numeric: Option<f64>,
}

/// One normalized table with preserved source coordinates and transformation provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabularTable {
    pub name: String,
    pub sql_table_name: String,
    pub columns: Vec<TabularColumn>,
    pub rows: Vec<Vec<String>>,
    pub location: SourceLocation,
    #[serde(default)]
    pub formulas: Vec<(String, String)>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Recorded transformation applied to a dataset (audit trail & chart provenance).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransformationRecord {
    pub step: String,
    pub detail: String,
}

/// Normalized multi-table dataset extracted from CSV or XLSX sources.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabularDataset {
    pub source_filename: String,
    pub tables: Vec<TabularTable>,
    #[serde(default)]
    pub transformations: Vec<TransformationRecord>,
}

/// Compact schema + bounded sample snapshot passed to small models instead of whole datasets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasetSchemaSummary {
    pub source_filename: String,
    pub tables: Vec<TableSchemaSummary>,
}

/// Compact per-table schema metadata and bounded sample rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableSchemaSummary {
    pub name: String,
    pub sql_table_name: String,
    pub row_count: usize,
    pub columns: Vec<TabularColumn>,
    pub sample_rows: Vec<Vec<String>>,
    pub location: SourceLocation,
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl TabularDataset {
    /// Builds a normalized [`TabularDataset`] from raw CSV or XLSX bytes.
    pub fn from_bytes(filename: &str, bytes: &[u8]) -> Result<Self, WorkToolError> {
        let parsed = parse_document_bytes(filename, bytes)?;
        Self::from_parsed_document(&parsed)
    }

    /// Builds a normalized [`TabularDataset`] from a [`ParsedDocument`].
    pub fn from_parsed_document(doc: &ParsedDocument) -> Result<Self, WorkToolError> {
        if doc.tables.is_empty() {
            return Err(WorkToolError::DocumentParse(format!(
                "no tabular data found in '{}'",
                doc.filename
            )));
        }
        let mut used_sql_names = std::collections::BTreeSet::new();
        let mut tables = Vec::with_capacity(doc.tables.len());
        for (idx, tbl) in doc.tables.iter().enumerate() {
            let base = sanitize_sql_identifier(&tbl.name, &format!("table_{}", idx + 1));
            let sql_name = uniquify_identifier(&base, &mut used_sql_names);
            tables.push(normalize_extracted_table(tbl, sql_name));
        }
        Ok(Self {
            source_filename: doc.filename.clone(),
            tables,
            transformations: vec![TransformationRecord {
                step: "ingest".to_owned(),
                detail: format!("Normalized from {} ({})", doc.filename, doc.format.as_str()),
            }],
        })
    }

    /// Produces a bounded schema summary with at most `sample_limit` rows per table.
    #[must_use]
    pub fn schema_summary(&self, sample_limit: usize) -> DatasetSchemaSummary {
        let limit = sample_limit.min(50);
        let tables = self
            .tables
            .iter()
            .map(|t| TableSchemaSummary {
                name: t.name.clone(),
                sql_table_name: t.sql_table_name.clone(),
                row_count: t.rows.len(),
                columns: t.columns.clone(),
                sample_rows: t.rows.iter().take(limit).cloned().collect(),
                location: t.location.clone(),
                warnings: t.warnings.clone(),
            })
            .collect();
        DatasetSchemaSummary {
            source_filename: self.source_filename.clone(),
            tables,
        }
    }

    /// Finds a table by display name or sanitized SQL table name.
    #[must_use]
    pub fn find_table(&self, name: &str) -> Option<&TabularTable> {
        self.tables.iter().find(|t| {
            t.name.eq_ignore_ascii_case(name) || t.sql_table_name.eq_ignore_ascii_case(name)
        })
    }

    /// Records a provenance transformation step.
    pub fn record_transformation(&mut self, step: impl Into<String>, detail: impl Into<String>) {
        self.transformations.push(TransformationRecord {
            step: step.into(),
            detail: detail.into(),
        });
    }
}

fn normalize_extracted_table(tbl: &ExtractedTable, sql_table_name: String) -> TabularTable {
    let mut used_cols = std::collections::BTreeSet::new();
    let mut columns = Vec::with_capacity(tbl.headers.len());

    for (col_idx, raw_name) in tbl.headers.iter().enumerate() {
        let base_sql = sanitize_sql_identifier(raw_name, &format!("col_{}", col_idx + 1));
        let sql_name = uniquify_identifier(&base_sql, &mut used_cols);
        let (data_type, null_count, distinct_sample_count, min_numeric, max_numeric) =
            infer_column_stats(&tbl.rows, col_idx);
        columns.push(TabularColumn {
            name: raw_name.clone(),
            sql_name,
            data_type,
            null_count,
            distinct_sample_count,
            min_numeric,
            max_numeric,
        });
    }

    TabularTable {
        name: tbl.name.clone(),
        sql_table_name,
        columns,
        rows: tbl.rows.clone(),
        location: tbl.location.clone(),
        formulas: tbl.formulas.clone(),
        warnings: tbl.warnings.clone(),
    }
}

fn infer_column_stats(
    rows: &[Vec<String>],
    col_idx: usize,
) -> (InferredColumnType, usize, usize, Option<f64>, Option<f64>) {
    let mut null_count = 0usize;
    let mut non_empty = 0usize;
    let mut all_int = true;
    let mut all_float = true;
    let mut all_bool = true;
    let mut all_date = true;
    let mut min_num: Option<f64> = None;
    let mut max_num: Option<f64> = None;
    let mut distinct = std::collections::BTreeSet::new();

    for row in rows {
        let val = row.get(col_idx).map(String::as_str).unwrap_or("").trim();
        if val.is_empty() {
            null_count += 1;
            continue;
        }
        non_empty += 1;
        if distinct.len() < 100 {
            distinct.insert(val.to_owned());
        }
        let cleaned_num = val.replace(',', "");
        if let Ok(iv) = cleaned_num.parse::<i64>() {
            let f = iv as f64;
            min_num = Some(min_num.map_or(f, |m| m.min(f)));
            max_num = Some(max_num.map_or(f, |m| m.max(f)));
        } else {
            all_int = false;
            if let Ok(fv) = cleaned_num.parse::<f64>() {
                if fv.is_finite() {
                    min_num = Some(min_num.map_or(fv, |m| m.min(fv)));
                    max_num = Some(max_num.map_or(fv, |m| m.max(fv)));
                } else {
                    all_float = false;
                }
            } else {
                all_float = false;
            }
        }
        let lower = val.to_ascii_lowercase();
        if !matches!(lower.as_str(), "true" | "false" | "yes" | "no" | "0" | "1") {
            all_bool = false;
        }
        if !looks_like_iso_date(val) {
            all_date = false;
        }
    }

    let dtype = if non_empty == 0 {
        InferredColumnType::Text
    } else if all_int {
        InferredColumnType::Integer
    } else if all_float {
        InferredColumnType::Float
    } else if all_bool {
        InferredColumnType::Boolean
    } else if all_date {
        InferredColumnType::Date
    } else {
        InferredColumnType::Text
    };

    let (min_out, max_out) = if matches!(
        dtype,
        InferredColumnType::Integer | InferredColumnType::Float
    ) {
        (min_num, max_num)
    } else {
        (None, None)
    };
    (dtype, null_count, distinct.len(), min_out, max_out)
}

fn looks_like_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && (b[4] == b'-' || b[4] == b'/')
        && b[5..7].iter().all(u8::is_ascii_digit)
        && (b[7] == b'-' || b[7] == b'/')
        && b[8..10].iter().all(u8::is_ascii_digit)
}

/// Sanitizes an arbitrary spreadsheet/CSV header or sheet name into a safe SQLite identifier.
#[must_use]
pub fn sanitize_sql_identifier(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_').to_owned();
    if trimmed.is_empty() {
        return fallback.to_owned();
    }
    if trimmed.as_bytes()[0].is_ascii_digit() {
        format!("c_{trimmed}")
    } else {
        trimmed
    }
}

fn uniquify_identifier(base: &str, used: &mut std::collections::BTreeSet<String>) -> String {
    if used.insert(base.to_owned()) {
        return base.to_owned();
    }
    let mut idx = 2usize;
    loop {
        let candidate = format!("{base}_{idx}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        idx += 1;
    }
}
